// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Fast headless UI regression checks for DS10 Compare (`DS01-009` above-the-fold
//! pair identity and incompatibility verdict, `DS01-010` responsive `460×540`
//! stacking and unclipped controls with resize focus retention, `DS01-015`
//! `InlineNotice` for `Comparison.notice`, `DS01-016` `MetricsSection` table
//! focus ring on `PageUp`/`PageDown`/`Home`/`End`, and a real `studio-engine`
//! paired-stream compatible & incompatible Compare journey).

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, WindowInner, ensure_item_tree_instantiated,
};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
    VecModel,
};
use studio_app::compare::pictures::{
    self, Arrangement as PictureArrangement, Input as PictureInput, Stage as PictureStage,
};
use studio_app::compare::{Input as CompareInput, Status as CompareStatus};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::metrics::Input as MetricInput;
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_app::{
    AppWindow, ComparePictures, CompareState, Comparison, MetricFrame, Palette, QualityMetrics,
    Semantic, SemanticView, WorkspaceView,
};
use studio_domain::compare::metrics::MetricReportFormat;
use studio_domain::compare::{Compatibility, Side};

const IVF_8BIT_A: &[u8] =
    include_bytes!("../../../tests/fixtures/c01-reference-layout/c01-reference-layout-8bit.ivf");
const IVF_8BIT_B: &[u8] = include_bytes!(
    "../../../tests/fixtures/c01-reference-layout/c01-reference-layout-changed-8bit.ivf"
);
const IVF_10BIT_B: &[u8] =
    include_bytes!("../../../tests/fixtures/c01-reference-layout/c01-reference-layout-10bit.ivf");

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
const ERROR_FG: Rgb8Pixel = Rgb8Pixel::new(0xC0, 0x24, 0x5F);
const ERROR_SUBTLE: Rgb8Pixel = Rgb8Pixel::new(0xFD, 0xEB, 0xF2);
const WARNING_SUBTLE: Rgb8Pixel = Rgb8Pixel::new(0xFE, 0xF5, 0xE5);

struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            text.clone_into(&mut self.1.borrow_mut());
        }
    }
}

fn press(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn click_logical(window: &AppWindow, position: LogicalPosition) {
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
}

fn click(window: &AppWindow, x: usize, y: usize) {
    let x = f32::from(u16::try_from(x).unwrap_or_else(|e| unreachable!("{e}")));
    let y = f32::from(u16::try_from(y).unwrap_or_else(|e| unreachable!("{e}")));
    click_logical(window, LogicalPosition::new(x, y));
}

fn pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let size = window.window().size();
    let width = size.width as usize;
    let mut buf = vec![Rgb8Pixel::default(); width * size.height as usize];
    window.window().request_redraw();
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, width);
    }));
    buf
}

fn render_once(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let _ = pixels(platform, window);
}

fn ring_box(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) -> Option<(usize, usize, usize, usize)> {
    let size = window.window().size();
    let width = size.width as usize;
    let buf = pixels(platform, window);
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut count = 0_usize;
    for (at, px) in buf.iter().enumerate() {
        if *px == RING {
            let x = at % width;
            let y = at / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            count += 1;
        }
    }
    (count >= 12).then_some((min_x, min_y, max_x, max_y))
}

fn ring_right_edge_unclipped(
    buf: &[Rgb8Pixel],
    width: usize,
    ring: (usize, usize, usize, usize),
) -> bool {
    let height = ring.3.saturating_sub(ring.1);
    if height < 12 || ring.2 + 2 >= width {
        return false;
    }
    let y0 = ring.1 + 4;
    let y1 = ring.3.saturating_sub(4);
    let right_col_hits = (y0..=y1)
        .filter(|&y| buf[y * width + ring.2] == RING || buf[y * width + ring.2 - 1] == RING)
        .count();
    let total = y1.saturating_sub(y0) + 1;
    right_col_hits * 4 >= total * 3
}

fn count_color_in_band(buf: &[Rgb8Pixel], width: usize, y_max: usize, color: Rgb8Pixel) -> usize {
    let limit = (y_max * width).min(buf.len());
    buf[..limit].iter().filter(|&&px| px == color).count()
}

fn collect_visible_accessible_labels(window: &AppWindow) -> Vec<String> {
    fn visit(item: &ItemRc, out: &mut Vec<String>) {
        if !item.is_visible() {
            return;
        }
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && !label.is_empty()
        {
            out.push(label.to_string());
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            visit(&node, out);
            child = node.next_sibling();
        }
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let mut out = Vec::new();
    visit(&root, &mut out);
    out
}

fn find_visible_accessible_item(window: &AppWindow, target: &str) -> Option<ItemRc> {
    fn visit(item: &ItemRc, target: &str) -> Option<ItemRc> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| label.as_str() == target)
        {
            return Some(item.clone());
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, target) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    visit(&root, target)
}

fn check_ds01_009_above_the_fold_pair_and_incompatibility(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window.set_workspace(WorkspaceView::Compare);
    let cmp = window.global::<Comparison>();
    cmp.set_state(CompareState::Ready);
    let mut a = cmp.get_a();
    a.name = "baseline-8bit.ivf".into();
    cmp.set_a(a);
    let mut b = cmp.get_b();
    b.name = "candidate-10bit.ivf".into();
    cmp.set_b(b);
    cmp.set_alignment("4 aligned pairs by output order".into());
    cmp.set_alignment_problem(false);
    cmp.set_verdict("Sample values cannot be compared.".into());
    cmp.set_verdict_problem(true);
    cmp.set_verdict_details(
        Rc::new(VecModel::from(vec![SharedString::from(
            "Bit depth differs: side A is 8-bit, side B is 10-bit.",
        )]))
        .into(),
    );
    window.global::<ComparePictures>().set_available(true);

    for (w, h, y_band) in [
        (1320_u32, 840_u32, 260_usize),
        (460_u32, 540_u32, 340_usize),
    ] {
        window.window().set_size(PhysicalSize::new(w, h));
        render_once(platform, window);
        let buf = pixels(platform, window);
        let subtle_px = count_color_in_band(&buf, w as usize, y_band, ERROR_SUBTLE);
        let accent_px = count_color_in_band(&buf, w as usize, y_band, ERROR_FG);
        assert!(
            subtle_px >= 400 && accent_px >= 20,
            "DS01-009: ComparePairBanner incompatibility verdict must render visibly above the fold at {w}x{h} (subtle_px={subtle_px}, accent_px={accent_px})"
        );
        let labels = collect_visible_accessible_labels(window);
        assert!(
            labels
                .iter()
                .any(|l| l.contains("baseline-8bit.ivf") && l.contains("candidate-10bit.ivf")),
            "DS01-009: visible ComparePairBanner must expose both pair names at {w}x{h}"
        );
        assert!(
            labels
                .iter()
                .any(|l| l.contains("Bit depth differs: side A is 8-bit, side B is 10-bit.")),
            "DS01-009: visible ComparePairBanner must expose incompatibility detail text at {w}x{h}"
        );
    }
}

