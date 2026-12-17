//! One portal session per backend. Only selected monitor streams enter the layout.

pub(super) mod input;
mod pixels;
mod stream;
mod token;

use super::*;
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream},
};
use std::os::fd::OwnedFd;

pub(super) const TIMEOUT: Duration = Duration::from_secs(105);
type Error = Box<dyn std::error::Error>;
enum Session {
    Observe(ashpd::desktop::Session<Screencast>),
    Control(Arc<input::Remote>),
}

async fn request(control: bool) -> Result<(Session, Vec<Stream>, OwnedFd), Error> {
    let bus = zbus::Connection::session().await?;
    let portal = Screencast::with_connection(bus.clone()).await?;
    let mut options = SelectSourcesOptions::default()
        .set_sources(SourceType::MONITOR)
        .set_multiple(true);
    if portal
        .available_cursor_modes()
        .await?
        .contains(CursorMode::EMBEDDED)
    {
        options = options.set_cursor_mode(CursorMode::EMBEDDED);
    }
    if control {
        // Never reuse a screen-only restore token for control, or persist input access.
        let (remote, streams, fd) = input::Remote::request(bus, &portal, options).await?;
        return Ok((Session::Control(Arc::new(remote)), streams, fd));
    }
    let session = portal.create_session(Default::default()).await?;
    let path = token::path().filter(|_| portal.version() >= 4);
    if let Some(path) = &path {
        let saved = std::fs::read_to_string(path).ok();
        options = options
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(saved.as_deref());
    }
    portal.select_sources(&session, options).await?.response()?;
    let grant = portal
        .start(&session, None, Default::default())
        .await?
        .response()?;
    if let Some(path) = path {
        if let Some(value) = grant.restore_token() {
            if let Err(e) = token::save(&path, value) {
                tracing::warn!("Could not save portal restore token: {e}");
            }
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    let streams = grant.streams();
    if streams.is_empty()
        || (streams.len() > 1
            && streams
                .iter()
                .any(|s| s.position().is_none() || s.size().is_none()))
    {
        return Err("portal did not provide a usable monitor layout".into());
    }
    let fd = portal
        .open_pipe_wire_remote(&session, Default::default())
        .await?;
    Ok((Session::Observe(session), streams.to_vec(), fd))
}

pub(super) struct Capture {
    feeds: HashMap<String, stream::Receiver>,
    input: Option<input::Sender>,
}

type Feeds = (Vec<Stream>, Vec<stream::Receiver>, Option<input::Sender>);

fn worker(control: bool, ready: &mpsc::Sender<Result<Feeds, String>>) -> Result<(), Error> {
    // The synchronous backend may be opened from within a Tokio runtime.
    // Keep the session bus alive while PipeWire dispatches on this thread.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let (session, sources, fd) = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(90), request(control)).await
    })??;
    let nodes = sources.iter().map(Stream::pipe_wire_node_id).collect();
    let input = match &session {
        Session::Observe(_) => None,
        Session::Control(remote) => Some(remote.listen(&rt)),
    };
    let result = stream::run(fd, nodes, |frames| {
        ready.send(Ok((sources, frames, input))).is_ok()
    });
    rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            match session {
                Session::Observe(session) => session.close().await,
                Session::Control(remote) => remote.session.close().await,
            }
        })
        .await;
    });
    result
}

fn unavailable(reason: impl std::fmt::Display) -> DesktopError {
    DesktopError::Unavailable(format!("ScreenCast portal: {reason}"))
}

pub(super) fn open() -> Result<WaylandDesktop, DesktopError> {
    // Keep normal sessions observation-only until a local HUD can stop input
    // and protect physical confirmation. Only the live test requests control.
    open_session(false)
}

fn open_session(control: bool) -> Result<WaylandDesktop, DesktopError> {
    if control
        && (std::env::var("DESKDIVE_WAYLAND_INPUT").as_deref() != Ok("1")
            || !matches!(monitoring_status(), Some(Ok(()))))
    {
        return Err(unavailable(
            "control requires explicit input and working monitoring",
        ));
    }
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("deskdive-portal".into())
        .spawn(move || {
            if let Err(e) = worker(control, &tx)
                && tx.send(Err(e.to_string())).is_err()
            {
                tracing::warn!("ScreenCast stream ended: {e}");
            }
        })
        .map_err(unavailable)?;
    let (sources, frames, input) = rx
        .recv_timeout(TIMEOUT)
        .map_err(unavailable)?
        .map_err(unavailable)?;
    let mut facts = Vec::new();
    let mut feeds = HashMap::new();
    for (source, frame) in sources.into_iter().zip(frames) {
        let size = latest(&frame)?.dimensions();
        let monitor = fact(
            source.pipe_wire_node_id(),
            source.position(),
            source.size(),
            size,
        )?;
        feeds.insert(monitor.name.clone(), frame);
        facts.push(monitor);
    }
    Ok(WaylandDesktop {
        core: Arc::default(),
        monitors: Arc::new(Mutex::new(place_monitors(facts)?)),
        capture: Arc::new(Mutex::new(CaptureTool::Portal)),
        portal: Some(Arc::new(Capture { feeds, input })),
    })
}

