use super::*;
use crate::overlay::layout::appkit_geometry;
use crate::ui_copy::*;
use futures::{FutureExt, StreamExt};

const SCREEN: Rect = Rect {
    x: -320,
    y: 0,
    width: 320,
    height: 480,
};

fn scene(pill: PillState) -> Scene {
    Scene {
        revision: 1,
        bounds: SCREEN,
        shapes: Vec::new(),
        pill,
    }
}

#[derive(Default)]
struct TestSurfaces {
    excluded: bool,
    visible: bool,
    editing: bool,
    lost_target: bool,
    inputs: Vec<UiInput>,
    canvas_updates: usize,
    uploads: usize,
    transient: bool,
    dpi: Option<u32>,
    server_time: Option<u32>,
    fail_draw: bool,
    fail_focus: bool,
    focus_calls: usize,
    stale_on_map: bool,
    fail_remap: bool,
    full_frames_only: bool,
    pointer: Option<(i32, i32)>,
    damage: Vec<Rect>,
    dock: Option<Rect>,
    pill_top_inset: u32,
    safe_insets: Option<SafeInsets>,
    move_fast: bool,
    move_calls: usize,
    canvas: Option<Pixmap>,
    pill_bounds: Option<Rect>,
}

impl Surfaces for TestSurfaces {
    fn presentation_time(&mut self) -> ResultOf<Option<u32>> {
        Ok(self.server_time)
    }
    fn pill_scale(&self) -> ResultOf<f32> {
        Ok(self.dpi.unwrap_or(96) as f32 / 96.)
    }
    fn supports_partial_canvas_updates(&self) -> bool {
        !self.full_frames_only
    }
    fn supports_transient_canvas(&self) -> bool {
        self.transient
    }
    fn pointer_position(&self) -> ResultOf<Option<(i32, i32)>> {
        Ok(self.pointer)
    }
    fn draw_update(&mut self, update: DrawUpdate<'_>) -> ResultOf<()> {
        if std::mem::take(&mut self.fail_draw) {
            return Err(OverlayError::Backend("one-shot draw error".into()));
        }
        self.uploads += 1;
        self.damage = update.damage.unwrap_or_default().to_vec();
        self.draw(
            update.canvas,
            update.pill,
            update.workspace,
            update.pill_bounds,
        )
    }
    fn capture_excluded(&self) -> ResultOf<bool> {
        Ok(self.excluded)
    }
    fn workspace(&self) -> ResultOf<Rect> {
        Ok(SCREEN)
    }
    fn pill_dock(&self) -> ResultOf<Rect> {
        Ok(self.dock.unwrap_or(SCREEN))
    }
    fn pill_top_inset(&self) -> ResultOf<u32> {
        Ok(self.pill_top_inset)
    }
    fn pill_safe_insets(&self) -> ResultOf<SafeInsets> {
        Ok(self.safe_insets.unwrap_or(SafeInsets {
            top: self.pill_top_inset,
            ..Default::default()
        }))
    }
    fn move_pill(&mut self, pill_bounds: Rect) -> ResultOf<bool> {
        if !self.move_fast {
            return Ok(false);
        }
        self.move_calls += 1;
        self.pill_bounds = Some(pill_bounds);
        Ok(true)
    }
    fn draw(&mut self, canvas: Option<&Pixmap>, pill: &Pixmap, _: Rect, b: Rect) -> ResultOf<()> {
        assert_eq!((pill.width(), pill.height()), (b.width, b.height));
        self.pill_bounds = Some(b);
        if let Some(canvas) = canvas {
            self.canvas_updates += 1;
            self.canvas = Some(canvas.clone());
        }
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> ResultOf<()> {
        if visible && std::mem::take(&mut self.fail_remap) {
            return Err(OverlayError::Backend("one-shot remap error".into()));
        }
        if visible {
            self.stale_on_map = self
                .canvas
                .as_ref()
                .is_some_and(|c| c.data().iter().any(|p| *p != 0));
        }
        self.visible = visible;
        Ok(())
    }
    fn set_editing(&mut self, editing: bool) -> ResultOf<()> {
        assert!(!editing || self.visible);
        if editing {
            self.focus_calls += 1;
            if std::mem::take(&mut self.fail_focus) {
                return Err(OverlayError::Backend("focus".into()));
            }
        }
        if !editing && self.lost_target {
            return Err(OverlayError::Backend("BadWindow".into()));
        }
        self.editing = editing;
        Ok(())
    }
    fn poll(&mut self) -> ResultOf<Vec<UiInput>> {
        Ok(std::mem::take(&mut self.inputs))
    }
}

fn click(region: Option<Rect>) -> UiInput {
    let b = region.unwrap();
    UiInput::Click(b.x + b.width as i32 / 2, b.y + b.height as i32 / 2)
}

#[test]
fn narrow_pill_preserves_status_and_review_controls() {
    for (state, status) in [
        (PillState::Ready, STATUS_READY),
        (PillState::Listening, STATUS_LISTENING),
        (PillState::Running, STATUS_RUNNING),
        (PillState::Editing, STATUS_EDITING),
        (PillState::Paused, STATUS_PAUSED),
        (
            PillState::Reviewing(ReviewPrompt {
                review_id: 1,
                summary: String::new(),
                deadline: Instant::now(),
            }),
            STATUS_REVIEWING,
        ),
        (PillState::Terminated, STATUS_TERMINATED),
    ] {
        assert_eq!(state.status(), status);
        let s = scene(state);
        let layout = PillLayout::new(&s, SCREEN);
        assert!(layout.bounds.x >= SCREEN.x && layout.bounds.x + layout.bounds.width as i32 <= 0);
        for item in [
            layout.stop,
            layout.confirm,
            layout.cancel,
            layout.resume,
            layout.editor,
        ]
        .into_iter()
        .flatten()
        {
            assert!(item.x >= 0 && item.x + item.width as i32 <= layout.bounds.width as i32);
            assert!(item.y >= layout.status.height as i32);
        }
    }
}

#[test]
fn focus_requires_ack_and_unfocused_keystrokes_are_ignored() {
    let mut hud = Hud::new(TestSurfaces::default(), Events::default());
    let mut events = hud.events.stream();
    hud.present(scene(PillState::Running), true).unwrap();
    let edit = click(hud.layout.as_ref().unwrap().editor);
    hud.windows.inputs = vec![edit, UiInput::Text("x".into())];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::BeginEdit
    );
    assert!(!hud.windows.editing && hud.command.is_empty());
    hud.present(scene(PillState::Editing), true).unwrap();
    assert!(hud.windows.editing);
    hud.windows.inputs = vec![
        UiInput::Text("界a".into()),
        UiInput::Backspace,
        UiInput::Enter,
    ];
    hud.poll().unwrap();
    assert!(!hud.windows.editing);
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::SubmitCommand("界".into())
    );
    assert_eq!(hud.windows.canvas_updates, 1);
}

#[test]
fn leaving_the_editor_notifies_control_without_submitting_a_draft() {
    for exit in [UiInput::FocusLost, UiInput::Escape] {
        let mut hud = Hud::new(TestSurfaces::default(), Events::default());
        let mut events = hud.events.stream();
        hud.present(scene(PillState::Editing), true).unwrap();
        hud.windows.inputs = vec![UiInput::Text("draft".into()), exit, UiInput::Enter];
        hud.poll().unwrap();
        assert!(!hud.windows.editing);
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::CancelEdit
        );
        assert!(events.next().now_or_never().is_none());
    }
}