fn check_ds01_010_narrow_layout_and_resize_focus_stability(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window.set_workspace(WorkspaceView::Compare);
    let cmp = window.global::<Comparison>();
    cmp.set_state(CompareState::Empty);
    cmp.set_reference_setup(false);
    cmp.set_notice(SharedString::default());
    window.global::<ComparePictures>().set_available(false);

    let picks = Rc::new(RefCell::new(Vec::<i32>::new()));
    cmp.on_pick({
        let picks = picks.clone();
        move |side| picks.borrow_mut().push(side)
    });
    let ref_picks = Rc::new(RefCell::new(0_usize));
    cmp.on_pick_reference({
        let ref_picks = ref_picks.clone();
        move || *ref_picks.borrow_mut() += 1
    });

    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);

    // Tab to Side A Choose File…, Import Reference…, and Side B Choose File…; confirm vertical
    // stacking (Side B below Side A) and unclipped right FocusRing borders at 460px width.
    let mut first_side_ring = None;
    let mut second_side_ring = None;
    let mut ref_ring = None;
    for _ in 0..32 {
        press(window, Key::Tab);
        let ring = ring_box(platform, window);
        let buf = pixels(platform, window);
        let before_picks = picks.borrow().len();
        let before_refs = *ref_picks.borrow();
        press(window, Key::Return);
        if picks.borrow().len() > before_picks {
            let side = *picks.borrow().last().unwrap_or(&-1);
            let r = ring.unwrap_or_else(|| unreachable!("Choose File… must have FocusRing"));
            assert!(
                ring_right_edge_unclipped(&buf, 460, r),
                "Side {side} Choose File… FocusRing clipped at 460px: {r:?}"
            );
            if side == 0 && first_side_ring.is_none() {
                first_side_ring = Some(r);
            } else if side == 1 && second_side_ring.is_none() {
                second_side_ring = Some(r);
            }
        } else if *ref_picks.borrow() > before_refs && ref_ring.is_none() {
            let r = ring.unwrap_or_else(|| unreachable!("Import Reference… must have FocusRing"));
            assert!(
                ring_right_edge_unclipped(&buf, 460, r),
                "Import Reference… FocusRing clipped at 460px: {r:?}"
            );
            ref_ring = Some(r);
        }
        if first_side_ring.is_some() && second_side_ring.is_some() && ref_ring.is_some() {
            break;
        }
    }
    let a_rect =
        first_side_ring.unwrap_or_else(|| unreachable!("did not reach Side A Choose File…"));
    let b_rect =
        second_side_ring.unwrap_or_else(|| unreachable!("did not reach Side B Choose File…"));
    assert!(
        b_rect.1 > a_rect.3,
        "DS01-010: SideCard B must stack vertically below SideCard A at 460px (A={a_rect:?}, B={b_rect:?})"
    );

    // Side B Choose File… holds focus now: resize 460x540 -> 1320x840 -> 460x540 and press Return
    // without re-Tabbing to confirm single-instance SideCard preserves focus across breakpoint.
    let before = picks.borrow().len();
    window.window().set_size(PhysicalSize::new(1320, 840));
    render_once(platform, window);
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    press(window, Key::Return);
    assert_eq!(
        picks.borrow().len(),
        before + 1,
        "resizing CompareView across 680px stacking breakpoint must preserve SideCard focus"
    );
    assert_eq!(picks.borrow().last().copied(), Some(1));
}

fn check_ds01_015_notice_inline_rendering(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let cmp = window.global::<Comparison>();
    cmp.set_state(CompareState::Empty);
    cmp.set_notice_problem(true);
    let notice_text = "Side B changed on disk since the comparison started. Reload side B to compare the current file.";
    cmp.set_notice(notice_text.into());
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    let buf = pixels(platform, window);
    let warn_px = count_color_in_band(&buf, 460, 540, WARNING_SUBTLE);
    assert!(
        warn_px >= 600,
        "DS01-015: Comparison.notice must render as a warning InlineNotice at 460x540 (warn_px={warn_px})"
    );
    let labels = collect_visible_accessible_labels(window);
    assert!(
        labels.iter().any(|l| l.contains(notice_text)),
        "DS01-015: rendered InlineNotice must contain the full Comparison.notice text"
    );
    cmp.set_notice(SharedString::default());
    cmp.set_notice_problem(false);
}

fn find_control_x_span(window: &AppWindow, label: &str) -> Option<(f32, f32)> {
    fn visit(item: &ItemRc, label: &str) -> Option<(f32, f32)> {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            let rect = item.geometry();
            let start = item.map_to_window(rect.origin);
            let end = item.map_to_window(rect.max());
            if end.x > start.x {
                return Some((start.x, end.x));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(span) = visit(&node, label) {
                return Some(span);
            }
            child = node.next_sibling();
        }
        None
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    visit(&root, label)
}

fn check_partial_metrics_at_compact_width(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let cmp = window.global::<Comparison>();
    cmp.set_state(CompareState::Ready);
    cmp.set_verdict_problem(false);
    cmp.set_verdict("Compatible 8-bit 4:2:0.".into());
    cmp.set_verdict_details(Rc::new(VecModel::from(Vec::<SharedString>::new())).into());
    window.global::<ComparePictures>().set_available(false);

    // 1. Partial metric state: ranking jump ("Go to Lowest Score") must NOT appear on partial
    // results.
    let metrics = window.global::<QualityMetrics>();
    metrics.set_status("Measurement stopped after 2 of 4 pairs.".into());
    metrics.set_partial(true);
    let partial_scope =
        "Partial result: 2 of 4 matched pairs measured (stopped before completion).";
    metrics.set_scope(partial_scope.into());
    metrics.set_can_measure(true);
    metrics.set_can_export(true);
    metrics.set_can_select_lowest(false);

    let lowest_hits = Rc::new(RefCell::new(0_usize));
    metrics.on_select_lowest({
        let hits = lowest_hits.clone();
        move || *hits.borrow_mut() += 1
    });

    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        find_control_x_span(window, "Go to Lowest Score").is_none(),
        "partial metric results must not present a ranking jump control"
    );
    assert!(
        find_control_x_span(window, partial_scope).is_some(),
        "partial metrics result must expose its partial coverage scope"
    );

    // 2. Complete result: "Go to Lowest Score" is within 460px and keyboard-reachable.
    metrics.set_partial(false);
    metrics.set_scope("Measured 4 of 4 matched pairs.".into());
    metrics.set_can_select_lowest(true);
    render_once(platform, window);
    let (x0, x1) = find_control_x_span(window, "Go to Lowest Score")
        .unwrap_or_else(|| unreachable!("expected the ranking jump of a complete result"));
    assert!(
        x0 >= 0.0 && x1 <= 460.0,
        "Go to Lowest Score clipped horizontally at 460px: [{x0}, {x1}]"
    );
    let mut reached_lowest = false;
    for _ in 0..48 {
        press(window, Key::Tab);
        render_once(platform, window);
        let before = *lowest_hits.borrow();
        press(window, Key::Return);
        if *lowest_hits.borrow() > before {
            reached_lowest = true;
            break;
        }
    }
    assert!(
        reached_lowest,
        "a complete result must keep Go to Lowest Score keyboard-reachable at 460px"
    );
    metrics.set_scope(SharedString::default());
    metrics.set_can_select_lowest(false);
}

