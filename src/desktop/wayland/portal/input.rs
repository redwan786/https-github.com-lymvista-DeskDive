//! RemoteDesktop notifications share the grant and connection used by ScreenCast.
use super::*;
use ashpd::desktop::remote_desktop::{
    Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions,
};
use tokio::sync::mpsc as queue;

pub(super) struct Remote {
    proxy: RemoteDesktop,
    pub(super) session: ashpd::desktop::Session<RemoteDesktop>,
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Move(u32, f64, f64),
    Button(MouseButton, bool),
    Scroll(i32),
    Key(i32, bool),
}

pub fn motion(monitors: &[WaylandMonitor], x: i32, y: i32) -> Result<Command, DesktopError> {
    let m = monitors
        .iter()
        .find(|m| m.info.bounds.contains(x, y))
        .ok_or_else(|| DesktopError::InvalidInput("outside shared monitors".into()))?;
    let node = m
        .info
        .id
        .strip_prefix("portal-")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| unavailable("missing portal stream"))?;
    // NotifyPointerMotionAbsolute uses stream pixels. Mutter applies output scaling.
    let b = m.info.bounds;
    Ok(Command::Move(
        node,
        f64::from(x.abs_diff(b.x)),
        f64::from(y.abs_diff(b.y)),
    ))
}

impl Remote {
    pub(super) async fn request(
        bus: zbus::Connection,
        cast: &Screencast,
        options: SelectSourcesOptions,
    ) -> Result<(Self, Vec<Stream>, OwnedFd), Error> {
        let proxy = RemoteDesktop::with_connection(bus).await?;
        let session = proxy.create_session(Default::default()).await?;
        let devices = DeviceType::KEYBOARD | DeviceType::POINTER;
        proxy
            .select_devices(
                &session,
                SelectDevicesOptions::default().set_devices(devices),
            )
            .await?
            .response()?;
        cast.select_sources(&session, options).await?.response()?;
        let grant = proxy
            .start(&session, None, Default::default())
            .await?
            .response()?;
        if !grant.devices().contains(devices)
            || grant.streams().is_empty()
            || grant
                .streams()
                .iter()
                .any(|s| s.size().is_none() || s.position().is_none())
        {
            return Err("RemoteDesktop requires keyboard, pointer and a monitor layout".into());
        }
        let fd = cast
            .open_pipe_wire_remote(&session, Default::default())
            .await?;
        Ok((Self { proxy, session }, grant.streams().to_vec(), fd))
    }

    async fn notify(&self, event: Command) -> ashpd::Result<()> {
        let state = |pressed| {
            if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            }
        };
        let session = &self.session;
        match event {
            Command::Move(node, x, y) => {
                self.proxy
                    .notify_pointer_motion_absolute(session, node, x, y, Default::default())
                    .await
            }
            Command::Button(button, down) => {
                let code = match button {
                    MouseButton::Left => evdev::KeyCode::BTN_LEFT,
                    MouseButton::Right => evdev::KeyCode::BTN_RIGHT,
                    MouseButton::Middle => evdev::KeyCode::BTN_MIDDLE,
                };
                self.proxy
                    .notify_pointer_button(
                        session,
                        i32::from(code.code()),
                        state(down),
                        Default::default(),
                    )
                    .await
            }
            Command::Scroll(delta) => {
                self.proxy
                    .notify_pointer_axis_discrete(
                        session,
                        Axis::Vertical,
                        -delta.signum(),
                        Default::default(),
                    )
                    .await
            }
            Command::Key(sym, down) => {
                self.proxy
                    .notify_keyboard_keysym(session, sym, state(down), Default::default())
                    .await
            }
        }
    }

    // Driver methods are synchronous, including release on cancellation. Serialize
    // calls on the portal runtime, independent of the caller's Tokio executor.
    pub(super) fn listen(self: &Arc<Self>, rt: &tokio::runtime::Runtime) -> Sender {
        let (tx, mut rx) = queue::channel::<Request>(1);
        let remote = self.clone();
        rt.spawn(async move {
            while let Some((deadline, event, reply)) = rx.recv().await {
                if Instant::now() >= deadline {
                    break;
                }
                let result =
                    tokio::time::timeout(Duration::from_millis(250), remote.notify(event)).await;
                if !matches!(result, Ok(Ok(()))) || reply.send(()).is_err() {
                    // A timed-out press may already have reached the compositor.
                    break;
                }
            }
            drop(rx);
            let _ = tokio::time::timeout(Duration::from_secs(1), remote.session.close()).await;
        });
        Sender(tx)
    }
}

type Request = (Instant, Command, mpsc::Sender<()>);
pub(super) struct Sender(queue::Sender<Request>);

impl Command {
    pub fn is_release(&self) -> bool {
        matches!(self, Self::Key(_, false) | Self::Button(_, false))
    }
}

impl Capture {
    pub fn has_input(&self) -> bool {
        self.input
            .as_ref()
            .is_some_and(|sender| !sender.0.is_closed())
    }