#[test]
fn capture_barrier_defers_mapping_until_the_outermost_restore() {
    let mut hud = Hud::new(TestSurfaces::default(), Events::default());
    hud.request(Command::Hide).unwrap();
    hud.request(Command::Hide).unwrap();
    hud.present(scene(PillState::Editing), true).unwrap();
    hud.request(Command::Restore).unwrap();
    assert!(!hud.windows.visible && !hud.windows.editing);
    hud.request(Command::Restore).unwrap();
    assert!(hud.windows.visible && hud.windows.editing);
    hud.request(Command::Hide).unwrap();
    assert!(!hud.windows.visible && !hud.windows.editing);
    hud.present(scene(PillState::Running), true).unwrap();
    hud.request(Command::Restore).unwrap();
    assert!(hud.windows.visible && !hud.windows.editing);
}

#[test]
fn native_capture_exclusion_keeps_stop_live() {
    let mut hud = Hud::new(
        TestSurfaces {
            excluded: true,
            ..Default::default()
        },
        Events::default(),
    );
    let mut events = hud.events.stream();
    hud.present(scene(PillState::Running), true).unwrap();
    hud.request(Command::Hide).unwrap();
    assert!(hud.windows.visible);
    hud.windows
        .inputs
        .push(click(hud.layout.as_ref().unwrap().stop));
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    hud.request(Command::Restore).unwrap();
    assert!(hud.windows.visible);
}

#[test]
fn stop_survives_a_capture_race_or_a_destroyed_focus_target() {
    for lost_target in [true, false] {
        let mut hud = Hud::new(
            TestSurfaces {
                lost_target,
                ..Default::default()
            },
            Events::default(),
        );
        let mut events = hud.events.stream();
        hud.present(scene(PillState::Editing), true).unwrap();
        hud.windows
            .inputs
            .push(click(hud.layout.as_ref().unwrap().stop));
        if !lost_target {
            hud.request(Command::Hide).unwrap();
        }
        assert_eq!(hud.poll().is_err(), lost_target);
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::StopClicked
        );
    }
}

#[test]
fn scene_origin_is_independent_of_workspace_origin() {
    let mut s = scene(PillState::Ready);
    s.bounds = Rect {
        x: -200,
        y: 100,
        width: 100,
        height: 50,
    };
    s.shapes = vec![OverlayShape::Circle {
        center: NormPoint { x: 0.0, y: 0.0 },
        radius_px: 15.0,
    }];
    let mut renderer = Renderer::new();
    let image = renderer
        .render(&s, SCREEN, SCREEN, "", DEFAULT_TOP_OFFSET)
        .unwrap();
    assert!(image.canvas.pixel(135, 100).unwrap().alpha() > 0);
    assert_eq!(image.canvas.pixel(15, 0).unwrap().alpha(), 0);
    s.shapes.push(OverlayShape::Arrow {
        from: NormPoint { x: -1.0, y: 0.0 },
        to: NormPoint { x: 0.0, y: 0.0 },
    });
    assert!(
        renderer
            .render(&s, SCREEN, SCREEN, "", DEFAULT_TOP_OFFSET)
            .is_err()
    );
}

#[test]
fn safe_area_inset_shifts_only_the_pill_while_preserving_top_offset_and_canvas() {
    let mut s = scene(PillState::Running);
    let start = NormPoint { x: 0., y: 0. };
    let end = NormPoint { x: 1., y: 1. };
    s.shapes = vec![
        OverlayShape::Circle {
            center: start,
            radius_px: 15.,
        },
        OverlayShape::Box {
            bounds: Rect {
                x: -260,
                y: 22,
                width: 80,
                height: 30,
            },
        },
        OverlayShape::Arrow {
            from: start,
            to: end,
        },
        OverlayShape::Label {
            at: end,
            text: "Corner".into(),
        },
    ];
    let dock = Rect {
        x: -280,
        width: 280,
        height: 360,
        ..SCREEN
    };
    let reference = Renderer::new()
        .render(&s, SCREEN, dock, "", DEFAULT_TOP_OFFSET)
        .unwrap();

    let mut default_hud = Hud::new(
        TestSurfaces {
            dock: Some(dock),
            pill_top_inset: 76,
            ..Default::default()
        },
        Events::default(),
    );
    default_hud.present(s.clone(), true).unwrap();
    let shifted = default_hud.windows.pill_bounds.unwrap();
    assert_eq!((shifted.x, shifted.width), (dock.x, dock.width));
    assert_eq!(shifted.y, dock.y + DEFAULT_TOP_OFFSET as i32 + 76);

    let mut zero_gap_hud = Hud::with_top_offset(
        TestSurfaces {
            dock: Some(dock),
            pill_top_inset: 76,
            ..Default::default()
        },
        Events::default(),
        0,
    );
    zero_gap_hud.present(s.clone(), true).unwrap();
    let pill = zero_gap_hud.windows.pill_bounds.unwrap();
    assert_eq!((pill.x, pill.width), (dock.x, dock.width));
    assert_eq!(pill.y, dock.y + 76);
    assert!(pill.y + pill.height as i32 <= dock.y + dock.height as i32);
    assert_eq!(zero_gap_hud.workspace, SCREEN);
    let canvas = zero_gap_hud.windows.canvas.as_ref().unwrap();
    assert_eq!(
        (canvas.width(), canvas.height()),
        (SCREEN.width, SCREEN.height)
    );
    assert!(canvas.pixel(15, 0).unwrap().alpha() > 0);
    assert!(canvas.data() == reference.canvas.data());

    s.pill = PillState::Editing;
    zero_gap_hud.present(s, true).unwrap();
    assert_eq!(zero_gap_hud.windows.pill_bounds, Some(pill));
    zero_gap_hud.windows.pill_top_inset = u32::MAX;
    zero_gap_hud.windows.inputs.push(UiInput::Redraw);
    zero_gap_hud.poll().unwrap();
    let clamped = zero_gap_hud.windows.pill_bounds.unwrap();
    assert_eq!(
        clamped.y + clamped.height as i32,
        dock.y + dock.height as i32
    );
    assert_eq!(zero_gap_hud.windows.canvas_updates, 1);
}

#[test]
fn appkit_top_inset_handles_retina_notch_and_non_notched_displays() {
    use appkit_geometry::top_inset;
    // AppKit measures upward. A Dock at the bottom must not count toward the top.
    assert_eq!(top_inset((480., 400.), (530., 312.), 32., 2.), 76);
    assert_eq!(top_inset((-400., 400.), (-400., 400.), 38., 2.), 76);
    assert_eq!(top_inset((0., 900.), (40., 836.), 0., 1.), 24);
    assert_eq!(top_inset((0., 900.), (0., 910.), -4., 2.), 0);
}

#[test]
fn appkit_clicks_stay_local_to_the_shifted_pill() {
    use appkit_geometry::{flip_y, local_pixel};
    let now = Instant::now();
    let review = PillState::Reviewing(ReviewPrompt {
        review_id: 7,
        summary: String::new(),
        deadline: now + Duration::from_secs(5),
    });
    for state in [PillState::Running, review] {
        let s = scene(state);
        let layout = PillLayout::with_top_offset(&s, SCREEN, 94);
        for scale in [1., 2.] {
            let height = f64::from(layout.bounds.height) / scale;
            let top = f64::from(layout.bounds.y) / scale - 400.;
            let bottom = flip_y(900., top, height);
            assert_eq!(bottom + height, 900. - top);
            for (region, expected) in [
                (layout.stop, OverlayEvent::StopClicked),
                (layout.editor, OverlayEvent::BeginEdit),
                (layout.confirm, OverlayEvent::ConfirmClicked(7)),
                (layout.cancel, OverlayEvent::CancelClicked(7)),
            ] {
                let Some(r) = region else { continue };
                let x = (f64::from(r.x) + 0.5) / scale;
                let y = (f64::from(r.y) + 0.5) / scale;
                let (px, py) = local_pixel(x, 900. - top - y - bottom, height, scale);
                assert_eq!((px, py), (r.x, r.y));
                assert_eq!(layout.hit_test(&s.pill, px, py, now), Some(expected));
            }
        }
    }
}