fn check_ds01_016_metrics_table_keys_show_focus_ring(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let cmp = window.global::<Comparison>();
    cmp.set_state(CompareState::Ready);
    cmp.set_verdict_problem(false);
    cmp.set_verdict("Compatible 8-bit 4:2:0.".into());
    cmp.set_verdict_details(Rc::new(VecModel::from(Vec::<SharedString>::new())).into());
    window.global::<ComparePictures>().set_available(false);

    let metrics = window.global::<QualityMetrics>();
    metrics.set_status("Measured 3 of 3 pairs.".into());
    metrics.set_total(2);
    metrics.set_can_measure(true);
    metrics.set_can_export(true);
    metrics.set_frames(
        Rc::new(VecModel::from(vec![
            MetricFrame {
                a: "0".into(),
                b: "0".into(),
                y: "42.10".into(),
                u: "45.00".into(),
                v: "46.00".into(),
                all: "43.00".into(),
                mse: "4.01".into(),
                label: "Pair 0".into(),
            },
            MetricFrame {
                a: "1".into(),
                b: "1".into(),
                y: "41.80".into(),
                u: "44.50".into(),
                v: "45.50".into(),
                all: "42.70".into(),
                mse: "4.30".into(),
                label: "Pair 1".into(),
            },
        ]))
        .into(),
    );

    let steps = Rc::new(RefCell::new(Vec::<i32>::new()));
    metrics.on_move({
        let steps = steps.clone();
        move |dir| steps.borrow_mut().push(dir)
    });

    // Resize tall enough that MetricsSection table fits on screen without scrolling, then Tab to
    // locate the table's exact coordinates.
    window.window().set_size(PhysicalSize::new(1320, 1200));
    render_once(platform, window);
    let mut table_rect = None;
    for _ in 0..48 {
        press(window, Key::Tab);
        let r = ring_box(platform, window);
        let before = steps.borrow().len();
        press(window, Key::DownArrow);
        if steps.borrow().len() > before {
            table_rect = r;
            break;
        }
    }
    let rect = table_rect.unwrap_or_else(|| unreachable!("could not Tab to MetricsSection table"));
    let row_x = usize::midpoint(rect.0, rect.2);
    let row_y = rect.1 + 14;

    for (key, expected_step, name) in [
        (Key::PageDown, 2_i32, "PageDown"),
        (Key::PageUp, -2_i32, "PageUp"),
        (Key::Home, -i32::MAX, "Home"),
        (Key::End, i32::MAX, "End"),
    ] {
        // Pointer-focus the table: ring must be hidden.
        click(window, row_x, row_y);
        assert!(
            ring_box(platform, window).is_none(),
            "pointer click on MetricsSection table must hide FocusRing before {name}"
        );
        let before = steps.borrow().len();
        press(window, key);
        assert_eq!(
            steps.borrow().get(before).copied(),
            Some(expected_step),
            "{name} on MetricsSection table must emit QualityMetrics.move({expected_step})"
        );
        assert!(
            ring_box(platform, window).is_some(),
            "DS01-016: pressing {name} on pointer-focused MetricsSection table must show FocusRing"
        );
    }
}

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let (secs, nanos) = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or((0, 0), |d| (d.as_secs(), u64::from(d.subsec_nanos())));
        for _ in 0..64 {
            let seq = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
            let tag = secs.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ (nanos << 32)
                ^ (u64::from(pid) << 16)
                ^ seq;
            let dir = base.join(format!("studio-app-{name}-{tag:016x}"));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => unreachable!("cannot create scratch dir {}: {err}", dir.display()),
            }
        }
        unreachable!("failed to allocate unique scratch directory for {name}")
    }

    fn write_new(&self, filename: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(filename);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap_or_else(|e| unreachable!("cannot create {}: {e}", path.display()));
        file.write_all(bytes)
            .unwrap_or_else(|e| unreachable!("cannot write {}: {e}", path.display()));
        path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn engine_binary() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "build studio-engine first (`cargo build -p studio-engine`): missing {}",
        path.display()
    );
    path
}

fn settle_session(
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    deadline: Instant,
    ready: impl Fn(&Session) -> bool,
) {
    while !ready(session) {
        let left = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = rx
            .recv_timeout(left)
            .unwrap_or_else(|e| unreachable!("real engine did not settle Compare work: {e}"));
        let _ = session.deliver(route, delivery, Instant::now());
    }
}

fn render_compare_session(platform: &MinimalSoftwareWindow, window: &AppWindow, session: &Session) {
    studio_app::render(window, session.state(), Instant::now());
    studio_app::render_compare(window, session.compare());
    studio_app::render_first_difference(window, session);
    studio_app::render_metrics(window, session.compare(), session.metrics());
    studio_app::render_compare_pictures(window, session.compare_pictures());
    studio_app::render_compare_actions(window, session);
    render_once(platform, window);
}

fn pick_compare_pair(
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    deadline: Instant,
    a: PathBuf,
    b: PathBuf,
) {
    open_compare_pair(session, rx, deadline, a, b);
    settle_session(session, rx, deadline, |s| {
        pictures::view(s.compare_pictures()).stage == PictureStage::Picture
    });
}

fn open_compare_pair(
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    deadline: Instant,
    a: PathBuf,
    b: PathBuf,
) {
    for (side, path) in [(Side::A, a), (Side::B, b)] {
        let _ = session.compare_input(CompareInput::Pick(side), Instant::now());
        let generation = session.compare_dialog_generation();
        let _ = session.compare_picked_for(generation, Some(path));
    }
    settle_session(session, rx, deadline, |s| {
        !s.comparing() && matches!(s.compare().status(), CompareStatus::Ready(_))
    });
    let _ = session.compare_pictures_input(PictureInput::Resized {
        width: 960,
        height: 360,
        gap: 4,
    });
}

fn verify_exported_json_report(
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    deadline: Instant,
    scratch: &ScratchDir,
) {
    let report_path = scratch.0.join("compare-report.json");
    let _ = session.metrics_input(MetricInput::Export(MetricReportFormat::Json));
    let _ = session.metrics_export_picked(Some(&report_path));
    settle_session(session, rx, deadline, |s| s.metrics().notice().is_some());
    let notice = session
        .metrics()
        .notice()
        .unwrap_or_else(|| unreachable!("expected export confirmation notice"));
    assert!(
        notice.starts_with("The report was exported: compare-report.json"),
        "unexpected export notice: {notice}"
    );
    let text = fs::read_to_string(&report_path)
        .unwrap_or_else(|e| unreachable!("expected exported JSON report: {e}"));
    let report: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("invalid JSON report: {e}"));
    let meta = &report["metadata"];
    assert_eq!(meta["comparison"]["side_a"]["name"], "baseline-8bit.ivf");
    assert_eq!(meta["comparison"]["side_b"]["name"], "candidate-8bit.ivf");
    assert_eq!(meta["coverage"]["measured"], 4);
    assert_eq!(meta["metric"]["policy"]["peak"], 255);
    let frames = report["frames"]
        .as_array()
        .unwrap_or_else(|| unreachable!("expected frames array in exported report"));
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0]["y"]["sse"], 0);
    assert!(
        frames[2]["y"]["sse"].as_u64().unwrap_or(0) > 0,
        "output 2 must report non-zero Y SSE matching the changed-8bit fixture"
    );
}

