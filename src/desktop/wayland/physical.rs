//! Opt-in, read-only takeover signals. Never authorize a Confirm click here:
//! evdev alone does not establish a trusted origin.
use super::{DesktopError, InputEvent, InputKind, InputSource, MouseButton};
use evdev::{
    BusType, EventSummary, KeyCode, RelativeAxisCode as Rel, SynchronizationCode as Syn,
    raw_stream::{EventStream, RawDevice},
};
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use inotify::{Inotify, WatchMask};
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};
use tokio::time::Instant;

const INPUT: &str = "/dev/input";

fn devices() -> io::Result<Vec<(PathBuf, RawDevice, InputSource)>> {
    let mut devices = vec![];
    let (mut keyboard, mut pointer) = (false, false);
    for entry in fs::read_dir(INPUT)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"event") {
            continue;
        }
        // uinput can advertise a USB bus ID. Check the kernel device path too.
        let sys = fs::canonicalize(PathBuf::from("/sys/class/input").join(&name))?;
        // RawDevice::open tries write access first. Only request O_RDONLY.
        let device = RawDevice::try_from(fs::File::open(entry.path())?)?;
        let virtual_device = sys.starts_with("/sys/devices/virtual/input")
            || device.input_id().bus_type() == BusType::BUS_VIRTUAL;
        let Some(keys) = device.supported_keys() else {
            continue;
        };
        let typing = keys.contains(KeyCode::KEY_ESC) && keys.contains(KeyCode::KEY_A);
        let pointing = keys.contains(KeyCode::BTN_TOUCH)
            || device
                .supported_relative_axes()
                .is_some_and(|axes| axes.contains(Rel::REL_X) && axes.contains(Rel::REL_Y));
        if virtual_device {
            // Glide grabs the original mouse. Its name is only a routing hint:
            // a spoofed virtual pointer can at most interrupt, never satisfy the probe.
            if pointing
                && device
                    .name()
                    .is_some_and(|n| n.starts_with("Glide virtual pointer ("))
            {
                devices.push((sys, device, InputSource::RemappedPointer));
            }
        } else if typing || pointing {
            keyboard |= typing;
            pointer |= pointing;
            devices.push((sys, device, InputSource::Physical));
        }
    }
    if !keyboard || !pointer {
        return Err(io::Error::other(
            "need a readable keyboard with Escape and a pointing device",
        ));
    }
    Ok(devices)
}

fn watch() -> io::Result<Inotify> {
    let watcher = Inotify::init()?;
    watcher.watches().add(
        INPUT,
        WatchMask::CREATE | WatchMask::DELETE | WatchMask::ATTRIB | WatchMask::MOVE,
    )?;
    Ok(watcher)
}

fn enabled() -> bool {
    std::env::var_os("DESKDIVE_WAYLAND_MONITOR").as_deref() == Some("1".as_ref())
}

/// None means that the user has not requested device access.
pub fn monitoring_status() -> Option<io::Result<()>> {
    enabled().then(|| {
        watch()?;
        devices().map(drop)
    })
}

#[derive(Default)]
pub(super) struct Monitoring(OnceLock<Arc<AtomicBool>>);

impl Monitoring {
    #[cfg(test)]
    pub(super) fn for_test(available: bool) -> Self {
        Self(OnceLock::from(Arc::new(AtomicBool::new(available))))
    }

    pub(super) fn available(&self) -> bool {
        // Capture-only callers need never open an input device.
        self.0
            .get_or_init(|| {
                Arc::new(AtomicBool::new(
                    monitoring_status().is_some_and(|r| r.is_ok()),
                ))
            })
            .load(Ordering::Relaxed)
    }

    pub(super) fn subscribe(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        if !enabled()
            || self
                .0
                .get()
                .is_some_and(|flag| !flag.load(Ordering::Relaxed))
        {
            return Box::pin(stream::pending());
        }
        let monitor = match Monitor::open() {
            Ok(monitor) => monitor,
            Err(error) => {
                self.0
                    .get_or_init(Arc::default)
                    .store(false, Ordering::Relaxed);
                tracing::warn!("Wayland physical monitoring unavailable: {error}");
                return Box::pin(stream::pending());
            }
        };
        let available = self
            .0
            .get_or_init(|| Arc::new(AtomicBool::new(true)))
            .clone();
        Box::pin(stream::try_unfold(
            (monitor, available),
            |(mut monitor, available)| async move {
                match monitor.next().await {
                    Ok(event) => Ok(Some((event, (monitor, available)))),
                    Err(error) => {
                        available.store(false, Ordering::Relaxed);
                        Err(DesktopError::Unavailable(format!(
                            "Wayland physical monitoring lost: {error}"
                        )))
                    }
                }
            },
        ))
    }
}

