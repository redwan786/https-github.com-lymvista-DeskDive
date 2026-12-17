use std::{fmt, str::FromStr};

use super::*;
use crate::ui_copy::*;

/// Backing-pixel insets along the host display edges (for example macOS menu
/// bar / camera notch at the top and Dock at any edge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SafeInsets {
    pub top: u32,
    pub left: u32,
    pub bottom: u32,
    pub right: u32,
}

// Keep AppKit's bottom-left point coordinates out of the pixel layout.
#[cfg(any(target_os = "macos", test))]
pub(super) mod appkit_geometry {
    use super::SafeInsets;

    pub fn top_inset(
        (y, height): (f64, f64),
        (visible_y, visible_height): (f64, f64),
        safe_top: f64,
        scale: f64,
    ) -> u32 {
        let menu = (y + height) - (visible_y + visible_height);
        (menu.max(safe_top).max(0.0) * scale.max(0.0)).ceil() as u32
    }

    pub fn safe_insets(
        frame: (f64, f64, f64, f64),
        visible: (f64, f64, f64, f64),
        safe: (f64, f64, f64, f64),
        scale: f64,
    ) -> SafeInsets {
        let s = scale.max(0.0);
        let px = |pts: f64| (pts.max(0.0) * s).ceil() as u32;
        SafeInsets {
            top: top_inset((frame.1, frame.3), (visible.1, visible.3), safe.0, scale),
            left: px((visible.0 - frame.0).max(safe.1)),
            bottom: px((visible.1 - frame.1).max(safe.2)),
            right: px(((frame.0 + frame.2) - (visible.0 + visible.2)).max(safe.3)),
        }
    }

    pub fn flip_y(primary_height: f64, top: f64, height: f64) -> f64 {
        primary_height - top - height
    }

    pub fn local_pixel(x: f64, y: f64, height: f64, scale: f64) -> (i32, i32) {
        (
            (x * scale).floor() as i32,
            ((height - y) * scale).floor() as i32,
        )
    }
}

impl PillState {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Ready => STATUS_READY,
            Self::Listening => STATUS_LISTENING,
            Self::Running => STATUS_RUNNING,
            Self::Paused => STATUS_PAUSED,
            Self::Editing => STATUS_EDITING,
            Self::Reviewing(_) => STATUS_REVIEWING,
            Self::Terminated => STATUS_TERMINATED,
        }
    }

    pub fn countdown(&self, now: Instant) -> Option<String> {
        self.review_timer(now, false)
    }

    pub(super) fn review_timer(&self, now: Instant, compact: bool) -> Option<String> {
        let Self::Reviewing(prompt) = self else {
            return None;
        };
        let remaining = prompt.deadline.saturating_duration_since(now);
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        Some(if compact {
            format!("{seconds}s")
        } else {
            FMT_AUTO_CANCEL.replace("{}", &seconds.to_string())
        })
    }
}

/// The surface bounds are global. Hit regions are local to the Pill, in pixels.
/// Painting and interaction use the same layout, including on narrow displays.
#[derive(Debug, Clone)]
pub struct PillLayout {
    pub bounds: Rect,
    pub scale: f32,
    pub orb: Rect,
    pub editor: Option<Rect>,
    pub stop: Option<Rect>,
    pub resume: Option<Rect>,
    pub confirm: Option<Rect>,
    pub cancel: Option<Rect>,
    pub(super) status: Rect,
    pub(super) host: Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OrbAction {
    None,
    Edit,
    Resume,
}

/// Geometry and actions that determine the meaning of a queued click.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct InteractiveLayout {
    bounds: Rect,
    editor: Option<Rect>,
    resume: Option<Rect>,
    orb: Rect,
    orb_action: OrbAction,
    pub stop: Option<(Rect, Rect)>,
    pub confirm: Option<(Rect, Rect)>,
    cancel: Option<Rect>,
    pub review_id: Option<u64>,
}