fn check_real_incompatible_pair(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    deadline: Instant,
    a_path: PathBuf,
    b10_path: PathBuf,
) {
    let _ = session.compare_input(CompareInput::Close, Instant::now());
    render_compare_session(platform, window, session);
    pick_compare_pair(session, rx, deadline, a_path, b10_path);
    assert!(matches!(
        session.compare().status(),
        CompareStatus::Ready(cmp) if matches!(cmp.compatibility(), Compatibility::Refused { .. })
    ));
    assert!(!session.metrics().can_export());
    window.window().set_size(PhysicalSize::new(1320, 840));
    render_compare_session(platform, window, session);
    let buf = pixels(platform, window);
    assert!(
        count_color_in_band(&buf, 1320, 260, ERROR_SUBTLE) >= 400,
        "real incompatible 8-bit vs 10-bit pair must display error verdict above the fold"
    );
    let labels = collect_visible_accessible_labels(window);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("baseline-8bit.ivf") && l.contains("candidate-10bit.ivf")),
        "real incompatible pair must expose both file names above the fold"
    );
}

fn selectors(window: &AppWindow, session: &Session) -> [slint::ModelRc<SharedString>; 4] {
    studio_app::render_compare_pictures(window, session.compare_pictures());
    let global = window.global::<ComparePictures>();
    [
        global.get_mode_labels(),
        global.get_surface_labels(),
        global.get_zoom_labels(),
        global.get_gain_labels(),
    ]
}

fn check_pending_zoom(window: &AppWindow, session: &mut Session) {
    let _ = session.compare_pictures_input(PictureInput::Zoom(3));
    studio_app::render_compare_pictures(window, session.compare_pictures());
    let pending = window.global::<ComparePictures>();
    assert!(pending.get_has_first());
    assert_eq!(pending.get_message(), "");
}

