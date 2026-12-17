use std::{os::fd::OwnedFd, sync::Arc, time::Duration};

use image::RgbaImage;
use pipewire as pw;
use pw::{
    properties::properties,
    spa::{
        self,
        param::{
            format::{FormatProperties, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{Pod, Value, serialize::PodSerializer},
    },
};
use tokio::sync::watch;

type Frame = Option<Arc<RgbaImage>>;
pub(super) type Receiver = watch::Receiver<Frame>;

fn formats() -> Vec<u8> {
    let format = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
    );
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(format))
        .unwrap()
        .0
        .into_inner()
}

pub(super) fn run(
    fd: OwnedFd,
    nodes: Vec<u32>,
    ready: impl FnOnce(Vec<Receiver>) -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    pw::init();
    let main = pw::main_loop::MainLoopBox::new(None)?;
    let context = pw::context::ContextBox::new(main.loop_(), None)?;
    let core = context.connect_fd(fd, None)?;
    let mut streams = vec![];
    let mut receivers = vec![];
    let params = formats();
    for node in nodes {
        let stream = pw::stream::StreamBox::new(
            &core,
            "DeskDive",
            properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
            },
        )?;
        let (tx, rx) = watch::channel(None);
        let frames = tx.clone();
        let state = tx.clone();
        let listener = stream
            .add_local_listener_with_user_data(VideoInfoRaw::default())
            .state_changed(move |_, _, _, next| {
                // PipeWire can pause a live node briefly to renegotiate buffers.
                // Discard the old frame until the producer delivers a new one.
                if next == pw::stream::StreamState::Paused {
                    state.send_replace(None);
                }
            })
            .param_changed(|_, info, id, param| {
                if id == spa::param::ParamType::Format.as_raw() {
                    *info = VideoInfoRaw::default();
                    if let Some(p) = param {
                        let _ = info.parse(p);
                    }
                }
            })
            .process(move |stream, info| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(data) = buffer.datas_mut().first_mut() else {
                    return;
                };
                let chunk = data.chunk();
                if chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED) {
                    frames.send_replace(None);
                    return;
                }
                if chunk.size() == 0 {
                    return;
                }
                let offset = chunk.offset() as usize;
                let size = chunk.size() as usize;
                let stride = chunk.stride();
                let bgr = matches!(info.format(), VideoFormat::BGRx | VideoFormat::BGRA);
                let dims = (info.size().width, info.size().height);
                let frame = data
                    .data()
                    .and_then(|d| d.get(offset..offset.checked_add(size)?))
                    .and_then(|bytes| super::pixels::decode(bytes, dims, stride, bgr));
                frames.send_replace(frame.map(Arc::new));
            })
            .register()?;
        stream.connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut [Pod::from_bytes(&params).unwrap()],
        )?;
        streams.push((listener, stream, tx));
        receivers.push(rx);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut startup = Some((ready, receivers));
    while !streams.is_empty() && !streams[0].2.is_closed() {
        let result = main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(50)));
        if result == -libc::EINTR {
            continue;
        }
        if result < 0 {
            return Err(std::io::Error::from_raw_os_error(-result).into());
        }
        // During negotiation each node can pause independently. Publish the layout
        // only after every selected stream is running and has supplied pixels.
        let mut complete = true;
        for (_, stream, tx) in &streams {
            use pw::stream::StreamState::*;
            match stream.state() {
                Error(reason) => return Err(reason.into()),
                Unconnected => return Err("PipeWire stream disconnected".into()),
                Streaming if tx.borrow().is_some() => {}
                _ => complete = false,
            }
        }
        if complete && let Some((ready, receivers)) = startup.take() {
            if !ready(receivers) {
                return Ok(());
            }
        } else if startup.is_some() && std::time::Instant::now() >= deadline {
            return Err("no readable PipeWire frame within 10 seconds".into());
        }
    }
    Ok(())
}
