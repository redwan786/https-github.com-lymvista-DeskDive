//! ARGB surfaces with server-side backing pixmaps. The Canvas never has an
//! input region. The Pill is only explicitly focused while editing.

use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};
use tiny_skia::Pixmap;
use x11rb::{
    connection::Connection,
    cookie::VoidCookie,
    image::{Image, ImageOrder},
    protocol::{
        Event,
        composite::ConnectionExt as _,
        randr::ConnectionExt as _,
        render::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux,
            ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, Gcontext,
            GetInputFocusReply, InputFocus, KeyButMask, NotifyMode, PixmapWrapper, PropMode,
            Rectangle, StackMode, Visualid, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use super::{
    native::{DrawUpdate, Surfaces, UiInput},
    *,
};
use crate::desktop::x11::{HideHook, HudRegistration, PILL_ATOM, keyboard};

type XResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn backend(error: impl std::fmt::Display) -> OverlayError {
    OverlayError::Backend(error.to_string())
}

pub(super) struct Windows {
    conn: Rc<RustConnection>,
    screen: usize,
    root: Window,
    canvas: Layer,
    pill: Layer,
    gc: Gcontext,
    timestamp_atom: u32,
    queued: VecDeque<Event>,
    queued_pre_marker: usize,
    state: u32,
    above: u32,
    cm: u32,
    compositor: bool,
    check_cm_at: Option<Instant>,
    can_reconstruct: bool,
    target: Option<GetInputFocusReply>,
    registration: Option<HudRegistration>,
    dragging: bool,
}

struct Layer {
    window: Window,
    backing: Option<BackingPixmap>,
}

struct BackingPixmap {
    id: PixmapWrapper<Rc<RustConnection>>,
    bounds: Rect,
}

// Keep all cookies until one server barrier acknowledges the entire frame.
struct Frame<'c> {
    conn: &'c Rc<RustConnection>,
    gc: Gcontext,
    pending: Vec<VoidCookie<'c, Rc<RustConnection>>>,
}

impl<'c> Frame<'c> {
    fn new(conn: &'c Rc<RustConnection>, gc: Gcontext) -> Self {
        Self {
            conn,
            gc,
            pending: Vec::new(),
        }
    }

    fn draw(
        &mut self,
        layer: &mut Layer,
        pixels: &Pixmap,
        bounds: Rect,
        damage: Option<&[Rect]>,
        shaped: bool,
    ) -> XResult<()> {
        if (pixels.width(), pixels.height()) != (bounds.width, bounds.height) {
            return Err("X11 raster does not match window bounds".into());
        }
        let old = layer.backing.as_ref().map(|b| b.bounds);
        let resized = old.is_none_or(|b| (b.width, b.height) != (bounds.width, bounds.height));
        let c = self.conn;
        let window = layer.window;
        if resized {
            let id = c.generate_id()?;
            c.create_pixmap(
                32,
                id,
                window,
                bounds.width.try_into()?,
                bounds.height.try_into()?,
            )?
            .check()?;
            layer.backing = Some(BackingPixmap {
                id: PixmapWrapper::for_pixmap(c.clone(), id),
                bounds,
            });
        }
        let backing = layer.backing.as_mut().unwrap();
        backing.bounds = bounds;
        let pixmap = backing.id.pixmap();
        let full = [Rect {
            x: 0,
            y: 0,
            ..bounds
        }];
        let regions = if resized {
            &full
        } else {
            damage.unwrap_or(&full)
        };
        for &region in regions {
            if let Some(r) = clip(region, bounds)? {
                let image = native_image(c, pixels, r)?;
                self.pending
                    .extend(image.put(c, pixmap, self.gc, r.x, r.y)?);
            }
        }
        if resized {
            // The server also uses the retained pixels while remapping, before
            // the event loop has an opportunity to handle Expose.
            self.pending.push(c.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().background_pixmap(pixmap),
            )?);
        }
        if old != Some(bounds) {
            self.pending.push(
                c.configure_window(
                    window,
                    &ConfigureWindowAux::new()
                        .x(bounds.x)
                        .y(bounds.y)
                        .width(bounds.width)
                        .height(bounds.height),
                )?,
            );
        }
        if shaped {
            self.pending.push(c.shape_rectangles(
                SO::SET,
                SK::BOUNDING,
                ClipOrdering::UNSORTED,
                window,
                0,
                0,
                &opaque_regions(pixels),
            )?);
        }
        for &region in regions {
            self.repair(layer, region)?;
        }
        Ok(())
    }

    fn repair(&mut self, layer: &Layer, region: Rect) -> XResult<()> {
        if let Some(backing) = &layer.backing
            && let Some(r) = clip(region, backing.bounds)?
        {
            self.pending.push(self.conn.copy_area(
                backing.id.pixmap(),
                layer.window,
                self.gc,
                r.x,
                r.y,
                r.x,
                r.y,
                r.width,
                r.height,
            )?);
        }
        Ok(())
    }

    fn finish(self) -> XResult<()> {
        if !self.pending.is_empty() {
            self.conn.sync()?;
            for request in self.pending {
                request.check()?;
            }
        }
        Ok(())
    }
}