struct Reader {
    path: PathBuf,
    source: InputSource,
    events: EventStream,
    report: Report,
}

struct Monitor {
    changes: inotify::EventStream<Vec<u8>>,
    readers: Vec<Reader>,
    cursor: usize,
}

impl Monitor {
    fn open() -> io::Result<Self> {
        // Install the watch before enumeration, and subscribe before the owner starts.
        let mut monitor = Self {
            changes: watch()?.into_event_stream(vec![0; 4096])?,
            readers: vec![],
            cursor: 0,
        };
        monitor.refresh()?;
        Ok(monitor)
    }

    fn refresh(&mut self) -> io::Result<()> {
        let mut previous = std::mem::take(&mut self.readers);
        for (path, device, source) in devices()? {
            // Preserve queued input and partially read reports on unchanged devices.
            let reader = if let Some(i) = previous.iter().position(|r| r.path == path) {
                previous.swap_remove(i)
            } else {
                Reader {
                    path,
                    source,
                    events: device.into_event_stream()?,
                    report: Report::default(),
                }
            };
            self.readers.push(reader);
        }
        Ok(())
    }

    async fn next(&mut self) -> io::Result<InputEvent> {
        loop {
            let input = std::future::poll_fn(|cx| {
                // Rotate after every record so a busy mouse cannot starve Escape.
                for _ in 0..self.readers.len() {
                    let i = self.cursor % self.readers.len();
                    self.cursor = i + 1;
                    if let Poll::Ready(event) = self.readers[i].events.poll_event(cx) {
                        return Poll::Ready((i, event));
                    }
                }
                Poll::Pending
            });
            tokio::select! {
                change = self.changes.next() => {
                    let change = change.ok_or_else(|| io::Error::other("input watch ended"))??;
                    if change.mask.intersects(inotify::EventMask::IGNORED | inotify::EventMask::Q_OVERFLOW) {
                        return Err(io::Error::other("input watch lost events"));
                    }
                    self.refresh()?;
                }
                (i, event) = input => {
                    // A removed device can wake its reader before inotify fires.
                    if matches!(&event, Err(e) if e.raw_os_error() == Some(libc::ENODEV)) {
                        self.readers.swap_remove(i);
                        self.refresh()?;
                        continue;
                    }
                    let event = event?;
                    let reader = &mut self.readers[i];
                    let kind = if reader.source == InputSource::RemappedPointer {
                        reader.report.push_pointer(event)?
                    } else {
                        reader.report.push(event)?
                    };
                    if let Some(kind) = kind {
                        // Preserve the gap between taps even when the owner was busy.
                        let now = Instant::now();
                        let age = event.timestamp().elapsed().unwrap_or_default();
                        return Ok(InputEvent {
                            source: reader.source,
                            at: now.checked_sub(age).unwrap_or(now),
                            kind,
                        });
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct Report {
    dx: f64,
    dy: f64,
}

impl Report {
    fn push_pointer(&mut self, event: evdev::InputEvent) -> io::Result<Option<InputKind>> {
        if let EventSummary::Key(_, code, _) = event.destructure()
            && !matches!(
                code,
                KeyCode::BTN_LEFT | KeyCode::BTN_RIGHT | KeyCode::BTN_MIDDLE
            )
        {
            return Ok(None);
        }
        self.push(event)
    }

    fn push(&mut self, event: evdev::InputEvent) -> io::Result<Option<InputKind>> {
        let kind = match event.destructure() {
            EventSummary::Synchronization(_, Syn::SYN_DROPPED, _) => {
                return Err(io::Error::other("evdev lost input events"));
            }
            EventSummary::Synchronization(_, Syn::SYN_REPORT, _)
                if self.dx != 0. || self.dy != 0. =>
            {
                let Report { dx, dy } = std::mem::take(self);
                InputKind::Motion { dx, dy }
            }
            EventSummary::RelativeAxis(_, axis @ (Rel::REL_X | Rel::REL_Y), value) => {
                if axis == Rel::REL_X {
                    self.dx += f64::from(value);
                } else {
                    self.dy += f64::from(value);
                }
                return Ok(None);
            }
            EventSummary::RelativeAxis(
                _,
                Rel::REL_WHEEL | Rel::REL_HWHEEL | Rel::REL_WHEEL_HI_RES | Rel::REL_HWHEEL_HI_RES,
                delta,
            ) => InputKind::Scroll { delta },
            EventSummary::Key(
                _,
                code @ (KeyCode::BTN_LEFT | KeyCode::BTN_RIGHT | KeyCode::BTN_MIDDLE),
                value @ (0 | 1),
            ) => InputKind::Button {
                button: match code {
                    KeyCode::BTN_LEFT => MouseButton::Left,
                    KeyCode::BTN_RIGHT => MouseButton::Right,
                    _ => MouseButton::Middle,
                },
                pressed: value == 1,
                on_overlay: false,
            },
            EventSummary::Key(_, code, value @ (0 | 1)) => InputKind::Key {
                key: if code == KeyCode::KEY_ESC {
                    "Escape"
                } else {
                    "Key"
                }
                .into(),
                pressed: value == 1,
            },
            _ => return Ok(None),
        };
        Ok(Some(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::KeyEvent;

    #[test]
    fn remapped_pointers_can_interrupt_but_cannot_supply_keys() {
        let mut report = Report::default();
        for code in [KeyCode::KEY_ESC, KeyCode::KEY_A] {
            assert_eq!(
                report.push_pointer(KeyEvent::new(code, 1).into()).unwrap(),
                None
            );
        }
        let click = report
            .push_pointer(KeyEvent::new(KeyCode::BTN_LEFT, 1).into())
            .unwrap();
        assert!(matches!(
            click,
            Some(InputKind::Button {
                pressed: true,
                on_overlay: false,
                ..
            })
        ));
    }

    #[test]
    fn only_escape_is_named_and_repeat_is_not_a_second_tap() {
        let mut report = Report::default();
        let mut key = |code, value| report.push(KeyEvent::new(code, value).into()).unwrap();
        assert_eq!(
            key(KeyCode::KEY_ESC, 1),
            Some(InputKind::Key {
                key: "Escape".into(),
                pressed: true
            })
        );
        assert_eq!(key(KeyCode::KEY_ESC, 2), None);
        assert_eq!(
            key(KeyCode::KEY_A, 1),
            Some(InputKind::Key {
                key: "Key".into(),
                pressed: true
            })
        );
    }

    #[test]
    fn one_motion_per_report_and_lost_events_stop_monitoring() {
        use evdev::{RelativeAxisEvent, SynchronizationEvent};
        let mut report = Report::default();
        for (axis, value) in [(Rel::REL_X, -5), (Rel::REL_Y, 5)] {
            assert_eq!(
                report
                    .push(RelativeAxisEvent::new(axis, value).into())
                    .unwrap(),
                None
            );
        }
        let sync = SynchronizationEvent::new(Syn::SYN_REPORT, 0);
        assert_eq!(
            report.push(sync.into()).unwrap(),
            Some(InputKind::Motion { dx: -5., dy: 5. })
        );
        assert_eq!(report.push(sync.into()).unwrap(), None);
        assert!(
            report
                .push(SynchronizationEvent::new(Syn::SYN_DROPPED, 0).into())
                .is_err()
        );
    }

    #[test]
    fn clicks_and_scroll_are_takeover_only() {
        let mut report = Report::default();
        assert_eq!(
            report
                .push(KeyEvent::new(KeyCode::BTN_LEFT, 1).into())
                .unwrap(),
            Some(InputKind::Button {
                button: MouseButton::Left,
                pressed: true,
                on_overlay: false
            })
        );
        assert_eq!(
            report
                .push(evdev::RelativeAxisEvent::new(Rel::REL_WHEEL, -1).into())
                .unwrap(),
            Some(InputKind::Scroll { delta: -1 })
        );
    }
}
