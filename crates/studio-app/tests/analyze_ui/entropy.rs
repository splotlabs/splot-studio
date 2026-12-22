// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c11-state-trace. The engine fixture notes identify the independent AVM reads.
use super::*;
use slint::Model;
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, WindowInner};

mod divergence;

const ADAPTIVE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-segment-cdf-inheritance-96x96-q140.ivf"
);

fn open(viewer: &mut Viewer<'_>, scratch: &ScratchDir, bytes: &[u8], mode: i32) {
    viewer
        .session
        .block_overlay_input(BlockOverlayInput::Mode(0));
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join(format!("entropy-{}.ivf", bytes.len()));
    fs::write(&path, bytes).unwrap_or_else(|error| unreachable!("{error}"));
    viewer.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(320, 256),
        thumb: PictureBox::clamped(64, 36),
    });
    viewer
        .session
        .analysis_input(AnalysisInput::Open(vec![path]));
    settle_session(
        &mut viewer.session,
        &viewer.rx,
        Instant::now() + Duration::from_secs(30),
        |s| !s.analysis().waiting() && s.preview().view().viewer.can_sample,
    );
    viewer
        .session
        .block_overlay_input(BlockOverlayInput::Mode(mode));
    viewer.settle();
    pick(viewer, 2);
    viewer.window.global::<EntropyView>().invoke_read();
    viewer.settle();
}

fn pick(viewer: &mut Viewer<'_>, x: i32) {
    viewer.session.block_overlay_input(BlockOverlayInput::Pick {
        x,
        y: 2,
        width: 100,
        height: 100,
    });
    viewer
        .session
        .analysis_input(AnalysisInput::EvidenceView(7));
    viewer.settle();
}

fn state(view: &EntropyView<'_>, pairs: &[(i64, i64)]) {
    let rows = view.get_transition();
    assert!(
        rows.row_count() >= pairs.len(),
        "{} {}",
        view.get_scope(),
        view.get_status()
    );
    for (row, (before, after)) in rows.iter().zip(pairs) {
        assert_eq!(row.before, before.to_string(), "{}", row.label);
        assert_eq!(row.after, after.to_string(), "{}", row.label);
    }
}

pub(super) fn inspect(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) {
    let window = viewer.window;
    let ui = window.global::<EntropyView>();
    open(viewer, scratch, ADAPTIVE, 1);
    assert!(
        ui.get_scope()
            .contains("Tile 0. Luma tree. Coding block (0, 0) 8×8."),
        "{}",
        ui.get_scope()
    );
    assert!(ui.get_provenance().contains("Schema 2."));
    assert!(ui.get_provenance().contains("Coded OBU at byte 83."));
    render_session_window(platform, window, &viewer.session);
    focus_control(platform, window, "Captured entropy symbols");
    press(window, Key::Home);
    for _ in 0..6 {
        press(window, Key::DownArrow);
    }
    viewer.settle();
    assert_eq!(ui.get_selected(), 6);
    // Wait for the outer inspector to scroll to the focused table.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        slint::platform::update_timers_and_animations();
        render_once(platform, window);
        if !window.window().has_active_animations() {
            break;
        }
        assert!(Instant::now() < deadline, "The inspector is still moving");
        std::thread::sleep(Duration::from_millis(10));
    }
    let symbol = ui
        .get_rows()
        .row_data(6)
        .unwrap_or_else(|| unreachable!("symbol 6"));
    accessibility::assert_visible_symbol(window, &symbol.accessible);
    assert!(ui.get_detail().contains("symbol 6. Syntax all_zero."));
    assert!(ui.get_detail().contains("Y transform (0, 0) 8×8"));
    assert!(ui.get_detail().contains("Shift 0 bits."));
    let updated = [
        (58416, 56256),
        (45211, 43051),
        (2884, 2884),
        (36, 36),
        (31530, 31684),
        (0, 1),
        (30, 30),
    ];
    state(&ui, &updated);
    let copied = ui.get_copied_symbol();
    assert!(copied.contains("Tile payload bytes\t365\n"));
    let accounting = ui.get_accounting();
    assert!(ui.invoke_capture_text().contains(accounting.as_str()));
    assert!(accounting.contains("estimated bits from 35 of 35"));
    assert!(!accounting.starts_with("2920.000000 estimated bits"));
    assert!(copied.contains("Literal span\tUnavailable\n"));
    assert!(copied.contains("\t58416\t56256\t45211\t43051\t2884\t2884\t36\t36\t[31530]\t[31684]\t0\t1\t30\t30\ttrue\n"), "{copied}");
    keyboard_details(platform, window);
    divergence::adaptive(platform, viewer, scratch).unwrap_or_else(|error| unreachable!("{error}"));
    ui.invoke_search("all_zero".into());
    viewer.settle();
    assert_eq!(ui.get_copied_symbol(), copied);
    ui.invoke_read_transform();
    viewer.settle();
    assert!(ui.get_scope().contains("Y transform (0, 0) 8×8"));
    assert!(ui.get_detail().contains("symbol 0."));
    state(&ui, &updated);
    ui.invoke_read_block();
    viewer.settle();
    assert!(!ui.get_scope().contains(" transform"));
    ui.invoke_filter(3);
    ui.invoke_search("all_zero".into());
    viewer.settle();
    assert_eq!(ui.get_transition().row_count(), 0);
    assert!(ui.get_copied_symbol().is_empty());

    reset_and_padding(viewer, scratch);
}