fn check_real_engine_compare_journey(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let scratch = ScratchDir::new("compare-ui-real");
    let a_path = scratch.write_new("baseline-8bit.ivf", IVF_8BIT_A);
    let b_path = scratch.write_new("candidate-8bit.ivf", IVF_8BIT_B);
    let b10_path = scratch.write_new("candidate-10bit.ivf", IVF_10BIT_B);

    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut session = Session::new(AppState::default(), Ok(engine_binary()), post, None);
    let _ = session.dispatch(
        Intent::WorkspaceRequested(Workspace::Compare),
        Instant::now(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);

    pick_compare_pair(&mut session, &rx, deadline, a_path.clone(), b_path);
    assert!(matches!(
        session.compare().status(),
        CompareStatus::Ready(cmp) if matches!(cmp.compatibility(), Compatibility::Exact { .. })
    ));
    let initial = selectors(window, &session);
    let _ = session.compare_pictures_input(PictureInput::Seek(2));
    let _ = session.compare_pictures_input(PictureInput::Sample(Some(17), Some(9)));
    settle_session(&mut session, &rx, deadline, |s| {
        let v = pictures::view(s.compare_pictures());
        v.stage == PictureStage::Picture && v.message.is_empty() && !v.sample_copy.is_empty()
    });
    assert_eq!(
        initial,
        selectors(window, &session),
        "a seek must preserve selector models"
    );
    let baseline_sample = pictures::view(session.compare_pictures()).sample_lines;
    assert!(
        baseline_sample.iter().any(|line| !line.is_empty()),
        "expected non-empty native sample readout for compatible pair"
    );

    for (mode, expected_arr, expected_diff) in [
        (0_usize, PictureArrangement::One, false),
        (1, PictureArrangement::Two, false),
        (2, PictureArrangement::Wipe, false),
        (3, PictureArrangement::One, true),
    ] {
        let _ = session.compare_pictures_input(PictureInput::Mode(mode));
        settle_session(&mut session, &rx, deadline, |s| {
            let v = pictures::view(s.compare_pictures());
            v.stage == PictureStage::Picture
                && v.message.is_empty()
                && v.mode == mode
                && v.arrangement == expected_arr
                && v.difference == expected_diff
        });
    }
    let _ = session.compare_pictures_input(PictureInput::Signed(true));
    let _ = session.compare_pictures_input(PictureInput::Gain(2));
    settle_session(&mut session, &rx, deadline, |s| {
        pictures::view(s.compare_pictures()).current
    });
    check_pending_zoom(window, &mut session);
    let _ = session.compare_pictures_input(PictureInput::Sample(Some(17), Some(9)));
    settle_session(&mut session, &rx, deadline, |s| {
        let v = pictures::view(s.compare_pictures());
        v.stage == PictureStage::Picture
            && v.message.is_empty()
            && v.signed
            && v.gain == 2
            && v.zoom == 3
            && v.magnification >= 4
            && !v.sample_copy.is_empty()
    });
    assert_eq!(
        pictures::view(session.compare_pictures()).sample_lines,
        baseline_sample,
        "zoom and display amplification must never alter reported native sample values"
    );

    let _ = session.metrics_input(MetricInput::Measure);
    settle_session(&mut session, &rx, deadline, |s| s.metrics().can_export());
    render_compare_session(platform, window, &session);
    assert!(window.global::<QualityMetrics>().get_can_export());
    verify_exported_json_report(&mut session, &rx, deadline, &scratch);

    let _ = session.compare_input(CompareInput::Analyze(Side::A), Instant::now());
    assert_eq!(session.state().workspace(), Workspace::Analyze);
    let _ = session.dispatch(
        Intent::WorkspaceRequested(Workspace::Compare),
        Instant::now(),
    );
    assert!(matches!(
        session.compare().status(),
        CompareStatus::Ready(_)
    ));

    check_real_incompatible_pair(
        platform,
        window,
        &mut session,
        &rx,
        deadline,
        a_path,
        b10_path,
    );
    check_hdr_pair(platform, window, &mut session, &rx, &scratch);
    let _ = session.shutdown();
}

fn choose_y_plane(window: &AppWindow) -> PictureInput {
    use PictureInput::Surface;

    let selected = Rc::new(std::cell::Cell::new(None));
    studio_app::bind_compare_pictures(window, {
        let selected = selected.clone();
        move |input| {
            if let Surface(_) = input {
                selected.set(Some(input));
            }
        }
    });
    let inner = WindowInner::from_pub(window.window());
    assert!((0..120).any(|_| {
        press(window, Key::Tab);
        inner.focus_item.borrow().upgrade().is_some_and(|item| {
            item.accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some("Surface")
        })
    }));
    press(window, Key::DownArrow);
    let input = selected
        .take()
        .unwrap_or_else(|| unreachable!("No surface selection"));
    assert_eq!(input, Surface(1));
    input
}

fn check_diagnostic_pixels(view: &pictures::PicturesView, point: u32, gray: [u8; 2]) {
    for (pane, value) in view.panes.iter().zip(gray) {
        let pixels = pane
            .pixels
            .as_ref()
            .unwrap_or_else(|| unreachable!("Missing Y plane"));
        assert_eq!((pixels.width(), pixels.height()), (384, 384));
        let index = usize::try_from(point * pixels.width() + point)
            .unwrap_or_else(|_| unreachable!("Sample index is too large"));
        assert_eq!(
            pixels.as_slice()[index],
            Rgb8Pixel::new(value, value, value)
        );
    }
}

fn check_hdr_pair(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(Route, Delivery)>,
    scratch: &ScratchDir,
) {
    use PictureInput::{Mode, Sample, Surface};
    use slint::Model;

    let ui = window.global::<ComparePictures>();
    for (name, a, b, point, codes, gray) in [
        (
            "PQ",
            include_bytes!("../../../tests/fixtures/c20-comparison/pq-a.ivf").as_slice(),
            include_bytes!("../../../tests/fixtures/c20-comparison/pq-b.ivf").as_slice(),
            31,
            [64, 65],
            [16, 16],
        ),
        (
            "HLG",
            include_bytes!("../../../tests/fixtures/c20-comparison/hlg-a.ivf").as_slice(),
            include_bytes!("../../../tests/fixtures/c20-comparison/hlg-b.ivf").as_slice(),
            367,
            [941, 940],
            [235, 234],
        ),
    ] {
        let deadline = Instant::now() + Duration::from_secs(30);
        session.compare_input(CompareInput::Close, Instant::now());
        let a = scratch.write_new(&format!("{name}-a.ivf"), a);
        let b = scratch.write_new(&format!("{name}-b.ivf"), b);
        open_compare_pair(session, rx, deadline, a, b);
        session.compare_pictures_input(Mode(1));
        session.compare_pictures_input(Surface(0));
        settle_session(session, rx, deadline, |s| {
            pictures::view(s.compare_pictures()).stage == PictureStage::Unavailable
        });
        render_compare_session(platform, window, session);
        assert!(
            ui.get_spoken()
                .contains(&format!("RGB preview is unavailable for {name}"))
        );
        assert!(
            window
                .global::<Comparison>()
                .get_verdict_details()
                .iter()
                .any(|line| line.contains("10-bit PSNR peak is 1023"))
        );
        session.compare_pictures_input(choose_y_plane(window));
        session.compare_pictures_input(PictureInput::Resized {
            width: 960,
            height: 420,
            gap: 4,
        });
        session.compare_pictures_input(PictureInput::Zoom(1));
        session.compare_pictures_input(Sample(Some(point), Some(point)));
        for mode in [1, 3] {
            session.compare_pictures_input(Mode(mode));
            settle_session(session, rx, deadline, |s| {
                let v = pictures::view(s.compare_pictures());
                v.current && !v.sample_copy.is_empty()
            });
            render_compare_session(platform, window, session);
            let label = format!("{name} diagnostic");
            assert!(ui.get_first_label().contains(&label));
            assert!(ui.get_spoken().contains(&label));
            assert!(
                ui.get_notes()
                    .iter()
                    .any(|note| note.contains("HDR output and tone mapping are off"))
            );
            let view = pictures::view(session.compare_pictures());
            let [from, to] = codes;
            assert_eq!(
                view.sample_lines,
                [
                    format!("Y luma ({point}, {point})"),
                    format!("A = {from} (10 bits), output 1"),
                    format!("B = {to} (10 bits), output 1"),
                    format!("B − A = {:+}", to - from),
                ]
            );
            if mode == 1 {
                assert!(ui.get_second_label().contains(&label));
                check_diagnostic_pixels(&view, point, gray);
            }
        }
        session.metrics_input(MetricInput::Measure);
        settle_session(session, rx, deadline, |s| s.metrics().can_export());
        assert!(
            session
                .metrics()
                .saved()
                .is_some_and(|saved| saved.sse == [1, 0, 0])
        );
    }
}

fn find_semantic_control(window: &AppWindow, label: &str) -> Option<(f32, f32, f32, f32, String)> {
    fn visit(item: &ItemRc, label: &str) -> Option<(f32, f32, f32, f32, String)> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            let rect = item.geometry();
            let start = item.map_to_window(rect.origin);
            let end = item.map_to_window(rect.max());
            if end.x > start.x && end.y > start.y {
                let description = item
                    .accessible_string_property(AccessibleStringProperty::Description)
                    .map_or_else(String::new, |s| s.to_string());
                return Some((start.x, start.y, end.x, end.y, description));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, label) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    visit(&root, label)
}

fn assert_semantic_control_in_viewport(window: &AppWindow, label: &str, needs_description: bool) {
    let (x0, y0, x1, y1, description) = find_semantic_control(window, label).unwrap_or_else(|| {
        unreachable!("DS11 SemanticPanel control {label:?} must be visible at 460x540")
    });
    assert!(
        x0 >= 0.0 && x1 <= 460.0 && y0 >= 0.0 && y1 <= 540.0,
        "DS11 SemanticPanel control {label:?} clipped outside 460x540 viewport: x=[{x0}, {x1}] y=[{y0}, {y1}]"
    );
    if needs_description {
        assert!(
            !description.trim().is_empty(),
            "DS11 SemanticPanel control {label:?} must expose an accessible description"
        );
    }
}

fn check_ds11_compact_semantic_panel(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.set_workspace(WorkspaceView::Compare);
    let cmp = window.global::<Comparison>();
    // Reset CompareView scroll position to top and hide ComparePictures so SemanticPanel
    // sits directly inside the 460x540 viewport.
    cmp.set_state(CompareState::Empty);
    let _ = pixels(platform, window);
    cmp.set_state(CompareState::Ready);
    window.global::<ComparePictures>().set_available(false);
    let semantic = window.global::<Semantic>();
    semantic.set_scope_index(3);
    semantic.set_view(SemanticView {
        streams: true,
        available: true,
        running: false,
        matched: true,
        notice: "Matched output pair ready.".into(),
        context: "Output 1 · Coded 0 · 64×64".into(),
        title: "Block (0, 0) · 16×16".into(),
        detail: "Side A: DC_PRED · Side B: PAETH_PRED".into(),
        previous: true,
        next: true,
        locate: true,
        cells: true,
        has_a: true,
        has_b: true,
        region_x: 0.0,
        region_y: 0.0,
        region_width: 0.25,
        region_height: 0.25,
    });
    window.window().set_size(PhysicalSize::new(460, 540));
    let _ = pixels(platform, window);
    let _ = pixels(platform, window);

    for (label, needs_description) in [
        ("Evidence to compare", false),
        ("Sample only", true),
        ("Inspect", true),
        ("Previous", true),
        ("Next", true),
    ] {
        assert_semantic_control_in_viewport(window, label, needs_description);
    }

    // Scroll down inside CompareView to bring the 6-button destination row into the 540px viewport.
    let scroll = |dy: f32| {
        window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(230.0, 300.0),
                delta_x: 0.0,
                delta_y: dy,
            });
    };
    scroll(-260.0);
    let _ = pixels(platform, window);
    for label in [
        "Syntax A",
        "Picture A",
        "Syntax B",
        "Picture B",
        "Locate",
        "Cells",
    ] {
        assert_semantic_control_in_viewport(window, label, true);
    }

    // Scroll back to top and confirm non-regional header scope omits "Sample only" from layout.
    scroll(400.0);
    semantic.set_scope_index(0);
    let _ = pixels(platform, window);
    assert!(
        find_semantic_control(window, "Sample only").is_none(),
        "Sample only checkbox should be omitted when non-regional scope is selected"
    );
    assert_semantic_control_in_viewport(window, "Inspect", true);

    semantic.set_view(SemanticView::default());
    window.window().set_size(PhysicalSize::new(1320, 840));
    let _ = pixels(platform, window);
}