fn live_hud() -> Hud<TestSurfaces> {
    Hud::new(
        TestSurfaces {
            transient: true,
            ..Default::default()
        },
        Events::default(),
    )
}

fn show(hud: &mut Hud<TestSurfaces>, state: PillState) {
    hud.request(Command::Present(
        scene(state),
        Some(HudContext {
            generation_id: 7,
            command: Some("open calendar".into()),
            review_target: None,
        }),
    ))
    .unwrap();
}

fn feedback(hud: &Hud<TestSurfaces>, generation_id: u64, seq: u64, kind: HudCueKind) {
    hud.shared.feedback.lock().unwrap().push(HudCue {
        generation_id,
        seq,
        at: Instant::now(),
        kind,
    });
}

#[tokio::test(start_paused = true)]
async fn breathing_has_bounded_cadence_and_hidden_or_idle_never_upload() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Ready);
    tokio::time::advance(Duration::from_secs(1)).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.uploads, 1);
    for state in [PillState::Running, PillState::Listening] {
        show(&mut hud, state);
        let start = hud.windows.uploads;
        for _ in 0..125 {
            tokio::time::advance(Duration::from_millis(8)).await;
            hud.poll().unwrap();
        }
        assert_eq!(hud.windows.uploads - start, 25);
        hud.request(Command::Hide).unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        hud.poll().unwrap();
        assert_eq!(hud.windows.uploads - start, 25);
        hud.request(Command::Restore).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn stationary_pointer_is_free_and_motion_repairs_only_old_and_new_marks() {
    let mut hud = live_hud();
    let mut s = scene(PillState::Running);
    s.shapes.push(OverlayShape::Box {
        bounds: Rect {
            x: -251,
            y: 150,
            width: 70,
            height: 100,
        },
    });
    hud.request(Command::Present(s, Some(HudContext::default())))
        .unwrap();
    let base = hud.windows.canvas.clone().unwrap();
    hud.windows.pointer = Some((-265, 200));
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_ne!(hud.windows.canvas.as_ref().unwrap().data(), base.data());
    let count = hud.windows.canvas_updates;
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.canvas_updates, count);
    hud.windows.pointer = Some((-40, 350));
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.damage.len(), 2);
    assert!(
        hud.windows
            .damage
            .iter()
            .all(|r| r.width <= 42 && r.height <= 42)
    );
    hud.windows.pointer = None;
    feedback(&hud, 0, 1, HudCueKind::Click { at: (-265, 200) });
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    tokio::time::advance(Duration::from_millis(320)).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.canvas.as_ref().unwrap().data(), base.data());
}

#[tokio::test(start_paused = true)]
async fn feedback_rejects_old_generations_and_sequences_and_cannot_edit_a_draft() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Listening);
    for (generation, seq, text) in [
        (7, 2, "valid"),
        (7, 1, "old"),
        (7, 2, "duplicate"),
        (6, 99, "stale"),
    ] {
        feedback(&hud, generation, seq, HudCueKind::Partial(text.into()));
    }
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_eq!(hud.animation.partial, "valid");
    show(&mut hud, PillState::Editing);
    hud.windows.inputs.push(UiInput::Text("draft".into()));
    feedback(&hud, 7, 3, HudCueKind::Partial("ignored".into()));
    hud.poll().unwrap();
    assert_eq!(hud.command, "draft");
    show(&mut hud, PillState::Running);
    assert!(hud.command.is_empty() && hud.animation.partial.is_empty());
    let expected = hud
        .renderer
        .pill(
            &PillState::Running,
            hud.layout.as_ref().unwrap(),
            "open calendar",
            None,
        )
        .unwrap();
    assert_eq!(hud.pill.as_ref().unwrap().data(), expected.data());
    assert_eq!(hud.scene.as_ref().unwrap().revision, 1);
}

#[tokio::test(start_paused = true)]
async fn paused_and_terminated_clear_all_action_marks() {
    let mut hud = live_hud();
    for (n, state) in [PillState::Paused, PillState::Terminated]
        .into_iter()
        .enumerate()
    {
        show(&mut hud, PillState::Running);
        feedback(&hud, 7, n as u64, HudCueKind::Shortcut("Ctrl+A".into()));
        tokio::time::advance(FRAME).await;
        hud.poll().unwrap();
        assert!(
            hud.windows
                .canvas
                .as_ref()
                .unwrap()
                .data()
                .iter()
                .any(|c| *c != 0)
        );
        show(&mut hud, state);
        assert!(
            hud.windows
                .canvas
                .as_ref()
                .unwrap()
                .data()
                .iter()
                .all(|c| *c == 0)
        );
        assert!(!hud.animation.active());
    }
}

#[tokio::test(start_paused = true)]
async fn cursor_does_not_reupload_a_stationary_target_and_completed_marks_expire() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    let target = HudTarget {
        point: (-140, 220),
        bounds: Some(Rect {
            x: -300,
            y: 150,
            width: 260,
            height: 230,
        }),
    };
    feedback(&hud, 7, 1, HudCueKind::Target(target));
    feedback(&hud, 7, 2, HudCueKind::Shortcut("F5".into()));
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    let locked = hud.windows.canvas.clone().unwrap();
    for pointer in [Some(target.point), Some((-1, 0)), None] {
        hud.windows.pointer = pointer;
        tokio::time::advance(FRAME).await;
        hud.poll().unwrap();
        assert!(
            hud.windows
                .damage
                .iter()
                .all(|r| r.width <= 42 && r.height <= 42)
        );
    }
    assert_eq!(hud.windows.canvas.as_ref().unwrap().data(), locked.data());
    feedback(&hud, 7, 3, HudCueKind::ActionFinished);
    tokio::time::advance(Duration::from_millis(220)).await;
    hud.poll().unwrap();
    let faded = hud.windows.canvas.as_ref().unwrap();
    assert_eq!(faded.pixel(180, 220).unwrap().alpha(), 0);
    assert!(faded.data().iter().any(|v| *v != 0));
    tokio::time::advance(Duration::from_millis(880)).await;
    hud.poll().unwrap();
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|v| *v == 0)
    );
}

#[test]
fn explicit_review_reticle_is_static_even_without_compositing() {
    let mut hud = Hud::new(TestSurfaces::default(), Events::default());
    let review = scene(PillState::Reviewing(ReviewPrompt {
        review_id: 3,
        summary: "Confirm".into(),
        deadline: Instant::now() + Duration::from_secs(10),
    }));
    let context = HudContext {
        review_target: Some(HudTarget {
            point: (-130, 231),
            bounds: None,
        }),
        ..Default::default()
    };
    hud.request(Command::Present(review, Some(context)))
        .unwrap();
    let canvas = hud.windows.canvas.as_ref().unwrap();
    assert_eq!(canvas.pixel(190, 231).unwrap().alpha(), 0);
    assert!(canvas.pixel(207, 244).unwrap().alpha() > 0);
    hud.poll().unwrap();
    assert_eq!(hud.windows.canvas_updates, 1);
    show(&mut hud, PillState::Paused);
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|v| *v == 0)
    );
}

fn review_state() -> PillState {
    PillState::Reviewing(ReviewPrompt {
        review_id: 32,
        summary: "Send".into(),
        deadline: Instant::now() + Duration::from_secs(30),
    })
}