    pub fn check_layout(&self, monitors: &[WaylandMonitor]) -> Result<(), DesktopError> {
        for monitor in monitors {
            let frame = self
                .feeds
                .get(&monitor.info.id)
                .ok_or_else(|| unavailable("missing monitor"))?;
            let bounds = monitor.info.bounds;
            if frame.has_changed().is_err()
                || !frame
                    .borrow()
                    .as_ref()
                    .is_some_and(|f| f.dimensions() == (bounds.width, bounds.height))
            {
                return Err(unavailable("monitor changed or sharing paused"));
            }
        }
        Ok(())
    }

    pub fn send(&self, event: Command) -> Result<(), DesktopError> {
        let sender = self
            .input
            .as_ref()
            .ok_or_else(|| unavailable("no control grant"))?;
        let (tx, rx) = mpsc::channel();
        sender
            .0
            .try_send((Instant::now() + Duration::from_millis(250), event, tx))
            .map_err(|_| unavailable("RemoteDesktop not ready"))?;
        rx.recv_timeout(Duration::from_millis(500))
            .map_err(|_| unavailable("RemoteDesktop notification failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn driver_sends_ordered_input_and_can_release_after_stream_loss() {
        let monitors =
            place_monitors(vec![fact(1, Some((0, 0)), Some((2, 2)), (2, 2)).unwrap()]).unwrap();
        let (frames, rx) = tokio::sync::watch::channel(Some(Arc::new(RgbaImage::new(2, 2))));
        let (tx, mut commands) = queue::channel::<Request>(1);
        let desktop = WaylandDesktop {
            core: Arc::new(WaylandCore {
                desktop: Default::default(),
                monitoring: physical::Monitoring::for_test(true),
            }),
            monitors: Arc::new(Mutex::new(monitors)),
            capture: Arc::new(Mutex::new(CaptureTool::Portal)),
            portal: Some(Arc::new(Capture {
                feeds: HashMap::from([("portal-1".into(), rx)]),
                input: Some(Sender(tx)),
            })),
        };
        let worker = std::thread::spawn(move || {
            let mut sent = vec![];
            while let Some((_, cmd, reply)) = commands.blocking_recv() {
                sent.push(cmd);
                reply.send(()).unwrap();
            }
            sent
        });
        let obs = desktop.observe(Default::default()).await.unwrap();
        desktop.type_text("ä@").await.unwrap();
        desktop
            .apply(
                obs.observation_id,
                Primitive::Press {
                    button: MouseButton::Left,
                },
                Default::default(),
            )
            .await
            .unwrap();
        drop(frames);
        assert!(desktop.key("enter", true).is_err());
        desktop.release_all_inputs().await.unwrap();
        drop(desktop);
        use Command::{Button, Key};
        assert_eq!(
            worker.join().unwrap(),
            vec![
                Key(0xe4, true),
                Key(0xe4, false),
                Key(64, true),
                Key(64, false),
                Button(MouseButton::Left, true),
                Button(MouseButton::Left, false)
            ]
        );
    }

    #[test]
    fn reject_paused_resized_and_closed_streams_before_sending_input() {
        let monitors =
            place_monitors(vec![fact(1, Some((0, 0)), Some((2, 2)), (2, 2)).unwrap()]).unwrap();
        let (tx, rx) = tokio::sync::watch::channel(None);
        let capture = Capture {
            feeds: HashMap::from([("portal-1".into(), rx)]),
            input: None,
        };
        assert!(capture.check_layout(&monitors).is_err());
        tx.send_replace(Some(Arc::new(RgbaImage::new(1, 1))));
        assert!(capture.check_layout(&monitors).is_err());
        tx.send_replace(Some(Arc::new(RgbaImage::new(2, 2))));
        assert!(capture.check_layout(&monitors).is_ok());
        assert!(capture.send(Command::Scroll(1)).is_err());
        drop(tx);
        assert!(capture.check_layout(&monitors).is_err());
    }

    #[test]
    fn motion_is_local_to_the_selected_stream_in_native_pixels() {
        let monitors = place_monitors(vec![
            fact(9, Some((0, 0)), Some((2880, 1620)), (3840, 2160)).unwrap(),
            fact(7, Some((-1920, 0)), Some((1920, 1080)), (1920, 1080)).unwrap(),
        ])
        .unwrap();
        let bounds = monitors[1].info.bounds;
        assert_eq!(
            motion(&monitors, bounds.x + 1920, bounds.y + 1080).unwrap(),
            Command::Move(9, 1920., 1080.)
        );
        assert_eq!(
            motion(
                &monitors,
                monitors[0].info.bounds.x,
                monitors[0].info.bounds.y
            )
            .unwrap(),
            Command::Move(7, 0., 0.)
        );
        assert!(motion(&monitors, bounds.x + 3840, bounds.y).is_err());
    }
}