fn walk_all_geometries(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    required_labels: &[&str],
) {
    fn visit(item: &ItemRc, labels: &mut Vec<String>) {
        if item.is_root() {
            let _ = ensure_item_tree_instantiated(item.item_tree());
        }
        let _ = item.geometry();
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && !label.is_empty()
        {
            labels.push(label.to_string());
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            visit(&node, labels);
            child = node.next_sibling();
        }
    }
    let mut buf = [Rgb8Pixel::default(); 1];
    window.window().request_redraw();
    let _ = platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, 1);
    });
    let inner = WindowInner::from_pub(window.window());
    let mut labels = Vec::new();
    let root = ItemRc::new_root(inner.component());
    visit(&root, &mut labels);
    for popup in inner.active_popups().iter() {
        let popup_root = ItemRc::new_root(popup.component.clone());
        visit(&popup_root, &mut labels);
    }
    for expected in required_labels {
        assert!(
            labels.iter().any(|label| label == expected),
            "expected target subtree label {expected:?} during 0x0 geometry walk (found {} labels)",
            labels.len()
        );
    }
}

fn check_zero_size_initial_layout_no_recursion(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let cmp = window.global::<Comparison>();
    let pictures = window.global::<ComparePictures>();
    let semantic = window.global::<Semantic>();
    let metrics = window.global::<QualityMetrics>();

    // Real desktop winit windows evaluate layout at 0x0 before the OS dispatches
    // the initial map/resize event. Exercise Compare (ReferenceSetup + Ready with
    // ComparePairBanner, ComparePicturesPanel, SemanticPanel, MetricsSection) and
    // Analyze at 0x0 so wrapped Text inside FlexboxLayout cannot regress into a
    // Slint property recursion panic.
    window.window().set_size(PhysicalSize::new(0, 0));
    window.set_workspace(WorkspaceView::Compare);
    cmp.set_state(CompareState::Empty);
    cmp.set_reference_setup(true);
    walk_all_geometries(
        platform,
        window,
        &[
            "Reference file format",
            "Reference producer treatment of signaled film grain",
        ],
    );

    cmp.set_reference_setup(false);
    cmp.set_state(CompareState::Ready);
    cmp.set_alignment("4 aligned pairs by output order".into());
    cmp.set_verdict("Sample values cannot be compared.".into());
    cmp.set_verdict_problem(true);
    pictures.set_available(true);
    pictures.set_single(true);
    pictures.set_difference(false);
    semantic.set_scope_index(3);
    semantic.set_view(SemanticView {
        streams: true,
        available: true,
        matched: true,
        ..SemanticView::default()
    });
    metrics.set_total(1);
    metrics.set_frames(Rc::new(VecModel::from(vec![MetricFrame::default()])).into());
    walk_all_geometries(
        platform,
        window,
        &[
            "Alignment: 4 aligned pairs by output order",
            "Show side A",
            "Sample only",
            "Metric for the next measurement",
            "Measured pairs",
        ],
    );

    pictures.set_single(false);
    pictures.set_difference(true);
    walk_all_geometries(platform, window, &["Signed"]);

    window.set_workspace(WorkspaceView::Analyze);
    walk_all_geometries(platform, window, &["Analyze"]);

    // Restore clean defaults before subsequent tests.
    metrics.set_frames(Rc::new(VecModel::<MetricFrame>::default()).into());
    metrics.set_total(0);
    semantic.set_scope_index(0);
    semantic.set_view(SemanticView::default());
    pictures.set_difference(false);
    pictures.set_single(false);
    pictures.set_available(false);
    cmp.set_verdict(SharedString::new());
    cmp.set_verdict_problem(false);
    cmp.set_alignment(SharedString::new());
    cmp.set_state(CompareState::Empty);
    window.set_workspace(WorkspaceView::Encode);
}

fn click_zoom_actions(window: &AppWindow) {
    let pictures = window.global::<ComparePictures>();
    let zooms = Rc::new(RefCell::new(Vec::new()));
    pictures.on_choose_zoom({
        let zooms = zooms.clone();
        move |index| zooms.borrow_mut().push(index)
    });
    for label in ["Actual pixels (1:1)", "Fit"] {
        let item = find_visible_accessible_item(window, label)
            .unwrap_or_else(|| unreachable!("missing {label}"));
        let bounds = item.geometry();
        let pos = item.map_to_window(bounds.origin);
        click_logical(
            window,
            LogicalPosition::new(
                pos.x + bounds.size.width / 2.,
                pos.y + bounds.size.height / 2.,
            ),
        );
    }
    assert_eq!(*zooms.borrow(), [1, 0]);
}

fn check_ds2_compare_toolbar_ergonomics(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.set_workspace(WorkspaceView::Compare);
    let cmp = window.global::<Comparison>();
    let pictures = window.global::<ComparePictures>();
    cmp.set_state(CompareState::Ready);
    pictures.set_available(true);
    pictures.set_single(true);
    pictures.set_difference(false);
    pictures.set_shared(false);
    pictures.set_tool(0);
    pictures.set_zoom_labels(
        Rc::new(VecModel::from(vec![
            SharedString::from("Fit"),
            SharedString::from("1:1"),
            SharedString::from("2×"),
        ]))
        .into(),
    );
    pictures.set_zoom_index(0);

    let tool_choices = Rc::new(RefCell::new(Vec::<i32>::new()));
    pictures.on_choose_tool({
        let tool_choices = tool_choices.clone();
        move |idx| tool_choices.borrow_mut().push(idx)
    });

    window.window().set_size(PhysicalSize::new(1320, 840));
    render_once(platform, window);

    // Fit and actual pixels each have a direct action beside the scale selector.
    let labels = collect_visible_accessible_labels(window);
    assert_eq!(labels.iter().filter(|l| *l == "Fit").count(), 1);
    for expected in [
        "Viewer tool",
        "Select",
        "Pan",
        "−",
        "Zoom",
        "+",
        "Actual pixels (1:1)",
        "Focus Viewer",
        "Show side A",
        "Show side B",
    ] {
        assert!(
            labels.iter().any(|l| l == expected),
            "Compare toolbar must expose {expected:?}"
        );
    }

    // Disabled Viewer tool segmented radio must ignore clicks when shared == false.
    let pan = find_visible_accessible_item(window, "Pan")
        .unwrap_or_else(|| unreachable!("Pan radio option"));
    let bounds = pan.geometry();
    let origin = pan.map_to_window(bounds.origin);
    let position = LogicalPosition::new(
        origin.x + bounds.size.width / 2.0,
        origin.y + bounds.size.height / 2.0,
    );
    click_logical(window, position);
    assert!(
        tool_choices.borrow().is_empty(),
        "disabled Viewer tool must not emit choose_tool when shared == false"
    );

    // Enabled Viewer tool emits choose_tool(1) on click when shared == true.
    pictures.set_shared(true);
    render_once(platform, window);
    click_logical(window, position);
    assert_eq!(*tool_choices.borrow(), vec![1]);

    click_zoom_actions(window);

    // Compact 460x540 keeps both direct zoom actions within bounds.
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    for label in [
        "Zoom",
        "Fit",
        "Actual pixels (1:1)",
        "Focus Viewer",
        "Show side A",
        "Show side B",
    ] {
        let item = find_visible_accessible_item(window, label)
            .unwrap_or_else(|| unreachable!("compact Compare toolbar missing {label:?}"));
        let g = item.geometry();
        let pos = item.map_to_window(g.origin);
        assert!(
            pos.x >= 0.0 && pos.x + g.size.width <= 460.0,
            "compact Compare control {label:?} clipped horizontally: x={}..{}",
            pos.x,
            pos.x + g.size.width
        );
    }

    pictures.on_choose_tool(|_| {});
    pictures.set_shared(false);
    pictures.set_single(false);
    pictures.set_available(false);
    cmp.set_state(CompareState::Empty);
    window.set_workspace(WorkspaceView::Encode);
}