#[test]
fn audit_queued_stop_precedes_dpi_redraw() {
    let mut hud = live_hud();
    let mut events = hud.events.stream();
    hud.windows.dock = Some(Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    });
    hud.windows.dpi = Some(96);
    show(&mut hud, review_state());
    let stop = click(hud.layout.as_ref().unwrap().stop);
    hud.windows.dpi = Some(144);
    // At 144 DPI this old local coordinate would authorize the review.
    let UiInput::Click(x, y) = stop else {
        unreachable!()
    };
    let next = hud.layout(&scene(review_state())).unwrap();
    assert_eq!(
        next.hit_test(&review_state(), x, y, Instant::now()),
        Some(OverlayEvent::ConfirmClicked(32))
    );
    hud.windows.inputs = vec![UiInput::Redraw, stop];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
    assert_eq!(hud.layout.as_ref().unwrap().scale, 1.5);
}

#[test]
fn audit_live_stop_is_fixed_in_display_pixels() {
    let mut hud = live_hud();
    for width in [1920, 320] {
        hud.windows.dock = Some(Rect {
            x: -2048,
            y: 117,
            width,
            height: 1080,
        });
        for scale in [1., 1.5, 2., 0.5, 3.] {
            hud.options.scale = Some(scale);
            let mut reference = None;
            for state in [
                PillState::Ready,
                PillState::Listening,
                PillState::Running,
                PillState::Editing,
                PillState::Paused,
                review_state(),
            ] {
                show(&mut hud, state);
                let l = hud.layout.as_ref().unwrap();
                let host = hud.windows.dock.unwrap();
                let left = l.bounds.x - host.x;
                let right = (host.x + host.width as i32) - (l.bounds.x + l.bounds.width as i32);
                assert!((left - right).abs() <= 1);
                let mut stop = l.stop.unwrap();
                assert_eq!(stop.width, (76. * l.scale).round() as u32);
                assert_eq!(stop.height, (36. * l.scale).round() as u32);
                stop.x += l.bounds.x;
                stop.y += l.bounds.y;
                assert_eq!(*reference.get_or_insert(stop), stop);
            }
        }
    }
}

#[test]
fn audit_restore_retries_a_deferred_draw_failure() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    hud.request(Command::Hide).unwrap();
    show(&mut hud, PillState::Editing);
    hud.windows.fail_draw = true;
    assert!(hud.request(Command::Restore).is_err());
    assert!(!hud.windows.visible && hud.pending_remap && hud.deferred);
    let uploads = hud.windows.uploads;
    hud.request(Command::Restore).unwrap();
    assert!(hud.windows.visible && hud.windows.editing && !hud.deferred);
    assert_eq!(hud.hidden, 0);
    assert_eq!(hud.windows.uploads, uploads + 1);
}

#[tokio::test(start_paused = true)]
async fn audit_plain_present_is_static_and_discards_live_impacts() {
    let mut hud = live_hud();
    hud.windows.pointer = Some((-124, 220));
    hud.request(Command::Present(scene(PillState::Running), None))
        .unwrap();
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.uploads, 1);
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|v| *v == 0)
    );
}

#[tokio::test(start_paused = true)]
async fn audit_interrupt_discards_pending_and_rendered_impacts() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Click { at: (-100, 230) });
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert!(hud.animation.active());
    feedback(&hud, 7, 2, HudCueKind::Shortcut("Ctrl+A".into()));
    hud.request(Command::Present(
        scene(PillState::Listening),
        Some(HudContext {
            generation_id: 8,
            ..Default::default()
        }),
    ))
    .unwrap();
    assert!(!hud.animation.active());
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|v| *v == 0)
    );
}

#[tokio::test(start_paused = true)]
async fn audit_target_expires_without_finish() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    feedback(
        &hud,
        7,
        1,
        HudCueKind::Target(HudTarget {
            point: (-140, 200),
            bounds: None,
        }),
    );
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert!(hud.animation.active());
    tokio::time::advance(Duration::from_secs(3)).await;
    hud.poll().unwrap();
    assert!(!hud.animation.active());
}

#[tokio::test(start_paused = true)]
async fn audit_full_frame_surfaces_keep_discrete_cues_only() {
    let mut hud = live_hud();
    hud.windows.full_frames_only = true;
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Click { at: (-140, 200) });
    for i in 0..7 {
        hud.windows.pointer = Some((-20 - i, 210));
        tokio::time::advance(FRAME).await;
        hud.poll().unwrap();
    }
    assert_eq!(hud.windows.uploads, 8);
    assert_eq!(hud.windows.canvas_updates, 2);
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert_eq!(hud.windows.canvas_updates, 3);
}

#[test]
fn feedback_returns_while_the_real_inbox_is_locked() {
    let overlay =
        NativeOverlay::start(|| Ok(TestSurfaces::default()), HudOptions::default()).unwrap();
    let cue = HudCue {
        generation_id: 0,
        seq: 1,
        at: Instant::now(),
        kind: HudCueKind::Partial("busy".into()),
    };
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut guard = overlay.shared.feedback.lock().unwrap();
        scope.spawn(|| {
            overlay.feedback(cue.clone());
            tx.send(()).unwrap();
        });
        let returned = rx.recv_timeout(Duration::from_secs(2));
        assert!(guard.drain(0).is_empty());
        drop(guard);
        returned.expect("feedback blocked waiting for the inbox");
    });
    overlay.feedback(cue);
    assert_eq!(overlay.shared.feedback.lock().unwrap().drain(0).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn finished_instant_shortcut_survives_only_until_its_original_deadline() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Shortcut("Ctrl+A".into()));
    hud.request(Command::Finish(
        scene(PillState::Ready),
        HudContext {
            generation_id: 8,
            ..Default::default()
        },
    ))
    .unwrap();
    assert!(hud.animation.active());
    feedback(&hud, 7, 2, HudCueKind::Click { at: (-100, 100) });
    tokio::time::advance(Duration::from_millis(1100)).await;
    hud.poll().unwrap();
    assert!(!hud.animation.active());
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|v| *v == 0)
    );
}

#[test]
fn annotations_are_identical_at_every_pill_scale() {
    let mut hud = live_hud();
    let mut s = scene(PillState::Ready);
    let start = NormPoint { x: 0.25, y: 0.25 };
    let end = NormPoint { x: 0.75, y: 0.75 };
    s.shapes = vec![
        OverlayShape::Circle {
            center: start,
            radius_px: 32.,
        },
        OverlayShape::Box {
            bounds: Rect {
                x: -300,
                y: 230,
                width: 34,
                height: 80,
            },
        },
        OverlayShape::Arrow {
            from: start,
            to: end,
        },
        OverlayShape::Label {
            at: end,
            text: "Result".into(),
        },
    ];
    let mut reference = None;
    for scale in [1., 0.5, 1.5, 2., 3.] {
        hud.options.scale = Some(scale);
        hud.windows.dock = Some(Rect {
            width: 3840,
            height: 2160,
            ..SCREEN
        });
        hud.request(Command::Present(
            scene(PillState::Ready),
            Some(HudContext::default()),
        ))
        .unwrap();
        hud.request(Command::Present(s.clone(), Some(HudContext::default())))
            .unwrap();
        let pixels = hud.windows.canvas.as_ref().unwrap().data();
        assert!(pixels.iter().any(|v| *v != 0));
        assert!(reference.get_or_insert_with(|| pixels.to_vec()) == pixels);
    }
}