/// Default distance from the top of the workspace to the Pill, in pixels.
pub const DEFAULT_TOP_OFFSET: u32 = 18;
/// Pointer movement in logical pixels required before a press starts a drag.
pub(super) const DRAG_THRESHOLD_PX: f32 = 4.0;
/// Release distance in logical pixels within which a dragged Pill snaps to a
/// standard screen anchor.
const SNAP_RADIUS_PX: f32 = 28.0;

/// Screen edge/corner anchor for docking the HUD Pill on its host display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PillAnchor {
    TopLeft,
    #[default]
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl PillAnchor {
    const ALL: [Self; 6] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// The spelling accepted by `--hud-anchor`.
    pub fn id(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }
}

impl fmt::Display for PillAnchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for PillAnchor {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "top-left" => Ok(Self::TopLeft),
            "top-center" => Ok(Self::TopCenter),
            "top-right" => Ok(Self::TopRight),
            "bottom-left" => Ok(Self::BottomLeft),
            "bottom-center" => Ok(Self::BottomCenter),
            "bottom-right" => Ok(Self::BottomRight),
            _ => Err(
                "expected one of: top-left, top-center, top-right, bottom-left, bottom-center, bottom-right",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PillPlacement {
    Anchored(PillAnchor),
    /// Normalized position within the host display's movable bounds (`0.0..=1.0`),
    /// so state width changes keep the Pill aligned and inside safe edges.
    Custom {
        x: f32,
        y: f32,
    },
    /// Live top-left origin in global backing pixels during an active drag.
    Dragging {
        x: i32,
        y: i32,
    },
}

impl Default for PillPlacement {
    fn default() -> Self {
        Self::Anchored(PillAnchor::TopCenter)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DockFrame {
    pub host: Rect,
    pub insets: SafeInsets,
    pub size: (u32, u32),
    pub top_offset: u32,
    pub scale: f32,
}

impl DockFrame {
    fn movable_bounds(self) -> (i32, i32, i32, i32) {
        let (w, h) = self.size;
        let margin = (DEFAULT_TOP_OFFSET as f32 * self.scale).round() as u32;
        let avail_x = self.host.width.saturating_sub(w);
        let left_pad = self.insets.left.min(avail_x);
        let right_pad = self.insets.right.min(avail_x.saturating_sub(left_pad));
        let inner_x = avail_x.saturating_sub(left_pad).saturating_sub(right_pad);
        let pad_x = margin.min(inner_x / 2);
        let min_x = self
            .host
            .x
            .saturating_add_unsigned(left_pad.saturating_add(pad_x));
        let max_x = self
            .host
            .x
            .saturating_add_unsigned(avail_x.saturating_sub(right_pad).saturating_sub(pad_x));

        let avail_y = self.host.height.saturating_sub(h);
        let top_pad = self.top_offset.min(avail_y);
        let bottom_pad = self
            .insets
            .bottom
            .saturating_add(margin)
            .min(avail_y.saturating_sub(top_pad));
        let min_y = self.host.y.saturating_add_unsigned(top_pad);
        let max_y = self
            .host
            .y
            .saturating_add_unsigned(avail_y.saturating_sub(bottom_pad));
        (min_x, max_x, min_y, max_y)
    }
}

impl PillPlacement {
    fn anchor_origin(
        anchor: PillAnchor,
        min_x: i32,
        max_x: i32,
        min_y: i32,
        max_y: i32,
    ) -> (i32, i32) {
        let center_x = min_x + (max_x - min_x) / 2;
        match anchor {
            PillAnchor::TopLeft => (min_x, min_y),
            PillAnchor::TopCenter => (center_x, min_y),
            PillAnchor::TopRight => (max_x, min_y),
            PillAnchor::BottomLeft => (min_x, max_y),
            PillAnchor::BottomCenter => (center_x, max_y),
            PillAnchor::BottomRight => (max_x, max_y),
        }
    }

    pub(super) fn resolve(self, frame: DockFrame) -> (i32, i32) {
        let (min_x, max_x, min_y, max_y) = frame.movable_bounds();
        match self {
            Self::Anchored(anchor) => Self::anchor_origin(anchor, min_x, max_x, min_y, max_y),
            Self::Custom { x, y } => (
                min_x + ((max_x - min_x) as f32 * x.clamp(0.0, 1.0)).round() as i32,
                min_y + ((max_y - min_y) as f32 * y.clamp(0.0, 1.0)).round() as i32,
            ),
            Self::Dragging { x, y } => (x.clamp(min_x, max_x), y.clamp(min_y, max_y)),
        }
    }

    pub(super) fn commit(origin: (i32, i32), frame: DockFrame) -> Self {
        let (min_x, max_x, min_y, max_y) = frame.movable_bounds();
        let cx = origin.0.clamp(min_x, max_x);
        let cy = origin.1.clamp(min_y, max_y);
        let snap_radius = SNAP_RADIUS_PX * frame.scale;
        let nearest = PillAnchor::ALL
            .into_iter()
            .map(|anchor| {
                let (ax, ay) = Self::anchor_origin(anchor, min_x, max_x, min_y, max_y);
                let dist = ((cx - ax) as f32).hypot((cy - ay) as f32);
                (anchor, dist)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((anchor, dist)) = nearest
            && dist <= snap_radius
        {
            return Self::Anchored(anchor);
        }
        let rx = if max_x > min_x {
            (cx - min_x) as f32 / (max_x - min_x) as f32
        } else {
            0.5
        };
        let ry = if max_y > min_y {
            (cy - min_y) as f32 / (max_y - min_y) as f32
        } else {
            0.0
        };
        Self::Custom { x: rx, y: ry }
    }
}

impl PillLayout {
    pub fn new(scene: &Scene, workspace: Rect) -> Self {
        Self::with_top_offset(scene, workspace, DEFAULT_TOP_OFFSET)
    }

    /// Dock the Pill `top_offset` pixels below the top of its host display.
    /// `host` is the physical display hosting the Pill, not the combined
    /// virtual desktop: on asymmetric multi-monitor layouts the union has
    /// dead space where no display exists. The offset is clamped so the
    /// Pill stays fully inside `host`, which lets notched displays move it
    /// below the camera housing.
    pub fn with_top_offset(scene: &Scene, host: Rect, top_offset: u32) -> Self {
        Self::with_options(
            scene,
            host,
            HudOptions {
                top_offset,
                ..Default::default()
            },
        )
    }

    pub fn with_options(scene: &Scene, host: Rect, options: HudOptions) -> Self {
        Self::with_placement(
            scene,
            host,
            options,
            SafeInsets::default(),
            PillPlacement::Anchored(options.anchor),
        )
    }

    pub(super) fn with_placement(
        scene: &Scene,
        host: Rect,
        options: HudOptions,
        insets: SafeInsets,
        placement: PillPlacement,
    ) -> Self {
        let requested = options
            .scale
            .filter(|s| s.is_finite())
            .unwrap_or(1.)
            .clamp(0.5, 3.);
        // Preserve the two-row layout on narrow monitors. Below its minimum
        // width shrink the entire drawing, including hit regions, together.
        let scale = requested.min(host.width as f32 / 280.);
        let available = ((host.width as f32 / scale).floor() as u32).max(280);
        let paused = scene.pill == PillState::Paused;
        let review = matches!(scene.pill, PillState::Reviewing(_));
        let stopped = scene.pill == PillState::Terminated;
        let width = match &scene.pill {
            PillState::Reviewing(_) => 656,
            PillState::Paused => 672,
            PillState::Terminated => 148,
            _ => 512,
        }
        .min(available);
        // Keep the countdown and review summary on their own rows if the
        // controls would crowd them out. Paused has the longest status label.
        let stacked = !stopped && (width < 460 || ((review || paused) && width < 600));
        let height = match (review, stacked) {
            (true, true) => 120,
            (true, false) => 76,
            (false, true) => 98,
            (false, false) => 56,
        };
        let scale = scale.min(host.height as f32 / height as f32);
        let px = |v: u32| (v as f32 * scale).round() as u32;
        let w = px(width).min(host.width);
        let h = px(height).min(host.height);
        let (x, y) = placement.resolve(DockFrame {
            host,
            insets,
            size: (w, h),
            top_offset: options.top_offset,
            scale,
        });
        let bounds = Rect {
            x,
            y,
            width: w,
            height: h,
        };
        Self::logical(&scene.pill, width, height, stacked).physical(host, bounds, scale)
    }

    /// Uniformly scale the constant live frame around its anchor on the host.
    /// Stop stays on the same physical rectangle across active states at a
    /// fixed scale, while a DPI change rescales the whole frame together.
    #[cfg(test)]
    pub(super) fn live(scene: &Scene, host: Rect, options: HudOptions) -> Self {
        Self::live_with_placement(
            scene,
            host,
            options,
            SafeInsets::default(),
            PillPlacement::Anchored(options.anchor),
        )
    }

    pub(super) fn live_with_placement(
        scene: &Scene,
        host: Rect,
        options: HudOptions,
        insets: SafeInsets,
        placement: PillPlacement,
    ) -> Self {
        if scene.pill == PillState::Terminated {
            return Self::with_placement(scene, host, options, insets, placement);
        }
        let requested = options
            .scale
            .filter(|s| s.is_finite())
            .unwrap_or(1.)
            .clamp(0.5, 3.);
        let scale = requested
            .min(host.width as f32 / 280.)
            .min(host.height as f32 / 120.);
        let available = ((host.width as f32 / scale).floor() as u32).max(280);
        let width = available.min(672);
        let stacked = width < 600;
        let height = if stacked { 120 } else { 76 };
        let scale = scale.min(host.height as f32 / height as f32);
        let px = |n: u32| (n as f32 * scale).round() as u32;
        let w = px(width).min(host.width);
        let h = px(height).min(host.height);
        let (x, y) = placement.resolve(DockFrame {
            host,
            insets,
            size: (w, h),
            top_offset: options.top_offset,
            scale,
        });
        let bounds = Rect {
            x,
            y,
            width: w,
            height: h,
        };
        let mut logical = Self::logical(&scene.pill, width, height, stacked);
        // Reserve the entire Stop column, including above stacked controls.
        if stacked {
            logical.status.width = width.saturating_sub(140);
        }
        if let Some(editor) = &mut logical.editor
            && !stacked
        {
            editor.y = 20;
        }
        logical.physical(host, bounds, scale)
    }

    fn physical(self, host: Rect, bounds: Rect, scale: f32) -> Self {
        let px = |n: u32| (n as f32 * scale).round() as u32;
        // Round edges, so adjacent rectangles never overlap at fractional DPI.
        let physical = |r: Rect| {
            let x = px(r.x as u32);
            let y = px(r.y as u32);
            Rect {
                x: x as i32,
                y: y as i32,
                width: px(r.x as u32 + r.width) - x,
                height: px(r.y as u32 + r.height) - y,
            }
        };
        let regions = self;
        Self {
            bounds,
            host,
            scale,
            orb: physical(regions.orb),
            status: physical(regions.status),
            editor: regions.editor.map(physical),
            stop: regions.stop.map(physical),
            resume: regions.resume.map(physical),
            confirm: regions.confirm.map(physical),
            cancel: regions.cancel.map(physical),
        }
    }

    fn logical(state: &PillState, width: u32, height: u32, stacked: bool) -> Self {
        let paused = *state == PillState::Paused;
        let stopped = *state == PillState::Terminated;
        let review = matches!(state, PillState::Reviewing(_));
        let mut edge = width as i32 - 10;
        let mut control = |w: i32| {
            edge -= w;
            let rect = Rect {
                x: edge,
                y: if stacked {
                    height as i32 - 46
                } else {
                    (height as i32 - 36) / 2
                },
                width: w as u32,
                height: 36,
            };
            edge -= 8;
            rect
        };
        let stop = (!stopped).then(|| control(76));
        let cancel = review.then(|| control(74));
        let confirm = review.then(|| control(88));
        let resume = paused.then(|| control(84));
        let orb = Rect {
            x: 8,
            y: if stacked {
                if review { 19 } else { 8 }
            } else {
                (height as i32 - 36) / 2
            },
            width: 32,
            height: 36,
        };
        let mut status = Rect {
            x: 44,
            y: 0,
            width: if stacked {
                width.saturating_sub(54)
            } else {
                (edge - 44).max(0) as u32
            },
            height: if stacked { 52 } else { height },
        };
        let editor = if review || stopped {
            None
        } else if stacked {
            Some(Rect {
                x: 10,
                y: height as i32 - 46,
                width: (edge - 10).max(0) as u32,
                height: 36,
            })
        } else {
            let label = if paused {
                194
            } else if *state == PillState::Editing {
                148
            } else {
                92
            };
            status.width = label.min(status.width.saturating_sub(104));
            let x = status.x + status.width as i32 + 8;
            Some(Rect {
                x,
                y: 10,
                width: (edge - x).max(0) as u32,
                height: 36,
            })
        };
        Self {
            bounds: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            host: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            scale: 1.,
            orb,
            status,
            editor,
            stop,
            resume,
            confirm,
            cancel,
        }
    }

    pub(super) fn badge(&self, text: &str) -> Rect {
        let scale = self.scale;
        let gap = (10. * scale).round() as i32;
        let width = (((text.chars().count().min(32) as f32 * 10. + 28.) * scale).round() as u32)
            .min(self.host.width);
        let height = ((32. * scale).round() as u32).min(self.host.height);
        let b = self.bounds;
        let max_x = self.host.x.saturating_add_unsigned(self.host.width - width);
        let max_y = self
            .host
            .y
            .saturating_add_unsigned(self.host.height - height);
        let x =
            b.x.saturating_add((b.width as i32 - width as i32) / 2)
                .clamp(self.host.x, max_x);
        let below_edge = b.y.saturating_add_unsigned(b.height);
        let above = b.y.saturating_sub_unsigned(height).saturating_sub(gap);
        let y = if below_edge.saturating_add(gap) <= max_y {
            below_edge.saturating_add(gap)
        } else if below_edge <= max_y {
            max_y
        } else if above >= self.host.y {
            above
        } else if b.y.saturating_sub_unsigned(height) >= self.host.y {
            self.host.y
        } else {
            above.max(self.host.y)
        };
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub(super) fn interactive(&self, state: &PillState) -> InteractiveLayout {
        let local_and_screen = |r: Rect| {
            (
                r,
                Rect {
                    x: self.bounds.x.saturating_add(r.x),
                    y: self.bounds.y.saturating_add(r.y),
                    ..r
                },
            )
        };
        InteractiveLayout {
            bounds: self.bounds,
            editor: self.editor,
            resume: self.resume,
            orb: self.orb,
            orb_action: match state {
                PillState::Reviewing(_) | PillState::Terminated => OrbAction::None,
                PillState::Paused => OrbAction::Resume,
                _ => OrbAction::Edit,
            },
            stop: self.stop.map(local_and_screen),
            confirm: self.confirm.map(local_and_screen),
            cancel: self.cancel,
            review_id: match state {
                PillState::Reviewing(p) => Some(p.review_id),
                _ => None,
            },
        }
    }

    pub fn hit_test(
        &self,
        state: &PillState,
        x: i32,
        y: i32,
        now: Instant,
    ) -> Option<OverlayEvent> {
        use OverlayEvent::*;
        if x < 0 || y < 0 || x as u32 >= self.bounds.width || y as u32 >= self.bounds.height {
            return None;
        }
        let hit = |r: Option<Rect>| r.is_some_and(|rect| rect.contains(x, y));
        if hit(self.stop) {
            return Some(StopClicked);
        }
        if let PillState::Reviewing(p) = state {
            if hit(self.cancel) || (hit(self.confirm) && p.deadline <= now) {
                return Some(CancelClicked(p.review_id));
            }
            if hit(self.confirm) {
                return Some(ConfirmClicked(p.review_id));
            }
            return None;
        }
        if hit(self.resume) || (self.orb.contains(x, y) && *state == PillState::Paused) {
            return Some(ResumeClicked);
        }
        if *state != PillState::Terminated && (hit(self.editor) || self.orb.contains(x, y)) {
            return Some(BeginEdit);
        }
        None
    }

    /// True when `(x, y)` lies inside the Pill on non-interactive chrome
    /// suitable for starting a drag without conflicting with buttons, editor,
    /// or orb actions.
    pub(super) fn is_drag_region(&self, state: &PillState, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 || x as u32 >= self.bounds.width || y as u32 >= self.bounds.height {
            return false;
        }
        let hit = |r: Option<Rect>| r.is_some_and(|rect| rect.contains(x, y));
        if hit(self.stop)
            || hit(self.confirm)
            || hit(self.cancel)
            || hit(self.resume)
            || hit(self.editor)
        {
            return false;
        }
        let orb_interactive = !matches!(state, PillState::Reviewing(_) | PillState::Terminated);
        !(orb_interactive && self.orb.contains(x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        Scene {
            revision: 0,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1512,
                height: 982,
            },
            shapes: vec![],
            pill: PillState::Ready,
        }
    }

    #[test]
    fn top_offset_moves_the_pill_below_a_notch() {
        let workspace = Rect {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        assert_eq!(PillLayout::new(&scene(), workspace).bounds.y, 18);
        // ~32pt notch at 2x plus a small gap.
        assert_eq!(
            PillLayout::with_top_offset(&scene(), workspace, 72)
                .bounds
                .y,
            72
        );
    }

    #[test]
    fn pill_docks_on_the_host_display_not_the_virtual_desktop() {
        // A 1920x1080 primary beside a taller portrait display: the union
        // is 3000x1920, but the Pill must stay on the primary even with a
        // large offset, never in the dead space below it.
        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let layout = PillLayout::with_top_offset(&scene(), host, 10_000);
        assert_eq!(layout.bounds.y + layout.bounds.height as i32, 1080);
        assert!(layout.bounds.x >= host.x);
        assert!(layout.bounds.x + layout.bounds.width as i32 <= host.x + host.width as i32);
    }

    #[test]
    fn top_offset_is_clamped_inside_the_workspace() {
        let workspace = Rect {
            x: 10,
            y: 20,
            width: 800,
            height: 100,
        };
        let layout = PillLayout::with_top_offset(&scene(), workspace, 10_000);
        assert_eq!(layout.bounds.y + layout.bounds.height as i32, 120);
    }

    #[test]
    fn fractional_edges_and_safe_area_stay_in_backing_pixels() {
        let now = Instant::now();
        for scale in [0.5, 0.75, 1., 1.25, 1.5, 2., 2.5, 3.] {
            for width in [160, 280, 320, 511, 2560] {
                let host = Rect {
                    x: -2800,
                    y: 430,
                    width,
                    height: 1440,
                };
                let options = HudOptions {
                    top_offset: 76 + 18,
                    scale: Some(scale),
                    ..Default::default()
                };
                for pill in [
                    PillState::Running,
                    PillState::Editing,
                    PillState::Paused,
                    PillState::Reviewing(ReviewPrompt {
                        review_id: 1,
                        summary: String::new(),
                        deadline: now,
                    }),
                ] {
                    let s = Scene { pill, ..scene() };
                    let l = PillLayout::with_options(&s, host, options);
                    assert_eq!(l.bounds.y, 524);
                    assert!(
                        l.bounds.x >= host.x
                            && l.bounds.x + l.bounds.width as i32 <= host.x + width as i32
                    );
                    let mut edge = 0;
                    for r in [l.editor, l.resume, l.confirm, l.cancel, l.stop]
                        .into_iter()
                        .flatten()
                    {
                        assert!(r.x >= edge && r.width > 0);
                        edge = r.x + r.width as i32;
                        assert!(edge <= l.bounds.width as i32);
                    }
                    let r = l.stop.unwrap();
                    assert_eq!(
                        l.hit_test(&s.pill, edge - 1, r.y, now),
                        Some(OverlayEvent::StopClicked)
                    );
                    assert_eq!(l.hit_test(&s.pill, edge, r.y, now), None);
                }
            }
        }
    }

    #[test]
    fn unit_scale_keeps_original_modes_and_browser_click() {
        for (pill, w, h) in [
            (PillState::Ready, 512, 56),
            (PillState::Editing, 512, 56),
            (PillState::Paused, 672, 56),
            (PillState::Terminated, 148, 56),
            (
                PillState::Reviewing(ReviewPrompt {
                    review_id: 1,
                    summary: String::new(),
                    deadline: Instant::now(),
                }),
                656,
                76,
            ),
        ] {
            let s = Scene { pill, ..scene() };
            let l = PillLayout::new(&s, s.bounds);
            let unit = PillLayout::with_options(
                &s,
                s.bounds,
                HudOptions {
                    scale: Some(1.),
                    ..Default::default()
                },
            );
            assert_eq!((l.bounds.width, l.bounds.height), (w, h));
            assert_eq!(
                (l.bounds, l.stop, l.editor),
                (unit.bounds, unit.stop, unit.editor)
            );
            if w == 512 {
                assert!(l.editor.unwrap().contains(240, 28));
            }
        }
    }

    #[test]
    fn narrow_review_uses_seconds_and_badge_moves_above_bottom_dock() {
        let now = Instant::now();
        let pill = PillState::Reviewing(ReviewPrompt {
            review_id: 1,
            summary: String::new(),
            deadline: now + std::time::Duration::from_millis(4200),
        });
        let host = Rect {
            x: -470,
            y: 200,
            width: 280,
            height: 460,
        };
        let s = Scene { pill, ..scene() };
        let layout = PillLayout::live(
            &s,
            host,
            HudOptions {
                top_offset: u32::MAX,
                scale: Some(1.),
                ..Default::default()
            },
        );
        assert_eq!(layout.bounds.width, 280);
        assert_eq!(s.pill.review_timer(now, true).as_deref(), Some("5s"));
        let b = layout.badge("Ctrl+Alt+Shift+VeryLongShortcut");
        assert!(b.x >= host.x && b.x + b.width as i32 <= host.x + host.width as i32);
        assert!(b.y >= host.y && b.y + (b.height as i32) < layout.bounds.y);
    }

    #[test]
    fn high_scale_badge_shrinks_gap_instead_of_overlapping_pill_when_space_remains_below() {
        let host = Rect {
            x: 0,
            y: 0,
            width: 840,
            height: 480,
        };
        let s = Scene {
            pill: PillState::Running,
            bounds: host,
            ..scene()
        };
        let layout = PillLayout::live(
            &s,
            host,
            HudOptions {
                top_offset: 0,
                scale: Some(3.),
                ..Default::default()
            },
        );
        let b = layout.badge("Ctrl+A");
        assert!(b.x >= host.x && b.x + b.width as i32 <= host.x + host.width as i32);
        assert!(b.y >= layout.bounds.y + layout.bounds.height as i32);
        assert!(b.y + b.height as i32 <= host.y + host.height as i32);
    }

    #[test]
    fn pill_anchor_parsing_and_all_six_positions_respect_safe_insets() {
        for anchor in PillAnchor::ALL {
            assert_eq!(anchor.id().parse::<PillAnchor>(), Ok(anchor));
            assert_eq!(anchor.to_string(), anchor.id());
        }
        assert!("center".parse::<PillAnchor>().is_err());

        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let insets = SafeInsets {
            top: 64,
            left: 80,
            bottom: 70,
            right: 20,
        };
        let opts = HudOptions {
            top_offset: insets.top + DEFAULT_TOP_OFFSET,
            scale: Some(1.0),
            ..Default::default()
        };
        let s = scene();
        let tl = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::TopLeft),
        );
        let tc = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::TopCenter),
        );
        let tr = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::TopRight),
        );
        let bl = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::BottomLeft),
        );
        let bc = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::BottomCenter),
        );
        let br = PillLayout::with_placement(
            &s,
            host,
            opts,
            insets,
            PillPlacement::Anchored(PillAnchor::BottomRight),
        );