#[test]
fn ds10_compare_pair_banner_responsive_and_metrics_invariants() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Headless(platform.clone(), clipboard)))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    check_zero_size_initial_layout_no_recursion(&platform, &window);
    check_ds01_009_above_the_fold_pair_and_incompatibility(&platform, &window);
    check_ds01_010_narrow_layout_and_resize_focus_stability(&platform, &window);
    check_ds01_015_notice_inline_rendering(&platform, &window);
    check_ds01_016_metrics_table_keys_show_focus_ring(&platform, &window);
    check_partial_metrics_at_compact_width(&platform, &window);
    check_ds11_compact_semantic_panel(&platform, &window);
    check_ds2_compare_toolbar_ergonomics(&platform, &window);
    check_compare_drop_target_highlights(&platform, &window);
    check_compare_dropped_session_routing(&platform, &window);
    check_real_engine_compare_journey(&platform, &window);
}

const ACCENT_SUBTLE: Rgb8Pixel = Rgb8Pixel::new(0xEF, 0xEA, 0xFD);

fn item_pixel_bounds(window: &AppWindow, label: &str) -> Option<(usize, usize, usize, usize)> {
    fn visit(item: &ItemRc, label: &str) -> Option<(f32, f32, f32, f32)> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            let rect = item.geometry();
            let start = item.map_to_window(rect.origin);
            let end = item.map_to_window(rect.max());
            if end.x > start.x && end.y > start.y {
                return Some((start.x, start.y, end.x, end.y));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, label) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let (x0, y0, x1, y1) = visit(&root, label)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((
        x0.max(0.0).floor() as usize,
        y0.max(0.0).floor() as usize,
        x1.max(0.0).ceil() as usize,
        y1.max(0.0).ceil() as usize,
    ))
}

fn count_color_in_rect(
    buf: &[Rgb8Pixel],
    width: usize,
    rect: (usize, usize, usize, usize),
    color: Rgb8Pixel,
) -> usize {
    let mut hits = 0_usize;
    for y in rect.1..rect.3 {
        let row = y * width;
        if row + rect.2 > buf.len() {
            continue;
        }
        hits += buf[row + rect.0..row + rect.2]
            .iter()
            .filter(|&&px| px == color)
            .count();
    }
    hits
}

fn check_compare_drop_target_highlights(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    window.set_workspace(WorkspaceView::Compare);
    let cmp = window.global::<Comparison>();
    let empty_side = {
        let mut s = cmp.get_a();
        s.name = SharedString::default();
        s.lines = Rc::new(VecModel::<SharedString>::default()).into();
        s.exact = Rc::new(VecModel::<SharedString>::default()).into();
        s
    };
    cmp.set_state(CompareState::Empty);
    cmp.set_a(empty_side.clone());
    cmp.set_b(empty_side.clone());
    cmp.set_setup_locked(false);
    cmp.set_reference_setup(false);
    cmp.set_notice(SharedString::default());
    window.global::<ComparePictures>().set_available(false);
    window.set_file_drag_active(false);

    check_compare_empty_drop_highlights(platform, window, &cmp);
    check_compare_ready_drop_overlay(platform, window, &cmp);

    cmp.set_state(CompareState::Empty);
    cmp.set_a(empty_side.clone());
    cmp.set_b(empty_side);
    window.set_workspace(WorkspaceView::Encode);
}

fn check_compare_empty_drop_highlights(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    cmp: &Comparison<'_>,
) {
    // 1. Empty state, both sides unset -> file_drag_active highlights Side A only.
    let empty_idle = pixels(platform, window);
    assert!(
        find_visible_accessible_item(window, "Release to load into Side A or stage reference")
            .is_none()
    );
    assert!(
        find_visible_accessible_item(window, "Release to load AV2 stream into Side B").is_none()
    );

    window.set_file_drag_active(true);
    let empty_drag_a = pixels(platform, window);
    let left_rect = item_pixel_bounds(window, "Side A: ")
        .unwrap_or_else(|| unreachable!("expected Side A card in empty CompareView"));
    let right_rect = item_pixel_bounds(window, "Side B: ")
        .unwrap_or_else(|| unreachable!("expected Side B card in empty CompareView"));
    assert!(
        find_visible_accessible_item(window, "Release to load into Side A or stage reference")
            .is_some(),
        "empty Side A must display drop-target prompt when file_drag_active=true"
    );
    assert!(
        find_visible_accessible_item(window, "Release to load AV2 stream into Side B").is_none(),
        "Side B must not highlight while Side A is unset"
    );
    assert!(
        count_color_in_rect(&empty_drag_a, 1320, left_rect, ACCENT_SUBTLE) >= 500,
        "Side A card must paint Tokens.accent-subtle highlight during drag"
    );
    assert_eq!(
        count_color_in_rect(&empty_drag_a, 1320, right_rect, ACCENT_SUBTLE),
        0,
        "Side B card must not paint Tokens.accent-subtle while Side A is unset"
    );

    window.set_file_drag_active(false);
    let after_cancel = pixels(platform, window);
    assert_eq!(
        empty_idle, after_cancel,
        "clearing file_drag_active must hide CompareView drop highlight cleanly"
    );

    // 2. Empty state, Side A set and Side B unset -> file_drag_active highlights Side B only.
    let mut side_a = cmp.get_a();
    side_a.name = "baseline.ivf".into();
    cmp.set_a(side_a);
    let _ = pixels(platform, window);

    window.set_file_drag_active(true);
    let empty_drag_b = pixels(platform, window);
    let a_set_rect = item_pixel_bounds(window, "Side A: baseline.ivf")
        .unwrap_or_else(|| unreachable!("expected Side A card with baseline.ivf"));
    let b_set_rect = item_pixel_bounds(window, "Side B: ")
        .unwrap_or_else(|| unreachable!("expected Side B card"));
    assert!(
        find_visible_accessible_item(window, "Release to load AV2 stream into Side B").is_some(),
        "unset Side B must display drop-target prompt when Side A is already set"
    );
    assert!(
        find_visible_accessible_item(window, "Release to load into Side A or stage reference")
            .is_none(),
        "Side A must not highlight once Side A is already set"
    );
    assert_eq!(
        count_color_in_rect(&empty_drag_b, 1320, a_set_rect, ACCENT_SUBTLE),
        0,
        "Side A card must not paint Tokens.accent-subtle when Side B is the active drop target"
    );
    assert!(
        count_color_in_rect(&empty_drag_b, 1320, b_set_rect, ACCENT_SUBTLE) >= 500,
        "Side B card must paint Tokens.accent-subtle when Side A is set and Side B is unset"
    );

    // Modal overlay suppresses drop-target highlight even while file_drag_active is true.
    window.invoke_show_sheet();
    render_once(platform, window);
    assert!(
        find_visible_accessible_item(window, "Release to load AV2 stream into Side B").is_none(),
        "modal_open must suppress CompareView drop-target feedback"
    );
    window.invoke_close_sheet();
    window.set_file_drag_active(false);
}