#[test]
fn stop_delivered_in_poll_after_dpi_redraw() {
    let mut hud = live_hud();
    let mut events = hud.events.stream();
    hud.windows.dock = Some(Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    });
    show(&mut hud, review_state());
    let stop = click(hud.layout.as_ref().unwrap().stop);
    hud.windows.dpi = Some(144);
    hud.windows.inputs.push(UiInput::Redraw);
    hud.poll().unwrap();
    assert_eq!(hud.layout.as_ref().unwrap().scale, 1.5);
    hud.windows.inputs.push(stop);
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
}

#[test]
fn failed_remap_retries_without_another_capture() {
    for polling in [false, true] {
        let mut hud = live_hud();
        show(&mut hud, PillState::Editing);
        hud.request(Command::Hide).unwrap();
        hud.windows.fail_remap = true;
        assert!(hud.request(Command::Restore).is_err());
        assert!(!hud.windows.visible && hud.pending_remap);
        assert_eq!(hud.hidden, 0);
        if polling {
            hud.poll().unwrap();
        } else {
            hud.present(scene(PillState::Editing), true).unwrap();
        }
        assert!(hud.windows.visible && hud.windows.editing && hud.mapped && !hud.pending_remap);
        assert_eq!(hud.hidden, 0);
    }
}

#[test]
fn retry_uploads_cleared_canvas_after_draw_error() {
    let mut hud = live_hud();
    let mut marked = scene(PillState::Ready);
    marked.shapes.push(OverlayShape::Box {
        bounds: Rect {
            x: -260,
            y: 130,
            width: 55,
            height: 32,
        },
    });
    hud.present(marked, true).unwrap();
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .any(|p| *p != 0)
    );
    hud.windows.fail_draw = true;
    assert!(hud.present(scene(PillState::Ready), true).is_err());
    hud.present(scene(PillState::Ready), true).unwrap();
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|p| *p == 0)
    );
}

#[tokio::test(start_paused = true)]
async fn drag_is_discrete_on_full_frames_and_expires_with_phase() {
    let mut hud = live_hud();
    hud.windows.full_frames_only = true;
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Phase(HudPhase::Dragging));
    for n in 0..6 {
        feedback(
            &hud,
            7,
            n + 2,
            HudCueKind::Drag {
                from: (-250, 180),
                to: (-100 + n as i32, 250),
            },
        );
        tokio::time::advance(FRAME).await;
        hud.poll().unwrap();
    }
    assert_eq!(hud.windows.canvas_updates, 2);
    assert_eq!(hud.animation.phase(), Some(HudPhase::Dragging));
    tokio::time::advance(Duration::from_secs(4)).await;
    hud.poll().unwrap();
    assert_eq!(hud.animation.phase(), None);
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|p| *p == 0)
    );
    let expected = hud
        .renderer
        .pill(
            &PillState::Running,
            hud.layout.as_ref().unwrap(),
            "open calendar",
            None,
        )
        .unwrap();
    assert_eq!(hud.pill.as_ref().unwrap().data(), expected.data());
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn root_click_distinguishes_old_stop_from_new_confirm() {
    let mut hud = live_hud();
    let mut events = hud.events.stream();
    hud.windows.dock = Some(Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    });
    show(&mut hud, review_state());
    let old = hud.layout.as_ref().unwrap().bounds;
    let local = (624, 38);
    hud.windows.dpi = Some(144);
    hud.windows.inputs.push(UiInput::Redraw);
    hud.poll().unwrap();
    let new = hud.layout.as_ref().unwrap().bounds;
    let press = |b: Rect| UiInput::RootClick {
        local,
        root: (b.x + local.0, b.y + local.1),
        time: 7,
        predates: false,
    };
    hud.windows.inputs.push(press(old));
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
    tokio::time::advance(LAYOUT_SETTLE).await;
    hud.windows.inputs.push(press(new));
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::ConfirmClicked(32)
    );
}

#[tokio::test(start_paused = true)]
async fn retirement_clears_active_and_pending_cues_before_next_scene() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Click { at: (-100, 230) });
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert!(hud.animation.active());
    feedback(&hud, 7, 2, HudCueKind::Shortcut("Ctrl+A".into()));
    hud.shared.minimum_generation.store(8, Ordering::Release);
    hud.poll().unwrap();
    assert!(!hud.animation.active());
    assert!(hud.shared.feedback.lock().unwrap().drain(8).is_empty());
    assert!(
        hud.windows
            .canvas
            .as_ref()
            .unwrap()
            .data()
            .iter()
            .all(|p| *p == 0)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn old_stop_is_guarded_when_redock_keeps_the_same_window_origin() {
    let mut hud = live_hud();
    let mut events = hud.events.stream();
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    hud.windows.dock = Some(host);
    show(&mut hud, review_state());
    let old = hud.layout.as_ref().unwrap().bounds;
    hud.windows.dpi = Some(144);
    let shift = old.x - hud.layout(&scene(review_state())).unwrap().bounds.x;
    hud.windows.dock = Some(Rect { x: shift, ..host });
    hud.windows.server_time = Some(8);
    hud.windows.inputs.push(UiInput::Redraw);
    hud.poll().unwrap();
    tokio::time::advance(LAYOUT_SETTLE).await;
    let new = hud.layout.as_ref().unwrap();
    assert_eq!(new.bounds.x, old.x);
    assert!(new.confirm.unwrap().contains(624, 38));
    hud.windows.inputs.push(UiInput::RootClick {
        local: (624, 38),
        root: (old.x + 624, old.y + 38),
        time: 7,
        predates: false,
    });
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
}

fn live_on(width: u32, dpi: u32) -> Hud<TestSurfaces> {
    let mut hud = live_hud();
    hud.windows.dock = Some(Rect {
        x: 0,
        y: 0,
        width,
        height: 600,
    });
    hud.windows.dpi = Some(dpi);
    hud
}

fn redraw(hud: &mut Hud<TestSurfaces>, dpi: u32) {
    hud.windows.dpi = Some(dpi);
    hud.windows.inputs.push(UiInput::Redraw);
    hud.poll().unwrap();
}

#[tokio::test(start_paused = true)]
async fn queued_cancel_cannot_confirm_after_same_origin_resize() {
    let mut hud = live_on(800, 192);
    let mut events = hud.events.stream();
    show(&mut hud, review_state());
    let old = hud.layout.clone().unwrap();
    assert!(old.cancel.unwrap().contains(500, 155));
    tokio::time::advance(Duration::from_millis(300)).await;
    redraw(&mut hud, 144);
    let new = hud.layout.as_ref().unwrap();
    assert_eq!(old.bounds.x, new.bounds.x);
    assert!(new.confirm.unwrap().contains(500, 155));
    hud.windows.inputs.push(UiInput::Click(500, 155));
    hud.poll().unwrap();
    assert!(events.next().now_or_never().is_none());
}

#[tokio::test(start_paused = true)]
async fn queued_editor_click_cannot_authorize_a_new_review() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    show(&mut hud, PillState::Running);
    assert!(
        hud.layout
            .as_ref()
            .unwrap()
            .editor
            .unwrap()
            .contains(450, 38)
    );
    show(&mut hud, review_state());
    assert!(
        hud.layout
            .as_ref()
            .unwrap()
            .confirm
            .unwrap()
            .contains(450, 38)
    );
    hud.windows.inputs.push(UiInput::Click(450, 38));
    hud.poll().unwrap();
    assert!(events.next().now_or_never().is_none());
}