        assert_eq!((tl.bounds.x, tl.bounds.y), (98, 82));
        assert_eq!(tr.bounds.x + tr.bounds.width as i32, 1920 - 38);
        assert_eq!(tr.bounds.y, 82);
        assert!(tc.bounds.x > tl.bounds.x && tc.bounds.x < tr.bounds.x);
        assert_eq!(bl.bounds.x, tl.bounds.x);
        assert_eq!(bl.bounds.y + bl.bounds.height as i32, 1080 - 88);
        assert_eq!(bc.bounds.x, tc.bounds.x);
        assert_eq!(br.bounds.x, tr.bounds.x);
        assert_eq!(br.bounds.y, bl.bounds.y);
    }

    #[test]
    fn appkit_safe_insets_cover_all_four_edges() {
        let insets = appkit_geometry::safe_insets(
            (0.0, 0.0, 1512.0, 982.0),
            (48.0, 70.0, 1450.0, 874.0),
            (32.0, 0.0, 0.0, 0.0),
            2.0,
        );
        assert_eq!(
            insets,
            SafeInsets {
                top: 76,
                left: 96,
                bottom: 140,
                right: 28,
            }
        );
    }

    #[test]
    fn drag_commit_snaps_near_anchors_and_preserves_custom_placement_across_resizes() {
        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let frame = DockFrame {
            host,
            insets: SafeInsets::default(),
            size: (512, 56),
            top_offset: DEFAULT_TOP_OFFSET,
            scale: 1.0,
        };
        // Near top-right snaps cleanly to TopRight.
        assert_eq!(
            PillPlacement::commit((1380, 24), frame),
            PillPlacement::Anchored(PillAnchor::TopRight)
        );
        // Far past bottom-left clamps and snaps to BottomLeft.
        assert_eq!(
            PillPlacement::commit((-500, 9999), frame),
            PillPlacement::Anchored(PillAnchor::BottomLeft)
        );
        // Middle-right outside snap radius persists as custom normalized placement.
        let custom = PillPlacement::commit((900, 500), frame);
        assert!(matches!(custom, PillPlacement::Custom { .. }));
        // State width changes stay inside host safe bounds.
        for pill in [
            PillState::Terminated,
            PillState::Ready,
            PillState::Paused,
            PillState::Reviewing(ReviewPrompt {
                review_id: 1,
                summary: String::new(),
                deadline: Instant::now(),
            }),
        ] {
            let l = PillLayout::with_placement(
                &Scene { pill, ..scene() },
                host,
                HudOptions::default(),
                SafeInsets::default(),
                custom,
            );
            assert!(l.bounds.x >= host.x);
            assert!(l.bounds.x + l.bounds.width as i32 <= host.x + host.width as i32);
            assert!(l.bounds.y >= host.y + DEFAULT_TOP_OFFSET as i32);
            assert!(l.bounds.y + l.bounds.height as i32 <= host.y + host.height as i32);
        }
    }

    #[test]
    fn drag_region_excludes_all_interactive_controls() {
        let now = Instant::now();
        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        for pill in [
            PillState::Ready,
            PillState::Paused,
            PillState::Editing,
            PillState::Reviewing(ReviewPrompt {
                review_id: 1,
                summary: String::new(),
                deadline: now,
            }),
            PillState::Terminated,
        ] {
            let s = Scene {
                pill: pill.clone(),
                ..scene()
            };
            let l = PillLayout::new(&s, host);
            assert!(!l.is_drag_region(&pill, -1, 10));
            assert!(!l.is_drag_region(&pill, l.bounds.width as i32, 10));
            for control in [l.stop, l.confirm, l.cancel, l.resume, l.editor]
                .into_iter()
                .flatten()
            {
                assert!(!l.is_drag_region(
                    &pill,
                    control.x + control.width as i32 / 2,
                    control.y + control.height as i32 / 2,
                ));
            }
            let orb_draggable = matches!(pill, PillState::Reviewing(_) | PillState::Terminated);
            assert_eq!(
                l.is_drag_region(
                    &pill,
                    l.orb.x + l.orb.width as i32 / 2,
                    l.orb.y + l.orb.height as i32 / 2,
                ),
                orb_draggable
            );
            assert!(l.is_drag_region(
                &pill,
                l.status.x + l.status.width as i32 / 2,
                l.status.y + l.status.height as i32 / 2,
            ));
        }
    }
}