fn latest(rx: &stream::Receiver) -> Result<Arc<RgbaImage>, DesktopError> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        rx.has_changed()
            .map_err(|_| unavailable("sharing stopped"))?;
        if let Some(frame) = rx.borrow().clone() {
            return Ok(frame);
        }
        if Instant::now() >= deadline {
            return Err(unavailable("no readable frame after PipeWire paused"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Capture {
    pub(super) fn capture(
        &self,
        monitors: &[WaylandMonitor],
        bounds: Rect,
    ) -> Result<RgbaImage, DesktopError> {
        let targets = capture_targets(monitors, bounds)?;
        let mut canvas = blank_canvas(bounds)?;
        for monitor in targets {
            let frame = latest(&self.feeds[&monitor.info.id])?;
            let rect = monitor.info.bounds;
            if frame.dimensions() != (rect.width, rect.height) {
                return Err(unavailable("monitor size changed; restart capture"));
            }
            copy_monitor(&mut canvas, bounds, &frame, rect);
        }
        Ok(canvas)
    }
}

fn fact(
    node: u32,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    native: (u32, u32),
) -> Result<MonitorFact, DesktopError> {
    let (x, y) = position.unwrap_or_default();
    let (width, height) = size.unwrap_or((native.0 as i32, native.1 as i32));
    if width <= 0 || height <= 0 {
        return Err(DesktopError::Backend("invalid portal monitor size".into()));
    }
    Ok(MonitorFact {
        name: format!("portal-{node}"),
        native,
        logical: Rect {
            x,
            y,
            width: width as u32,
            height: height as u32,
        },
        scale: f64::from(native.0) / f64::from(width),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requests desktop control and moves the pointer once on a real Wayland session"]
    async fn live_remote_desktop_pointer() {
        use futures::StreamExt;
        let desktop = open_session(true).unwrap();
        let mut events = desktop.input_events();
        assert!(desktop.caps().physical_input_monitoring);
        assert!(!desktop.caps().input_injection);
        let observation = desktop.observe(Default::default()).await.unwrap();
        let [monitor] = observation.monitors.as_slice() else {
            panic!("share exactly one monitor");
        };
        eprintln!("Move the mouse, then tap Escape to test motion on this monitor");
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut moved = false;
            while let Some(event) = events.next().await {
                let event = event.unwrap();
                match event.kind {
                    InputKind::Motion { dx, dy } if dx.hypot(dy) > 6. => moved = true,
                    InputKind::Key { key, pressed: true }
                        if moved && event.source == InputSource::Physical && key == "Escape" =>
                    {
                        return;
                    }
                    _ => {}
                }
            }
            panic!("monitoring ended");
        })
        .await
        .expect("no physical takeover signals");
        let (x, y) = NormPoint { x: 0.5, y: 0.5 }
            .to_pixel(monitor.bounds)
            .unwrap();
        desktop.move_to(x, y).unwrap();
    }

    #[test]
    fn places_fractional_streams_from_logical_positions_and_pixel_dimensions() {
        let monitors = place_monitors(vec![
            fact(1, Some((0, 0)), Some((2880, 1620)), (3840, 2160)).unwrap(),
            fact(2, Some((-1920, 0)), Some((1920, 1080)), (1920, 1080)).unwrap(),
        ])
        .unwrap();
        assert_eq!(monitors[0].info.id, "portal-2");
        assert_eq!(monitors[1].info.bounds.x, 2560);
        assert_eq!(monitors[1].info.scale_factor, 4.0 / 3.0);
        assert!(fact(1, None, Some((0, 1)), (2, 2)).is_err());
    }

    #[test]
    fn stopped_sharing_never_replays_the_last_frame() {
        let (tx, rx) = tokio::sync::watch::channel(Some(Arc::new(RgbaImage::new(1, 1))));
        assert!(latest(&rx).is_ok());
        drop(tx);
        assert!(latest(&rx).is_err());
    }

    #[test]
    fn selected_monitor_uses_its_own_latest_frame_even_when_granted_last() {
        let monitors = place_monitors(vec![
            fact(7, Some((1, 0)), Some((1, 1)), (1, 1)).unwrap(),
            fact(8, Some((0, 0)), Some((1, 1)), (1, 1)).unwrap(),
        ])
        .unwrap();
        let (tx, rx) = tokio::sync::watch::channel(None);
        let capture = Capture {
            feeds: HashMap::from([("portal-8".into(), rx)]),
            input: None,
        };
        let bounds = monitors[0].info.bounds;
        for color in [[1, 2, 3, 255], [3, 2, 1, 255]] {
            let frame = RgbaImage::from_pixel(1, 1, image::Rgba(color));
            tx.send_replace(Some(Arc::new(frame)));
            assert_eq!(capture.capture(&monitors, bounds).unwrap().as_raw(), &color);
        }
        tx.send_replace(Some(Arc::new(RgbaImage::new(2, 1))));
        assert!(capture.capture(&monitors, bounds).is_err());
    }
}