#[tokio::test(start_paused = true)]
async fn queued_stop_survives_resize_in_running_and_paused() {
    for pill in [PillState::Running, PillState::Paused] {
        let mut hud = live_on(1920, 96);
        let mut events = hud.events.stream();
        show(&mut hud, pill);
        let stop = click(hud.layout.as_ref().unwrap().stop);
        redraw(&mut hud, 120);
        hud.windows.inputs.push(stop);
        hud.poll().unwrap();
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::StopClicked
        );
        assert!(events.next().now_or_never().is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn deliberate_local_confirmation_after_settle_is_not_old_stop() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    show(&mut hud, review_state());
    let stop = click(hud.layout.as_ref().unwrap().stop);
    redraw(&mut hud, 144);
    tokio::time::advance(LAYOUT_SETTLE).await;
    hud.windows.inputs.push(stop);
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::ConfirmClicked(32)
    );
}

#[test]
fn editing_focus_retries_after_draw_or_remap_error() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Ready);
    hud.windows.fail_draw = true;
    assert!(hud.present(scene(PillState::Editing), true).is_err());
    assert_eq!(hud.windows.focus_calls, 0);
    hud.poll().unwrap();
    assert!(hud.windows.editing);
    hud.request(Command::Hide).unwrap();
    hud.windows.fail_focus = true;
    assert!(hud.request(Command::Restore).is_err());
    assert!(!hud.windows.editing);
    hud.poll().unwrap();
    assert!(hud.windows.editing);
    assert_eq!(hud.windows.focus_calls, 3);
}