fn reset_and_padding(viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<EntropyView>();
    open(viewer, scratch, EIGHT, 2);
    state(
        &ui,
        &[
            (59488, 59376),
            (48833, 48721),
            (18, 18),
            (22, 22),
            (32683, 32683),
        ],
    );
    ui.invoke_pick(6);
    viewer.settle();
    assert!(ui.get_detail().contains("Unary symbol 10."));
    assert!(
        ui.get_copied_symbol()
            .contains("\tUnary\t2\t3.000000\t3\tN/A\tN/A\t")
    );
    assert_eq!(ui.get_transition().row_count(), 4);
    state(&ui, &[(45744, 45744), (36911, 20831), (0, -3), (40, 40)]);
    ui.invoke_read();
    let (route, late) = viewer.hold_list();
    pick(viewer, 52);
    // The late answer is dropped. The new block is read without a click.
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_scope().contains("Tile 1."));
    state(
        &ui,
        &[
            (52432, 52336),
            (16693, 16597),
            (56, 56),
            (24, 24),
            (32683, 32683),
        ],
    );

    divergence::save_across_tiles(viewer, scratch).unwrap_or_else(|error| unreachable!("{error}"));
    open(viewer, scratch, TEN, 2);
    state(
        &ui,
        &[
            (45888, 55808),
            (45016, 2),
            (61102, 61096),
            (146, 152),
            (604, 604),
        ],
    );
    assert!(ui.get_detail().contains("Shift 6 bits."));
    assert!(ui.get_detail().contains("kept the CDF unchanged"));
    assert!(ui.get_rows().row_count() > 96 && !ui.get_can_read_next());
    // The bars name the largest elements first and what is left last.
    let bars: Vec<_> = ui.get_shares().iter().map(|share| share.label).collect();
    assert_eq!(
        bars.iter().position(|label| label == "Everything else"),
        Some(5),
        "{bars:?}"
    );
    assert_eq!(bars.len(), 6);
    divergence::ten_bit(viewer, scratch).unwrap_or_else(|error| unreachable!("{error}"));
}

fn keyboard_details(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window.window().set_size(PhysicalSize::new(1520, 1200));
    render_once(platform, window);
    let inner = WindowInner::from_pub(window.window());
    let panel = (0..24)
        .find_map(|_| {
            press(window, Key::Tab);
            slint::platform::update_timers_and_animations();
            let item = inner.focus_item.borrow().upgrade()?;
            (item.accessible_role() == AccessibleRole::Groupbox
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some("Entropy operation state"))
            .then_some(item)
        })
        .unwrap_or_else(|| unreachable!("Tab did not reach the entropy state."));
    let top = || panel.map_to_window(panel.geometry().origin).y;
    press(window, Key::Home);
    render_once(platform, window);
    let start = top();
    assert!(
        accessibility::find_accessible_item(&panel, &|_, name| name
            == "CDF Q15 [0]. Before 31530. After 31684.")
        .is_some()
    );
    press(window, Key::PageDown);
    render_once(platform, window);
    assert!(top() < start);
    press(window, Key::Home);
    render_once(platform, window);
    assert!((top() - start).abs() < 1.);
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.window().set_size(PhysicalSize::new(1320, 840));
}