fn check_compare_ready_drop_overlay(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    cmp: &Comparison<'_>,
) {
    let mut side_b = cmp.get_b();
    side_b.name = "candidate.ivf".into();
    cmp.set_b(side_b);
    cmp.set_state(CompareState::Ready);
    cmp.set_drop_targets_side_a(false);
    let ready_idle = pixels(platform, window);
    assert!(
        find_visible_accessible_item(window, "Release to load Compare Side B or stage reference")
            .is_none()
    );

    window.set_file_drag_active(true);
    let ready_drag = pixels(platform, window);
    assert_ne!(ready_idle, ready_drag);
    assert!(
        find_visible_accessible_item(window, "Release to load Compare Side B or stage reference")
            .is_some(),
        "Ready CompareView must render Side B drop overlay when drop_targets_side_a=false"
    );
    assert!(
        find_visible_accessible_item(window, "Compare is running — stop pass before dropping")
            .is_none()
    );

    cmp.set_drop_targets_side_a(true);
    render_once(platform, window);
    assert!(
        find_visible_accessible_item(window, "Release to load Compare Side A or stage reference")
            .is_some(),
        "Ready CompareView must render Side A drop overlay when drop_targets_side_a=true"
    );
    assert!(
        find_visible_accessible_item(window, "Release to load Compare Side B or stage reference")
            .is_none()
    );
    cmp.set_drop_targets_side_a(false);

    cmp.set_setup_locked(true);
    render_once(platform, window);
    assert!(
        find_visible_accessible_item(window, "Compare is running — stop pass before dropping")
            .is_some(),
        "setup_locked must show locked drop overlay in CompareView"
    );

    cmp.set_setup_locked(false);
    cmp.set_state(CompareState::Reading);
    render_once(platform, window);
    assert!(
        find_visible_accessible_item(window, "Compare is running — stop pass before dropping")
            .is_some(),
        "CompareState::Reading must show locked drop overlay in CompareView"
    );

    cmp.set_state(CompareState::Ready);
    window.set_file_drag_active(false);
    let ready_restored = pixels(platform, window);
    assert_eq!(
        ready_idle, ready_restored,
        "Ready CompareView must hide drop overlay completely when file_drag_active=false"
    );

    // Comparison.drop-notice must remain visible in CompareView even when Focus Viewer is active.
    let pics = window.global::<ComparePictures>();
    let prev_avail = pics.get_available();
    let prev_focus_avail = pics.get_focus_viewer_available();
    let prev_focus = pics.get_focus_viewer();
    let prev_drop_notice = cmp.get_drop_notice();
    let prev_drop_problem = cmp.get_drop_notice_problem();

    pics.set_available(true);
    pics.set_focus_viewer_available(true);
    pics.set_focus_viewer(true);
    cmp.set_drop_notice("Dropped stream loaded into Side B.".into());
    cmp.set_drop_notice_problem(false);
    render_once(platform, window);
    assert!(
        find_visible_accessible_item(window, "Close Comparison").is_none(),
        "focus-active=true must hide secondary Compare chrome outside Focus Viewer"
    );
    assert!(
        find_visible_accessible_item(window, "Dropped stream loaded into Side B.").is_some(),
        "Comparison.drop-notice must remain visible in CompareView when focus-active=true"
    );

    cmp.set_drop_notice(prev_drop_notice);
    cmp.set_drop_notice_problem(prev_drop_problem);
    pics.set_focus_viewer(prev_focus);
    pics.set_focus_viewer_available(prev_focus_avail);
    pics.set_available(prev_avail);
    cmp.set_drop_targets_side_a(true);
}

fn check_compare_dropped_session_routing(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let scratch = ScratchDir::new("compare-dropped-ui");
    let a_path = scratch.write_new("drop-a.ivf", IVF_8BIT_A);
    let b_path = scratch.write_new("drop-b.ivf", IVF_8BIT_B);
    let unsupported = scratch.write_new("ignore.mp4", b"not-av2");
    let ref_y4m = scratch.write_new(
        "ref.y4m",
        b"YUV4MPEG2 W16 H16 F25:1 Ip A1:1 C420jpeg\nFRAME\n",
    );

    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut session = Session::new(AppState::default(), Ok(engine_binary()), post, None);
    let _ = session.dispatch(
        Intent::WorkspaceRequested(Workspace::Compare),
        Instant::now(),
    );
    window.window().set_size(PhysicalSize::new(1320, 840));
    render_compare_session(platform, window, &session);

    // 1. Unsupported extension declines cleanly without routing to Encode.
    let outcome = session.compare_dropped(unsupported, Instant::now());
    assert!(outcome.compare);
    assert_eq!(session.state().workspace(), Workspace::Compare);
    assert!(
        session.state().items().is_empty(),
        "Compare drops must never queue into Encode"
    );
    assert_eq!(
        session.compare().drop_notice(),
        Some((
            "Unsupported file for Compare. Drop an AV2 stream (.ivf, .obu) or reference (.y4m, .yuv, .raw).",
            true,
        ))
    );
    assert_eq!(session.compare().notice(), None);
    render_compare_session(platform, window, &session);
    assert!(
        find_visible_accessible_item(
            window,
            "Unsupported file for Compare. Drop an AV2 stream (.ivf, .obu) or reference (.y4m, .yuv, .raw)."
        )
        .is_some()
    );

    // 2. First AV2 stream loads Side A, second loads Side B and settles in Ready.
    let outcome = session.compare_dropped(a_path.clone(), Instant::now());
    assert!(outcome.compare);
    assert_eq!(session.state().items(), []);
    let outcome = session.compare_dropped(b_path, Instant::now());
    assert!(outcome.compare);
    assert_eq!(session.state().items(), []);
    let deadline = Instant::now() + Duration::from_secs(30);
    settle_session(&mut session, &rx, deadline, |s| {
        !s.comparing() && matches!(s.compare().status(), CompareStatus::Ready(_))
    });
    render_compare_session(platform, window, &session);
    let labels = collect_visible_accessible_labels(window);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("drop-a.ivf") && l.contains("drop-b.ivf")),
        "ComparePairBanner must display dropped pair names, got: {labels:?}"
    );

    // 3. Reference media opens ReferenceSetup without guessing GrainPolicy or touching Encode.
    let outcome = session.compare_dropped(ref_y4m, Instant::now());
    assert!(outcome.compare);
    assert!(session.compare().reference_draft().is_some());
    assert_eq!(session.state().items(), []);
    render_compare_session(platform, window, &session);
    assert!(window.global::<Comparison>().get_reference_setup());
    let _ = session.compare_input(CompareInput::CancelReference, Instant::now());

    // 4. Dropping while an active compare pass is in flight declines cleanly and preserves pair.
    let _ = session.compare_dropped(a_path.clone(), Instant::now());
    assert!(
        session.compare().busy(),
        "dropping Side B on Ready pair must start an active ReplaceB pass"
    );
    let busy_outcome = session.compare_dropped(a_path, Instant::now());
    assert!(busy_outcome.compare);
    assert_eq!(
        session.compare().drop_notice(),
        Some((
            "Stop the active compare pass before dropping a new file.",
            true
        ))
    );
    assert_eq!(session.compare().notice(), None);
    assert_eq!(session.state().items(), []);

    let _ = session.compare_input(CompareInput::Stop, Instant::now());
    settle_session(&mut session, &rx, deadline, |s| !s.comparing());
    let _ = session.shutdown();
}