#[tokio::test(start_paused = true)]
async fn expired_impacts_are_removed_before_the_first_remapped_frame() {
    let mut hud = live_hud();
    show(&mut hud, PillState::Running);
    feedback(&hud, 7, 1, HudCueKind::Click { at: (-100, 230) });
    feedback(&hud, 7, 2, HudCueKind::Shortcut("Ctrl+A".into()));
    tokio::time::advance(FRAME).await;
    hud.poll().unwrap();
    assert!(hud.animation.active());
    hud.request(Command::Hide).unwrap();
    hud.request(Command::Hide).unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    hud.request(Command::Restore).unwrap();
    assert!(!hud.windows.visible);
    hud.request(Command::Restore).unwrap();
    assert!(hud.windows.visible && !hud.windows.stale_on_map);
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn x11_rejects_pre_presentation_clicks_even_after_settle_and_across_wrap() {
    for presented in [500u32, 3, u32::MAX - 1] {
        let mut hud = live_on(800, 192);
        let mut events = hud.events.stream();
        show(&mut hud, review_state());
        hud.windows.server_time = Some(presented);
        redraw(&mut hud, 144);
        let layout = hud.layout.as_ref().unwrap();
        let b = layout.bounds;
        assert!(layout.confirm.unwrap().contains(500, 155));
        let click = |time, predates| UiInput::RootClick {
            local: (500, 155),
            root: (b.x + 500, b.y + 155),
            time,
            predates,
        };
        tokio::time::advance(Duration::from_secs(1)).await;
        for stale in [
            click(presented.wrapping_sub(1), false),
            click(presented, true),
            click(presented.wrapping_add(249), false),
        ] {
            hud.windows.inputs.push(stale);
            hud.poll().unwrap();
            assert!(events.next().now_or_never().is_none());
        }
        hud.windows
            .inputs
            .push(click(presented.wrapping_add(250), false));
        hud.poll().unwrap();
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::ConfirmClicked(32)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn changed_review_id_rearms_confirm_but_repainting_same_review_does_not() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    show(&mut hud, review_state());
    tokio::time::advance(LAYOUT_SETTLE).await;
    let mut state = review_state();
    let PillState::Reviewing(prompt) = &mut state else {
        unreachable!()
    };
    prompt.review_id = 33;
    show(&mut hud, state.clone());
    hud.windows
        .inputs
        .push(click(hud.layout.as_ref().unwrap().confirm));
    hud.poll().unwrap();
    assert!(events.next().now_or_never().is_none());
    tokio::time::advance(LAYOUT_SETTLE).await;
    show(&mut hud, state);
    hud.windows
        .inputs
        .push(click(hud.layout.as_ref().unwrap().confirm));
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::ConfirmClicked(33)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn queued_editor_click_cannot_cancel_a_new_review() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    show(&mut hud, PillState::Running);
    let local = (530, 38);
    let old = hud.layout.as_ref().unwrap();
    assert!(old.editor.unwrap().contains(local.0, local.1));
    let root = (old.bounds.x + local.0, old.bounds.y + local.1);
    hud.windows.server_time = Some(700);
    show(&mut hud, review_state());
    assert!(
        hud.layout
            .as_ref()
            .unwrap()
            .cancel
            .unwrap()
            .contains(local.0, local.1)
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    for (time, predates) in [(699, false), (700, true)] {
        hud.windows.inputs.push(UiInput::RootClick {
            local,
            root,
            time,
            predates,
        });
        hud.poll().unwrap();
        assert!(events.next().now_or_never().is_none());
    }
    hud.windows.inputs.push(UiInput::RootClick {
        local,
        root,
        time: 701,
        predates: false,
    });
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::CancelClicked(32)
    );
}

#[test]
fn failed_redock_keeps_the_visible_stop_active() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    show(&mut hud, PillState::Running);
    let stop = click(hud.layout.as_ref().unwrap().stop);
    hud.windows.dpi = Some(144);
    hud.windows.fail_draw = true;
    hud.windows.inputs.push(UiInput::Redraw);
    assert!(hud.poll().is_err());
    hud.windows.inputs.push(stop);
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
}

#[test]
fn redraw_does_not_reopen_a_dismissed_editor() {
    for exit in [UiInput::FocusLost, UiInput::Escape] {
        let mut hud = live_hud();
        let mut events = hud.events.stream();
        show(&mut hud, PillState::Editing);
        hud.windows.inputs = vec![exit, UiInput::Redraw];
        hud.poll().unwrap();
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::CancelEdit
        );
        assert!(!hud.desired_editing && !hud.focused_editing && !hud.windows.editing);
        assert_eq!(hud.windows.focus_calls, 1);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn stale_editor_click_does_not_resume_newly_paused_session() {
    for state in [PillState::Running, PillState::Ready] {
        let mut hud = live_on(1920, 96);
        hud.windows.dock.as_mut().unwrap().height = 1080;
        let mut events = hud.events.stream();
        hud.windows.server_time = Some(100);
        show(&mut hud, state);
        let local = (530, 38);
        let old = hud.layout.as_ref().unwrap();
        assert!(old.editor.unwrap().contains(local.0, local.1));
        let root = (old.bounds.x + local.0, old.bounds.y + local.1);
        hud.windows.server_time = Some(200);
        show(&mut hud, PillState::Paused);
        let press = |time| UiInput::RootClick {
            local,
            root,
            time,
            predates: false,
        };
        hud.windows.inputs.push(press(150));
        hud.poll().unwrap();
        assert!(events.next().now_or_never().is_none());
        hud.windows.inputs.push(press(201));
        hud.poll().unwrap();
        assert_eq!(
            events.next().now_or_never().unwrap().unwrap().unwrap(),
            OverlayEvent::ResumeClicked
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn consecutive_presentations_preserve_displaced_stop_until_drained() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    hud.windows.server_time = Some(100);
    show(&mut hud, PillState::Running);
    let old = hud.layout.as_ref().unwrap().bounds;
    hud.windows.dock.as_mut().unwrap().width = 1280;
    hud.windows.server_time = Some(200);
    show(&mut hud, PillState::Running);
    hud.windows.server_time = Some(300);
    show(&mut hud, review_state());
    let new = hud.layout.as_ref().unwrap().bounds;
    tokio::time::advance(LAYOUT_SETTLE).await;
    hud.windows.inputs = vec![
        UiInput::RootClick {
            local: (530, 38),
            root: (new.x + 530, new.y + 38),
            time: 250,
            predates: true,
        },
        UiInput::RootClick {
            local: (624, 38),
            root: (old.x + 624, old.y + 38),
            time: 199,
            predates: true,
        },
    ];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
    assert!(hud.prior_stops.is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn two_displaced_docks_do_not_turn_intervening_editor_click_into_stop() {
    let mut hud = live_on(1280, 96);
    let mut events = hud.events.stream();
    hud.windows.server_time = Some(100);
    show(&mut hud, PillState::Running);
    let first = hud.layout.as_ref().unwrap();
    let stop = (624, 38);
    assert!(first.stop.unwrap().contains(stop.0, stop.1));
    let root = (first.bounds.x + stop.0, first.bounds.y + stop.1);

    hud.windows.dock.as_mut().unwrap().width = 1920;
    hud.windows.server_time = Some(200);
    show(&mut hud, PillState::Running);
    let middle = hud.layout.as_ref().unwrap();
    let middle_bounds = middle.bounds;
    let middle_editor = middle.editor.unwrap();
    let editor = (root.0 - middle_bounds.x, root.1 - middle_bounds.y);
    assert!(middle_editor.contains(editor.0, editor.1));

    hud.windows.dock.as_mut().unwrap().width = 1600;
    hud.windows.server_time = Some(300);
    show(&mut hud, PillState::Running);
    let last = hud.layout.as_ref().unwrap();
    let current_stop_root = (last.bounds.x + stop.0, last.bounds.y + stop.1);
    let overlap_editor = (
        current_stop_root.0 - middle_bounds.x,
        current_stop_root.1 - middle_bounds.y,
    );
    assert!(middle_editor.contains(overlap_editor.0, overlap_editor.1));

    let press = |local, root, time| UiInput::RootClick {
        local,
        root,
        time,
        predates: true,
    };
    hud.windows.inputs.push(press(editor, root, 250));
    hud.windows
        .inputs
        .push(press(overlap_editor, current_stop_root, 250));
    hud.poll().unwrap();
    assert!(events.next().now_or_never().is_none());

    hud.windows.inputs.push(press(stop, root, 199));
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn stationary_stop_survives_review_id_change_before_new_marker() {
    let mut hud = live_on(1920, 96);
    let mut events = hud.events.stream();
    hud.windows.server_time = Some(100);
    show(&mut hud, review_state());

    let mut next = review_state();
    let PillState::Reviewing(prompt) = &mut next else {
        unreachable!()
    };
    prompt.review_id = 33;
    hud.windows.server_time = Some(200);
    show(&mut hud, next);

    let layout = hud.layout.as_ref().unwrap();
    let b = layout.bounds;
    let confirm = layout.confirm.unwrap();
    let confirm_local = (
        confirm.x + confirm.width as i32 / 2,
        confirm.y + confirm.height as i32 / 2,
    );
    let stop = layout.stop.unwrap();
    let stop_local = (
        stop.x + stop.width as i32 / 2,
        stop.y + stop.height as i32 / 2,
    );
    let root = |p: (i32, i32)| (b.x + p.0, b.y + p.1);

    tokio::time::advance(LAYOUT_SETTLE).await;
    hud.windows.inputs = vec![
        UiInput::RootClick {
            local: confirm_local,
            root: root(confirm_local),
            time: 199,
            predates: true,
        },
        UiInput::RootClick {
            local: stop_local,
            root: root(stop_local),
            time: 199,
            predates: true,
        },
    ];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert!(events.next().now_or_never().is_none());
    assert!(hud.prior_stops.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn stationary_stop_click_after_dpi_redock_but_before_marker_still_stops() {
    let mut hud = live_on(1920, 96);
    hud.windows.dock.as_mut().unwrap().height = 1080;
    let mut events = hud.events.stream();
    hud.windows.server_time = Some(100);
    show(&mut hud, PillState::Running);
    let old_stop = hud.layout.as_ref().unwrap().stop.unwrap();
    let old_bounds = hud.layout.as_ref().unwrap().bounds;
    let stop_screen = (
        old_bounds.x + old_stop.x + old_stop.width as i32 / 2,
        old_bounds.y + old_stop.y + old_stop.height as i32 / 2,
    );

    hud.windows.dpi = Some(108);
    hud.windows.server_time = Some(200);
    hud.windows.inputs.push(UiInput::Redraw);
    hud.poll().unwrap();

    let new_bounds = hud.layout.as_ref().unwrap().bounds;
    let new_local = (stop_screen.0 - new_bounds.x, stop_screen.1 - new_bounds.y);
    assert!(
        hud.layout
            .as_ref()
            .unwrap()
            .stop
            .unwrap()
            .contains(new_local.0, new_local.1)
    );
    hud.windows.inputs.push(UiInput::RootClick {
        local: new_local,
        root: stop_screen,
        time: 199,
        predates: true,
    });
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
}

#[test]
fn dragging_pill_moves_in_place_snaps_on_release_and_persists_across_states() {
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let mut hud = Hud::with_options(
        TestSurfaces {
            dock: Some(host),
            safe_insets: Some(SafeInsets {
                top: 40,
                left: 0,
                bottom: 60,
                right: 0,
            }),
            move_fast: true,
            ..Default::default()
        },
        Events::default(),
        HudOptions::default(),
        Shared::default(),
    );
    hud.present(scene(PillState::Ready), true).unwrap();
    let initial = hud.layout.as_ref().unwrap().bounds;
    let status = hud.layout.as_ref().unwrap().status;
    let local = (
        status.x + status.width as i32 / 2,
        status.y + status.height as i32 / 2,
    );
    let start_root = (initial.x + local.0, initial.y + local.1);
    let uploads_before = hud.windows.uploads;

    // Movement below threshold does not move the Pill.
    hud.windows.inputs = vec![
        UiInput::DragStart {
            local,
            root: start_root,
        },
        UiInput::DragMove {
            root: (start_root.0 + 2, start_root.1 + 1),
        },
    ];
    hud.poll().unwrap();
    assert_eq!(hud.windows.pill_bounds, Some(initial));
    assert_eq!(hud.windows.move_calls, 0);

    // Drag to near the bottom-right corner and release: snaps to BottomRight.
    let target_root = (start_root.0 + 700, start_root.1 + 920);
    hud.windows.inputs = vec![
        UiInput::DragMove {
            root: (start_root.0 + 300, start_root.1 + 400),
        },
        UiInput::DragMove { root: target_root },
        UiInput::DragEnd { root: target_root },
    ];
    hud.poll().unwrap();
    assert_eq!(hud.windows.uploads, uploads_before);
    assert!(hud.windows.move_calls >= 1);
    assert_eq!(
        hud.placement,
        PillPlacement::Anchored(PillAnchor::BottomRight)
    );

    let snapped = hud.windows.pill_bounds.unwrap();
    assert_eq!(snapped.x + snapped.width as i32, 1920 - 18);
    assert_eq!(snapped.y + snapped.height as i32, 1080 - 60 - 18);

    // State changes keep the Pill pinned to BottomRight across different widths.
    for state in [PillState::Paused, PillState::Terminated, PillState::Ready] {
        hud.present(scene(state), true).unwrap();
        let b = hud.windows.pill_bounds.unwrap();
        assert_eq!(b.x + b.width as i32, 1920 - 18);
        assert_eq!(b.y + b.height as i32, 1080 - 60 - 18);
    }
}

#[test]
fn dragging_on_interactive_controls_never_moves_pill_and_keeps_stop_immediate() {
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let mut hud = Hud::with_options(
        TestSurfaces {
            dock: Some(host),
            move_fast: true,
            ..Default::default()
        },
        Events::default(),
        HudOptions::default(),
        Shared::default(),
    );
    let mut events = hud.events.stream();
    hud.present(scene(PillState::Running), true).unwrap();
    let initial = hud.layout.as_ref().unwrap().bounds;
    let stop = hud.layout.as_ref().unwrap().stop.unwrap();
    let local = (
        stop.x + stop.width as i32 / 2,
        stop.y + stop.height as i32 / 2,
    );
    let start_root = (initial.x + local.0, initial.y + local.1);

    hud.windows.inputs = vec![
        #[cfg(not(target_os = "linux"))]
        UiInput::Click(local.0, local.1),
        #[cfg(target_os = "linux")]
        UiInput::RootClick {
            local,
            root: start_root,
            time: 100,
            predates: false,
        },
        UiInput::DragStart {
            local,
            root: start_root,
        },
        UiInput::DragMove {
            root: (start_root.0 + 400, start_root.1 + 400),
        },
        UiInput::DragEnd {
            root: (start_root.0 + 400, start_root.1 + 400),
        },
    ];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    assert_eq!(hud.windows.pill_bounds, Some(initial));
    assert_eq!(hud.windows.move_calls, 0);
}

#[test]
fn hiding_for_capture_cancels_in_progress_drag_and_restores_committed_placement() {
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let mut hud = Hud::with_options(
        TestSurfaces {
            dock: Some(host),
            move_fast: true,
            ..Default::default()
        },
        Events::default(),
        HudOptions::default(),
        Shared::default(),
    );
    hud.present(scene(PillState::Ready), true).unwrap();
    let initial = hud.layout.as_ref().unwrap().bounds;
    let status = hud.layout.as_ref().unwrap().status;
    let local = (
        status.x + status.width as i32 / 2,
        status.y + status.height as i32 / 2,
    );
    let start_root = (initial.x + local.0, initial.y + local.1);

    hud.windows.inputs = vec![
        UiInput::DragStart {
            local,
            root: start_root,
        },
        UiInput::DragMove {
            root: (start_root.0 + 200, start_root.1 + 200),
        },
    ];
    hud.poll().unwrap();
    assert!(matches!(hud.placement, PillPlacement::Dragging { .. }));

    hud.request(Command::Hide).unwrap();
    assert!(hud.drag.is_none());
    assert_eq!(
        hud.placement,
        PillPlacement::Anchored(PillAnchor::TopCenter)
    );
    hud.request(Command::Restore).unwrap();
    // Restore immediately paints the Pill back at the committed placement without needing present().
    assert_eq!(hud.windows.pill_bounds, Some(initial));
}

#[test]
fn lost_drag_end_never_blocks_emergency_stop_or_subsequent_controls() {
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let mut hud = Hud::with_options(
        TestSurfaces {
            dock: Some(host),
            move_fast: true,
            ..Default::default()
        },
        Events::default(),
        HudOptions::default(),
        Shared::default(),
    );
    let mut events = hud.events.stream();
    hud.present(scene(PillState::Running), true).unwrap();
    let initial = hud.layout.as_ref().unwrap().bounds;
    let status = hud.layout.as_ref().unwrap().status;
    let local = (
        status.x + status.width as i32 / 2,
        status.y + status.height as i32 / 2,
    );
    let start_root = (initial.x + local.0, initial.y + local.1);

    // Drag moves the Pill, then DragEnd is lost.
    hud.windows.inputs = vec![
        UiInput::DragStart {
            local,
            root: start_root,
        },
        UiInput::DragMove {
            root: (start_root.0 + 300, start_root.1 + 300),
        },
    ];
    hud.poll().unwrap();
    assert!(hud.drag.as_ref().is_some_and(|d| d.active));

    // Clicking Stop on the moved Pill must still fire immediately and clear the stale drag.
    let moved = hud.layout.as_ref().unwrap().bounds;
    let stop = hud.layout.as_ref().unwrap().stop.unwrap();
    let slocal = (
        stop.x + stop.width as i32 / 2,
        stop.y + stop.height as i32 / 2,
    );
    hud.windows.inputs = vec![
        #[cfg(not(target_os = "linux"))]
        UiInput::Click(slocal.0, slocal.1),
        #[cfg(target_os = "linux")]
        UiInput::RootClick {
            local: slocal,
            root: (moved.x + slocal.0, moved.y + slocal.1),
            time: 200,
            predates: false,
        },
    ];
    hud.poll().unwrap();
    assert!(hud.drag.is_none());
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::StopClicked
    );
    let _ = moved;
}

#[tokio::test(start_paused = true)]
async fn fast_flick_in_single_poll_batch_commits_drag_and_rearms_confirm() {
    let host = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let mut hud = Hud::with_options(
        TestSurfaces {
            dock: Some(host),
            move_fast: true,
            #[cfg(target_os = "linux")]
            server_time: Some(100),
            ..Default::default()
        },
        Events::default(),
        HudOptions::default(),
        Shared::default(),
    );
    let mut events = hud.events.stream();
    let review = PillState::Reviewing(ReviewPrompt {
        review_id: 9,
        summary: "Reset canvas".into(),
        deadline: Instant::now() + Duration::from_secs(10),
    });
    hud.present(scene(review), true).unwrap();
    tokio::time::advance(LAYOUT_SETTLE).await;

    let initial = hud.layout.as_ref().unwrap().bounds;
    let status = hud.layout.as_ref().unwrap().status;
    let local = (
        status.x + status.width as i32 / 2,
        status.y + status.height as i32 / 2,
    );
    let start_root = (initial.x + local.0, initial.y + local.1);
    let end_root = (start_root.0 - 500, start_root.1);

    // Entire flick arrives in one poll batch.
    #[cfg(target_os = "linux")]
    {
        hud.windows.server_time = Some(200);
    }
    hud.windows.inputs = vec![
        UiInput::DragStart {
            local,
            root: start_root,
        },
        UiInput::DragMove { root: end_root },
        UiInput::DragEnd { root: end_root },
    ];
    hud.poll().unwrap();
    assert_ne!(hud.windows.pill_bounds, Some(initial));

    // Confirm must wait for LAYOUT_SETTLE after the Pill moved.
    let confirm = hud.layout.as_ref().unwrap().confirm.unwrap();
    let clocal = (
        confirm.x + confirm.width as i32 / 2,
        confirm.y + confirm.height as i32 / 2,
    );
    let _cbounds = hud.layout.as_ref().unwrap().bounds;
    hud.windows.inputs = vec![
        #[cfg(not(target_os = "linux"))]
        UiInput::Click(clocal.0, clocal.1),
        #[cfg(target_os = "linux")]
        UiInput::RootClick {
            local: clocal,
            root: (_cbounds.x + clocal.0, _cbounds.y + clocal.1),
            time: 300,
            predates: false,
        },
    ];
    hud.poll().unwrap();
    assert!(events.next().now_or_never().is_none());

    tokio::time::advance(LAYOUT_SETTLE).await;
    hud.windows.inputs = vec![
        #[cfg(not(target_os = "linux"))]
        UiInput::Click(clocal.0, clocal.1),
        #[cfg(target_os = "linux")]
        UiInput::RootClick {
            local: clocal,
            root: (_cbounds.x + clocal.0, _cbounds.y + clocal.1),
            time: 500,
            predates: false,
        },
    ];
    hud.poll().unwrap();
    assert_eq!(
        events.next().now_or_never().unwrap().unwrap().unwrap(),
        OverlayEvent::ConfirmClicked(9)
    );
}