// Damage and Expose coordinates are local, even for a layer on a second monitor.
fn clip(region: Rect, bounds: Rect) -> XResult<Option<Rectangle>> {
    let x = region.x.max(0);
    let y = region.y.max(0);
    let right = region
        .x
        .saturating_add_unsigned(region.width)
        .min(bounds.width as i32);
    let bottom = region
        .y
        .saturating_add_unsigned(region.height)
        .min(bounds.height as i32);
    if right <= x || bottom <= y {
        return Ok(None);
    }
    Ok(Some(Rectangle {
        x: x.try_into()?,
        y: y.try_into()?,
        width: (right - x).try_into()?,
        height: (bottom - y).try_into()?,
    }))
}

fn native_image(conn: &RustConnection, pixels: &Pixmap, r: Rectangle) -> XResult<Image<'static>> {
    let mut image = Image::allocate_native(r.width, r.height, 32, conn.setup())?;
    let little = image.byte_order() == ImageOrder::LsbFirst;
    let stride = pixels.width() as usize * 4;
    let start = r.y as usize * stride + r.x as usize * 4;
    let width = usize::from(r.width) * 4;
    for (source, dest) in pixels.data()[start..]
        .chunks(stride)
        .zip(image.data_mut().chunks_exact_mut(width))
    {
        for (&[r, g, b, a], out) in source[..width]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dest.as_chunks_mut::<4>().0)
        {
            *out = if little { [b, g, r, a] } else { [a, r, g, b] };
        }
    }
    Ok(image)
}

fn argb_visual(conn: &RustConnection, screen: usize) -> XResult<Visualid> {
    let formats = conn.render_query_pict_formats()?.reply()?;
    for visual in formats.screens[screen]
        .depths
        .iter()
        .filter(|d| d.depth == 32)
        .flat_map(|d| &d.visuals)
    {
        if formats.formats.iter().any(|f| {
            let d = &f.direct;
            f.id == visual.format
                && (d.red_shift, d.green_shift, d.blue_shift, d.alpha_shift) == (16, 8, 0, 24)
                && (d.red_mask, d.green_mask, d.blue_mask, d.alpha_mask) == (255, 255, 255, 255)
        }) {
            return Ok(visual.visual);
        }
    }
    Err("XRender ARGB32".into())
}

impl Windows {
    pub(super) fn new() -> Result<Self, OverlayError> {
        Self::connect().map_err(|e| OverlayError::Unavailable(e.to_string()))
    }

    fn connect() -> XResult<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let version = conn.shape_query_version()?.reply()?;
        if (version.major_version, version.minor_version) < (1, 1) {
            return Err("ShapeInput 1.1".into());
        }
        let visual = argb_visual(&conn, screen)?;
        let cmap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, root, visual)?
            .check()?;
        let atom =
            |name: &[u8]| -> XResult<u32> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let cm = atom(format!("_NET_WM_CM_S{screen}").as_bytes())?;
        // Subscribe before taking the initial snapshot so a manager restart
        // cannot be lost between the two. Older servers can lack XFixes.
        let watches_cm = conn
            .xfixes_query_version(1, 0)
            .is_ok_and(|cookie| cookie.reply().is_ok())
            && conn
                .xfixes_select_selection_input(
                    root,
                    cm,
                    SelectionEventMask::SET_SELECTION_OWNER
                        | SelectionEventMask::SELECTION_WINDOW_DESTROY
                        | SelectionEventMask::SELECTION_CLIENT_CLOSE,
                )?
                .check()
                .is_ok();
        let compositor = conn.get_selection_owner(cm)?.reply()?.owner != x11rb::NONE;
        // argb_visual already verified a usable Render format.
        let can_reconstruct = conn.composite_query_version(0, 4).is_ok_and(|cookie| {
            cookie
                .reply()
                .is_ok_and(|v| (v.major_version, v.minor_version) >= (0, 2))
        });
        let timestamp_atom = atom(b"_DESKDIVE_PRESENTED")?;
        let state = atom(b"_NET_WM_STATE")?;
        let above = atom(b"_NET_WM_STATE_ABOVE")?;
        let protocols = atom(b"WM_PROTOCOLS")?;
        let make = |tag: &[u8], events: EventMask| -> XResult<Window> {
            let id = conn.generate_id()?;
            let attrs = CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .override_redirect(1)
                .colormap(cmap)
                .event_mask(events | EventMask::PROPERTY_CHANGE | EventMask::EXPOSURE);
            conn.create_window(
                32,
                id,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &attrs,
            )?
            .check()?;
            conn.change_property32(PropMode::REPLACE, id, atom(tag)?, AtomEnum::CARDINAL, &[1])?
                .check()?;
            conn.change_property32(PropMode::REPLACE, id, state, AtomEnum::ATOM, &[above])?
                .check()?;
            // ICCCM InputHint=false. Do not advertise WM_TAKE_FOCUS.
            conn.change_property32(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0],
            )?
            .check()?;
            conn.change_property32(PropMode::REPLACE, id, protocols, AtomEnum::ATOM, &[])?
                .check()?;
            Ok(id)
        };
        let canvas = make(b"_DESKDIVE_CANVAS", EventMask::NO_EVENT)?;
        conn.shape_rectangles(
            SO::SET,
            SK::INPUT,
            ClipOrdering::UNSORTED,
            canvas,
            0,
            0,
            &[],
        )?
        .check()?;
        let pill = make(
            PILL_ATOM,
            EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::BUTTON1_MOTION
                | EventMask::KEY_PRESS
                | EventMask::FOCUS_CHANGE,
        )?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::STRUCTURE_NOTIFY
                    | EventMask::SUBSTRUCTURE_NOTIFY
                    | EventMask::PROPERTY_CHANGE,
            ),
        )?
        .check()?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, canvas, &CreateGCAux::new().graphics_exposures(0))?
            .check()?;
        Ok(Self {
            conn: Rc::new(conn),
            screen,
            root,
            canvas: Layer {
                window: canvas,
                backing: None,
            },
            pill: Layer {
                window: pill,
                backing: None,
            },
            gc,
            timestamp_atom,
            queued: VecDeque::new(),
            queued_pre_marker: 0,
            state,
            above,
            cm,
            compositor,
            check_cm_at: (!watches_cm).then(Instant::now),
            can_reconstruct,
            target: None,
            registration: None,
            dragging: false,
        })
    }

    // Some WMs (including Metacity) rebuild _NET_WM_STATE on MapNotify.
    // Append only the missing atom so WM-owned flags survive the update.
    fn ensure_above(&self, id: Window) -> XResult<()> {
        let flags = self
            .conn
            .get_property(false, id, self.state, AtomEnum::ATOM, 0, 128)?
            .reply()?;
        if !flags
            .value32()
            .is_some_and(|mut flags| flags.any(|atom| atom == self.above))
        {
            self.conn
                .change_property32(
                    PropMode::APPEND,
                    id,
                    self.state,
                    AtomEnum::ATOM,
                    &[self.above],
                )?
                .check()?;
        }
        Ok(())
    }

    fn raise(&self) -> XResult<()> {
        for id in [self.canvas.window, self.pill.window] {
            self.conn
                .configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?
                .check()?;
        }
        Ok(())
    }

    fn composited(&self) -> XResult<bool> {
        Ok(self.conn.get_selection_owner(self.cm)?.reply()?.owner != x11rb::NONE)
    }

    fn show(&self, visible: bool) -> XResult<()> {
        let c = &self.conn;
        if visible {
            // A simultaneous capture must see the registration before MapWindow.
            if let Some(registration) = &self.registration {
                registration.visible(true);
            }
            for id in [self.canvas.window, self.pill.window] {
                c.map_window(id)?.check()?;
                self.ensure_above(id)?;
            }
            self.raise()?;
            if let Some(registration) = &self.registration {
                registration.after_remap(c, [self.canvas.window, self.pill.window])?;
            }
        } else {
            if let Some(registration) = &self.registration {
                registration.before_unmap(c)?;
            }
            c.unmap_window(self.pill.window)?.check()?;
            c.unmap_window(self.canvas.window)?.check()?;
        }
        c.sync()?;
        if !visible {
            if self.composited()? {
                // The manager repaints asynchronously after UnmapNotify.
                std::thread::sleep(Duration::from_millis(34));
                c.sync()?;
            }
            if let Some(registration) = &self.registration {
                registration.visible(false);
            }
        }
        Ok(())
    }

    fn editing(&mut self, active: bool) -> XResult<()> {
        let c = &self.conn;
        if active && self.target.is_none() {
            let target = c.get_input_focus()?.reply()?;
            c.set_input_focus(
                InputFocus::POINTER_ROOT,
                self.pill.window,
                x11rb::CURRENT_TIME,
            )?
            .check()?;
            self.target = Some(target);
        } else if !active
            && let Some(target) = self.target.take()
            && c.get_input_focus()?.reply()?.focus == self.pill.window
        {
            // Do not steal focus back if the user switched applications.
            c.set_input_focus(target.revert_to, target.focus, x11rb::CURRENT_TIME)?
                .check()?;
        }
        Ok(())
    }

    // PropertyNotify uses the same server clock as ButtonPress. The checked
    // write is a barrier after the pixels and mapping, not an animation tick.
    fn timestamp(&mut self) -> XResult<u32> {
        let marker = self.conn.change_property32(
            PropMode::REPLACE,
            self.pill.window,
            self.timestamp_atom,
            AtomEnum::CARDINAL,
            &[1],
        )?;
        let sequence = marker.sequence_number() as u16;
        marker.check()?;
        while let Some(event) = self.conn.poll_for_event()? {
            if let Event::PropertyNotify(e) = &event
                && e.window == self.pill.window
                && e.atom == self.timestamp_atom
                && e.sequence == sequence
            {
                // Queue order also distinguishes presses in the marker's own millisecond.
                self.queued_pre_marker = self.queued.len();
                return Ok(e.time);
            }
            // Earlier events must still reach the next input batch in order.
            self.queued.push_back(event);
        }
        Err("missing HUD presentation timestamp".into())
    }

    fn inputs(&mut self) -> XResult<Vec<UiInput>> {
        let mut inputs = Vec::new();
        let mut restack = false;
        let mut check_cm = self.check_cm_at.is_some_and(|at| Instant::now() >= at);
        let mut frame = Frame::new(&self.conn, self.gc);
        loop {
            let (event, pre_marker) = if let Some(event) = self.queued.pop_front() {
                let before = self.queued_pre_marker > 0;
                if before {
                    self.queued_pre_marker -= 1;
                }
                (event, before)
            } else if let Some(event) = self.conn.poll_for_event()? {
                (event, false)
            } else {
                break;
            };
            match event {
                Event::Expose(e) => {
                    let layer = if e.window == self.canvas.window {
                        &self.canvas
                    } else {
                        &self.pill
                    };
                    frame.repair(
                        layer,
                        Rect {
                            x: e.x.into(),
                            y: e.y.into(),
                            width: e.width.into(),
                            height: e.height.into(),
                        },
                    )?;
                }
                Event::XfixesSelectionNotify(e) if e.selection == self.cm => check_cm = true,
                Event::PropertyNotify(e) if e.window == self.root => {
                    if e.atom == u32::from(AtomEnum::RESOURCE_MANAGER) {
                        inputs.push(UiInput::Redraw);
                    }
                }
                Event::PropertyNotify(e)
                    if e.atom == self.state
                        && e.state == x11rb::protocol::xproto::Property::NEW_VALUE =>
                {
                    self.ensure_above(e.window)?;
                }
                Event::ButtonPress(e) if e.event == self.pill.window && e.detail == 1 => {
                    let local = (e.event_x.into(), e.event_y.into());
                    let root = (e.root_x.into(), e.root_y.into());
                    inputs.push(UiInput::RootClick {
                        local,
                        root,
                        time: e.time,
                        predates: pre_marker,
                    });
                    self.dragging = true;
                    inputs.push(UiInput::DragStart { local, root });
                }
                Event::MotionNotify(e)
                    if e.event == self.pill.window && e.state.contains(KeyButMask::BUTTON1) =>
                {
                    let root = (e.root_x.into(), e.root_y.into());
                    if let Some(UiInput::DragMove { root: prev }) = inputs.last_mut() {
                        *prev = root;
                    } else {
                        inputs.push(UiInput::DragMove { root });
                    }
                }
                Event::ButtonRelease(e) if e.event == self.pill.window && e.detail == 1 => {
                    self.dragging = false;
                    inputs.push(UiInput::DragEnd {
                        root: (e.root_x.into(), e.root_y.into()),
                    });
                }
                Event::KeyPress(e) if e.event == self.pill.window && self.target.is_some() => {
                    if e.state
                        .intersects(KeyButMask::CONTROL | KeyButMask::MOD1 | KeyButMask::MOD4)
                    {
                        continue;
                    }
                    let sym = keyboard::editor_symbol(&self.conn, e.detail, e.state)?;
                    match sym {
                        keyboard::RETURN | 0xff8d => inputs.push(UiInput::Enter),
                        keyboard::BACKSPACE => inputs.push(UiInput::Backspace),
                        keyboard::ESCAPE => inputs.push(UiInput::Escape),
                        0x20..=0x7e | 0xa0..=0xff | 0x01000000..=0x0110ffff => {
                            if let Some(ch) = char::from_u32(sym & 0x00ffffff) {
                                inputs.push(UiInput::Text(ch.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                Event::FocusOut(e)
                    if e.event == self.pill.window
                        && e.mode == NotifyMode::NORMAL
                        && self.target.is_some()
                        && self.conn.get_input_focus()?.reply()?.focus != self.pill.window =>
                {
                    self.target = None;
                    inputs.push(UiInput::FocusLost);
                }
                Event::ConfigureNotify(e) if e.window == self.root => {
                    if let Some(registration) = &self.registration {
                        registration.changed();
                    }
                    inputs.push(UiInput::Redraw);
                }
                // override_redirect surfaces bypass WM stacking policy. Only
                // respond to regular clients, never to our own ConfigureNotify.
                Event::MapNotify(e) if !e.override_redirect => restack = true,
                Event::ConfigureNotify(e) if !e.override_redirect => restack = true,
                Event::Error(e) => return Err(format!("{e:?}").into()),
                _ => {}
            }
        }
        frame.finish()?;
        // Recover if another client or WM stole the passive grab so ButtonRelease never arrived.
        if self.dragging
            && let Ok(cookie) = self.conn.query_pointer(self.root)
            && let Ok(reply) = cookie.reply()
            && !reply.mask.contains(KeyButMask::BUTTON1)
        {
            self.dragging = false;
            inputs.push(UiInput::DragEnd {
                root: (reply.root_x.into(), reply.root_y.into()),
            });
        }
        if check_cm {
            if let Some(next) = &mut self.check_cm_at {
                *next = Instant::now() + Duration::from_secs(1);
            }
            let composited = self.composited()?;
            if composited != self.compositor {
                self.compositor = composited;
                if let Some(registration) = &self.registration {
                    registration.compositor(composited);
                }
                // Drop the old bounding shape. Until the new frame arrives,
                // never expose transparent ARGB pixels to an uncomposited root.
                if composited {
                    self.conn
                        .shape_mask(SO::SET, SK::BOUNDING, self.canvas.window, 0, 0, x11rb::NONE)?
                        .check()?;
                } else {
                    self.conn
                        .shape_rectangles(
                            SO::SET,
                            SK::BOUNDING,
                            ClipOrdering::UNSORTED,
                            self.canvas.window,
                            0,
                            0,
                            &[],
                        )?
                        .check()?;
                }
                inputs.push(UiInput::Redraw);
            }
        }
        if restack {
            self.raise()?;
        }
        Ok(inputs)
    }
}

fn xft_scale(resources: &[u8]) -> Option<f32> {
    let mut values = std::str::from_utf8(resources)
        .ok()?
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == "Xft.dpi").then_some(value.trim())
        });
    let dpi = values.next()?.parse::<f32>().ok()?;
    if values.next().is_some() || !dpi.is_finite() || dpi <= 0.0 {
        return None;
    }
    Some((dpi / 96.0).clamp(1.0, 3.0))
}

fn opaque_regions(pixels: &Pixmap) -> Vec<Rectangle> {
    let mut regions = Vec::new();
    let width = pixels.width() as usize;
    for (y, row) in pixels.data().chunks_exact(width * 4).enumerate() {
        let mut x = 0;
        while x < width {
            if row[x * 4 + 3] < 32 {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && row[x * 4 + 3] >= 32 {
                x += 1;
            }
            regions.push(Rectangle {
                x: start as i16,
                y: y as i16,
                width: (x - start) as u16,
                height: 1,
            });
        }
    }
    regions
}

impl Surfaces for Windows {
    fn set_visibility_hook(&mut self, hook: HideHook) -> Result<(), OverlayError> {
        self.registration = Some(HudRegistration::new(
            self.screen,
            self.root,
            self.canvas.window,
            self.pill.window,
            self.compositor,
            hook,
        ));
        Ok(())
    }

    fn presentation_time(&mut self) -> Result<Option<u32>, OverlayError> {
        self.timestamp().map(Some).map_err(backend)
    }

    fn capture_strategy(&self) -> Result<CaptureStrategy, OverlayError> {
        // A newly started compositor must have reached the capture registry.
        // A recently exited one must still pass a fresh ownership check.
        if self.registration.is_some()
            && self.compositor
            && self.can_reconstruct
            && self.composited().map_err(backend)?
        {
            Ok(CaptureStrategy::Reconstruct)
        } else {
            Ok(CaptureStrategy::Hide)
        }
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>, OverlayError> {
        let p = self
            .conn
            .query_pointer(self.root)
            .map_err(backend)?
            .reply()
            .map_err(backend)?;
        Ok(p.same_screen.then_some((p.root_x.into(), p.root_y.into())))
    }

    fn supports_partial_canvas_updates(&self) -> bool {
        true
    }

    fn supports_transient_canvas(&self) -> bool {
        self.compositor
    }

    fn pill_scale(&self) -> Result<f32, OverlayError> {
        if let Ok(cookie) = self.conn.get_property(
            false,
            self.root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            65_536,
        ) && let Ok(reply) = cookie.reply()
            && reply.format == 8
            && reply.bytes_after == 0
            && let Some(scale) = xft_scale(&reply.value)
        {
            return Ok(scale);
        }
        Ok(1.0)
    }

    fn workspace(&self) -> Result<Rect, OverlayError> {
        let geom = self
            .conn
            .get_geometry(self.root)
            .map_err(backend)?
            .reply()
            .map_err(backend)?;
        Ok(Rect {
            x: 0,
            y: 0,
            width: geom.width.into(),
            height: geom.height.into(),
        })
    }
    fn pill_dock(&self) -> Result<Rect, OverlayError> {
        // The primary RandR monitor hosts the Pill; the root window is the
        // union of every display, including dead space between them.
        if let Ok(cookie) = self.conn.randr_get_monitors(self.root, true)
            && let Ok(reply) = cookie.reply()
            && let Some(m) = reply
                .monitors
                .iter()
                .find(|m| m.primary)
                .or_else(|| reply.monitors.first())
        {
            return Ok(Rect {
                x: m.x.into(),
                y: m.y.into(),
                width: m.width.into(),
                height: m.height.into(),
            });
        }
        self.workspace()
    }
    fn move_pill(&mut self, pill_bounds: Rect) -> Result<bool, OverlayError> {
        let Some(backing) = self.pill.backing.as_mut() else {
            return Ok(false);
        };
        if (backing.bounds.width, backing.bounds.height) != (pill_bounds.width, pill_bounds.height)
        {
            return Ok(false);
        }
        if (backing.bounds.x, backing.bounds.y) != (pill_bounds.x, pill_bounds.y) {
            self.conn
                .configure_window(
                    self.pill.window,
                    &ConfigureWindowAux::new().x(pill_bounds.x).y(pill_bounds.y),
                )
                .map_err(backend)?
                .check()
                .map_err(backend)?;
            backing.bounds.x = pill_bounds.x;
            backing.bounds.y = pill_bounds.y;
        }
        Ok(true)
    }
    fn draw(
        &mut self,
        canvas: Option<&Pixmap>,
        pill: &Pixmap,
        workspace: Rect,
        pill_bounds: Rect,
    ) -> Result<(), OverlayError> {
        self.draw_update(DrawUpdate {
            canvas,
            pill,
            workspace,
            pill_bounds,
            damage: None,
            pill_dirty: true,
            pill_damage: None,
        })
    }
    fn draw_update(&mut self, update: DrawUpdate<'_>) -> Result<(), OverlayError> {
        let mut frame = Frame::new(&self.conn, self.gc);
        if let Some(canvas) = update.canvas {
            frame
                .draw(
                    &mut self.canvas,
                    canvas,
                    update.workspace,
                    update.damage,
                    !self.compositor,
                )
                .map_err(backend)?;
        }
        if update.pill_dirty {
            // Only the orb pulses. Its pixels never change the outer shape.
            let orb = update.pill_damage.filter(|_| {
                self.pill
                    .backing
                    .as_ref()
                    .is_some_and(|b| b.bounds == update.pill_bounds)
            });
            frame
                .draw(
                    &mut self.pill,
                    update.pill,
                    update.pill_bounds,
                    orb.as_ref().map(std::slice::from_ref),
                    orb.is_none(),
                )
                .map_err(backend)?;
        }
        frame.finish().map_err(backend)
    }
    fn set_visible(&mut self, visible: bool) -> Result<(), OverlayError> {
        if !visible {
            self.dragging = false;
        }
        self.show(visible).map_err(backend)
    }
    fn set_editing(&mut self, editing: bool) -> Result<(), OverlayError> {
        self.editing(editing).map_err(backend)
    }
    fn poll(&mut self) -> Result<Vec<UiInput>, OverlayError> {
        self.inputs().map_err(backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xft_dpi_must_be_unambiguous_and_finite() {
        assert_eq!(xft_scale(b"! Xft.dpi: 300\nXft.dpi:\t144.0\n"), Some(1.5));
        assert_eq!(xft_scale(b"Xft.dpi: 480"), Some(3.0));
        for invalid in [
            "OtherXft.dpi: 192",
            "Xft.dpi: 192\nXft.dpi: 144",
            "Xft.dpi: -1",
            "Xft.dpi: nan",
            "Xft.dpi: inf",
        ] {
            assert_eq!(xft_scale(invalid.as_bytes()), None);
        }
    }

    #[test]
    fn isolated_xvfb_damage_and_exposure() -> XResult<()> {
        // This test changes a root property and the CM selection. Keep both
        // operations on a private server even when DISPLAY is already set.
        const CHILD: &str = "DESKDIVE_XVFB_SURFACE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new("xvfb-run")
                .args(["-a", "-n", "152"])
                .arg(std::env::current_exe()?)
                .args([
                    "--exact",
                    "overlay::x11::tests::isolated_xvfb_damage_and_exposure",
                ])
                .env(CHILD, "1")
                .status();
            if matches!(&status, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                eprintln!("Skipping X11 surface test because xvfb-run is unavailable.");
                return Ok(());
            }
            assert!(status?.success());
            return Ok(());
        }
        let mut hud = Windows::new()?;
        hud.set_visibility_hook(std::sync::Arc::new(|_| Ok(())))?;
        let conn = hud.conn.clone();
        let window = hud.canvas.window;
        let shape = |kind| -> XResult<_> {
            Ok(conn.shape_get_rectangles(window, kind)?.reply()?.rectangles)
        };
        let pixel = |drawable, x, y| -> XResult<u32> {
            Ok(Image::get(&*conn, drawable, x, y, 1, 1)?.0.get_pixel(0, 0))
        };
        let workspace = Rect {
            x: 20,
            y: 10,
            width: 32,
            height: 24,
        };
        let pill_bounds = Rect { x: 80, ..workspace };
        let mut canvas = Pixmap::new(32, 24).unwrap();
        let mut pill = canvas.clone();
        pill.fill(tiny_skia::Color::WHITE);
        pill.data_mut()[..4].fill(0);
        hud.draw(Some(&canvas), &pill, workspace, pill_bounds)?;
        hud.set_visible(true)?;
        hud.poll()?;
        // Equal event timestamps on opposite sides of a marker still carry
        // distinct queue order, even if other X events are interspersed.
        let press = x11rb::protocol::xproto::ButtonPressEvent {
            response_type: x11rb::protocol::xproto::BUTTON_PRESS_EVENT,
            event: hud.pill.window,
            root: hud.root,
            time: 42,
            detail: 1,
            ..Default::default()
        };
        let send = || -> XResult<()> {
            conn.send_event(false, press.event, EventMask::BUTTON_PRESS, press)?
                .check()?;
            Ok(())
        };
        send()?;
        hud.timestamp()?;
        send()?;
        let order: Vec<_> = hud
            .poll()?
            .into_iter()
            .filter_map(|input| match input {
                UiInput::RootClick { predates, time, .. } => Some((predates, time)),
                _ => None,
            })
            .collect();
        assert_eq!(order, [(true, 42), (false, 42)]);
        assert_eq!(hud.capture_strategy()?, CaptureStrategy::Hide);
        assert!(!hud.supports_transient_canvas());
        assert!(shape(SK::INPUT)?.is_empty());
        assert!(shape(SK::BOUNDING)?.is_empty());

        conn.change_property8(
            PropMode::REPLACE,
            hud.root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            b"Xft.dpi: 192\n",
        )?
        .check()?;
        assert_eq!(hud.pill_scale()?, 2.0);
        conn.set_selection_owner(window, hud.cm, x11rb::CURRENT_TIME)?
            .check()?;
        // Do not reconstruct until the registry knows the compositor started.
        assert_eq!(hud.capture_strategy()?, CaptureStrategy::Hide);
        hud.poll()?;
        assert!(hud.supports_transient_canvas());
        assert_eq!(hud.capture_strategy()?, CaptureStrategy::Reconstruct);
        assert!(shape(SK::INPUT)?.is_empty());
        assert!(!shape(SK::BOUNDING)?.is_empty());

        canvas.fill(tiny_skia::Color::from_rgba8(11, 22, 33, 255));
        hud.draw(Some(&canvas), &pill, workspace, pill_bounds)?;
        let backing = hud.canvas.backing.as_ref().unwrap().id.pixmap();
        // Paint the entire client buffer a different color to catch a full
        // upload, and put a distinct pixel on the last row to check stride.
        canvas.fill(tiny_skia::Color::WHITE);
        canvas.data_mut()[32 * 24 * 4 - 4..].copy_from_slice(&[77, 88, 99, 255]);
        pill.fill(tiny_skia::Color::BLACK);
        hud.draw_update(DrawUpdate {
            canvas: Some(&canvas),
            pill: &pill,
            workspace,
            pill_bounds,
            pill_dirty: false,
            pill_damage: None,
            damage: Some(&[
                Rect {
                    x: -2,
                    y: 0,
                    width: 4,
                    height: 2,
                },
                Rect {
                    x: 30,
                    y: 21,
                    width: 6,
                    height: 8,
                },
            ]),
        })?;
        assert_eq!(hud.canvas.backing.as_ref().unwrap().id.pixmap(), backing);
        assert_eq!(pixel(hud.pill.window, 3, 2)?, 0xffffffff);
        for drawable in [backing, window] {
            assert_eq!(pixel(drawable, 1, 1)?, 0xffffffff);
            assert_eq!(pixel(drawable, 2, 1)?, 0xff0b1621);
            assert_eq!(pixel(drawable, 29, 21)?, 0xff0b1621);
            assert_eq!(pixel(drawable, 31, 23)?, 0xff4d5863);
        }

        // The new client buffer has opaque corners. An orb-only repaint must
        // preserve both the original bounding shape and surrounding colors.
        hud.draw_update(DrawUpdate {
            canvas: None,
            damage: None,
            pill: &pill,
            workspace,
            pill_bounds,
            pill_dirty: true,
            pill_damage: Some(Rect {
                x: 3,
                y: 2,
                width: 2,
                height: 2,
            }),
        })?;
        assert_eq!(pixel(hud.pill.window, 3, 2)?, 0xff000000);
        assert_eq!(pixel(hud.pill.window, 5, 2)?, 0xffffffff);
        let corners = conn
            .shape_get_rectangles(hud.pill.window, SK::BOUNDING)?
            .reply()?;
        assert!(!corners.rectangles.iter().any(|r| (r.x, r.y) == (0, 0)));

        // Disable automatic background restoration and force a real Expose.
        // Only the event handler can put the damaged pixel back.
        hud.poll()?;
        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().background_pixel(0),
        )?
        .check()?;
        conn.clear_area(false, window, 1, 1, 1, 1)?.check()?;
        conn.clear_area(true, window, 31, 23, 1, 1)?.check()?;
        assert_eq!(pixel(window, 31, 23)?, 0);
        hud.poll()?;
        assert_eq!(pixel(window, 31, 23)?, 0xff4d5863);
        assert_eq!(pixel(window, 1, 1)?, 0);

        conn.set_selection_owner(x11rb::NONE, hud.cm, x11rb::CURRENT_TIME)?
            .check()?;
        assert_eq!(hud.capture_strategy()?, CaptureStrategy::Hide);
        hud.poll()?;
        assert!(!hud.supports_transient_canvas());
        assert!(shape(SK::BOUNDING)?.is_empty());
        let mut smaller = Pixmap::new(16, 24).unwrap();
        smaller.data_mut()[..4].copy_from_slice(&[1, 2, 3, 255]);
        hud.draw(
            Some(&smaller),
            &pill,
            Rect {
                width: 16,
                ..workspace
            },
            pill_bounds,
        )?;
        assert!(conn.get_geometry(backing)?.reply().is_err());
        assert!(shape(SK::INPUT)?.is_empty());
        let opaque = shape(SK::BOUNDING)?;
        assert_eq!(opaque.len(), 1);
        assert_eq!((opaque[0].width, opaque[0].height), (1, 1));
        Ok(())
    }
}
