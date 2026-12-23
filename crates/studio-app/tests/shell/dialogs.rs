// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

pub(super) fn update_controls_use_the_keyboard(window: &AppWindow) {
    window.set_advanced_open(true);
    assert!(window.get_update_draft_open());
    window.set_advanced_open(false);
    assert!(!window.get_update_draft_open());

    let events = Rc::new(RefCell::new(Vec::new()));
    window.on_automatic_updates_changed({
        let events = events.clone();
        move |enabled| {
            events
                .borrow_mut()
                .push(if enabled { "automatic" } else { "manual" });
        }
    });
    let listen = |event| {
        let events = events.clone();
        move || events.borrow_mut().push(event)
    };
    window.on_check_updates(listen("check"));
    window.on_update_notes_failed(listen("notes"));
    window.on_defer_update(listen("defer"));
    window.on_restart_for_update(listen("restart"));
    window.set_update_available(true);
    window.set_update_check_enabled(true);
    window.set_update_notes_url(
        "https://github.com/splotlabs/splot-studio/releases/tag/v1.2.3".into(),
    );
    window.set_update_defer_enabled(true);
    window.set_update_restart_enabled(true);
    window.set_automatic_updates(true);
    window.invoke_show_updates();

    // The popup gives Close the initial focus. Move through its controls.
    for _ in 0..5 {
        press(window, Key::Backtab);
        press(window, Key::Return);
    }
    assert_eq!(
        &*events.borrow(),
        &["defer", "restart", "notes", "check", "manual"]
    );
    events.borrow_mut().clear();
    press(window, Key::Escape);
    window.set_update_restart_enabled(false);
    window.invoke_show_updates();
    press(window, Key::Backtab);
    press(window, Key::Backtab);
    press(window, Key::Return);
    assert_eq!(&*events.borrow(), &["notes"]);
    press(window, Key::Escape);
}

pub(super) fn modal_mutual_exclusion_scrim_blocking_and_update_guard(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    let workspace_clicks = Rc::new(Cell::new(0_usize));
    window.on_workspace_chosen({
        let n = workspace_clicks.clone();
        move |_| n.set(n.get() + 1)
    });
    let sheet_declined = Rc::new(Cell::new(0_usize));
    window.on_omissions_declined({
        let n = sheet_declined.clone();
        move || n.set(n.get() + 1)
    });
    let validation_cancelled = Rc::new(Cell::new(0_usize));
    window.on_validation_cancel({
        let n = validation_cancelled.clone();
        move || n.set(n.get() + 1)
    });

    // DS01-001: Opening a modal sets modal_open and update_draft_open, and
    // programmatic About / Updates / Investigation / Jobs calls cannot replace it.
    window.invoke_show_sheet();
    assert!(window.get_modal_open());
    assert!(window.get_update_draft_open());
    let sheet_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_investigation();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        sheet_frame,
        "non-modal popups must never replace an active confirmation sheet"
    );
    assert!(window.get_sheet_open() && window.get_modal_open());
    press(window, Key::Escape);
    assert_eq!(
        sheet_declined.get(),
        1,
        "sheet must still receive Escape after blocked popup attempts"
    );
    window.invoke_close_sheet();
    assert!(!window.get_modal_open());

    // ValidationSetup also blocks About / Updates / Investigation / Jobs.
    window.invoke_show_validation_setup();
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let val_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_investigation();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        val_frame,
        "non-modal popups must never replace an active ValidationSetup modal"
    );
    press(window, Key::Escape);
    assert_eq!(validation_cancelled.get(), 1);
    window.invoke_close_validation_setup();
    assert!(!window.get_modal_open());

    assert_modal_scrim_blocks_workspace_switch(platform, window, &workspace_clicks);
}

fn assert_modal_scrim_blocks_workspace_switch(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    workspace_clicks: &Rc<Cell<usize>>,
) {
    // DS01-005: Experiment and Decisions set update_draft_open and cover the top
    // chrome bar with a full-window ModalScrim that blocks workspace clicks.
    window.global::<studio_app::Experiment>().set_shown(true);
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let exp_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_jobs();
    window.invoke_show_investigation();
    assert_eq!(
        animate(platform, window),
        exp_frame,
        "About/Updates/Jobs/Investigation must not replace open Experiment modal"
    );
    click_at(window, 240.0, 22.0);
    click_at(window, 330.0, 22.0);
    assert_eq!(
        workspace_clicks.get(),
        0,
        "ModalScrim over Experiment must block clicks on top WorkspaceSwitch"
    );
    window.global::<studio_app::Experiment>().set_shown(false);
    assert!(!window.get_modal_open());

    window
        .global::<studio_app::EncoderDecisions>()
        .set_shown(true);
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let dec_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        dec_frame,
        "About/Updates/Jobs must not replace open Decisions modal"
    );
    click_at(window, 240.0, 22.0);
    click_at(window, 330.0, 22.0);
    assert_eq!(
        workspace_clicks.get(),
        0,
        "ModalScrim over Decisions must block clicks on top WorkspaceSwitch"
    );
    window
        .global::<studio_app::EncoderDecisions>()
        .set_shown(false);
    assert!(!window.get_modal_open());
}

pub(super) fn setup_dialogs_safe_cancel_focus_and_confirm_first_parity(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let val_cancel = Rc::new(Cell::new(0_usize));
    let val_choose = Rc::new(Cell::new(0_usize));
    window.on_validation_cancel({
        let n = val_cancel.clone();
        move || n.set(n.get() + 1)
    });
    window.on_validation_choose_files({
        let n = val_choose.clone();
        move || n.set(n.get() + 1)
    });

    let export = window.global::<studio_app::DecodeExport>();
    let exp_cancel = Rc::new(Cell::new(0_usize));
    let exp_choose = Rc::new(Cell::new(0_usize));
    export.on_cancel({
        let n = exp_cancel.clone();
        move || n.set(n.get() + 1)
    });
    export.on_choose_destination({
        let n = exp_choose.clone();
        move |_| n.set(n.get() + 1)
    });
    export.set_purpose(studio_app::ExportPurpose::Frame);
    export.set_frame_details("Frame 1 · 1920x1080 · 10-bit 4:2:0".into());
    export.set_selected_count(1);
    export.set_busy(false);
    export.set_checking(false);

    let saved_confirm_first = window.get_confirm_first();
    for confirm_first in [false, true] {
        window.set_confirm_first(confirm_first);

        // ValidationSetup: Cancel owns safe initial focus; Tab reaches Choose Files…
        // under both macOS/Linux (confirm_first=false) and Windows (confirm_first=true).
        val_cancel.set(0);
        val_choose.set(0);
        window.set_validation_busy(false);
        window.invoke_show_validation_setup();
        press(window, Key::Return);
        press(window, " ");
        press(window, Key::Escape);
        assert_eq!(
            (val_cancel.get(), val_choose.get()),
            (3, 0),
            "ValidationSetup must default to Cancel (confirm_first={confirm_first})"
        );
        press(window, Key::Tab);
        press(window, Key::Return);
        assert_eq!(
            (val_cancel.get(), val_choose.get()),
            (3, 1),
            "ValidationSetup Tab+Enter must reach Choose Files… (confirm_first={confirm_first})"
        );
        window.invoke_close_validation_setup();
        window.set_validation_buffer(false);
        window.invoke_show_validation_setup();
        animate(platform, window);
        assert!(!window.get_validation_buffer());
        // From Cancel, tab through Choose Files and the strict policy.
        for _ in 0..3 {
            press(window, Key::Tab);
        }
        press(window, " ");
        assert!(window.get_validation_buffer());
        animate(platform, window);
        let (x, y, right, bottom) = find_item_rect(
            window,
            "Check the coded-data buffer",
            true,
            Some(AccessibleRole::Checkbox),
        )
        .unwrap_or_else(|| unreachable!("missing checked buffer control"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert!(!window.get_validation_buffer());
        window.invoke_close_validation_setup();

        // ExportSetup: Cancel owns safe initial focus; Tab reaches Choose Destination…
        // under both macOS/Linux and Windows button orderings.
        exp_cancel.set(0);
        exp_choose.set(0);
        window.invoke_show_export_setup();
        press(window, Key::Return);
        press(window, " ");
        press(window, Key::Escape);
        assert_eq!(
            (exp_cancel.get(), exp_choose.get()),
            (3, 0),
            "ExportSetup must default to Cancel (confirm_first={confirm_first})"
        );
        press(window, Key::Tab);
        press(window, Key::Return);
        assert_eq!(
            (exp_cancel.get(), exp_choose.get()),
            (3, 1),
            "ExportSetup Tab+Enter must reach Choose Destination… (confirm_first={confirm_first})"
        );
        window.invoke_close_export_setup();
    }
    window.set_confirm_first(saved_confirm_first);
    benchmark_stage_keys(platform, window);
}

fn benchmark_stage_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let export = window.global::<studio_app::DecodeExport>();
    let measured = Rc::new(Cell::new(None));
    let choice = measured.clone();
    export.on_choose_destination(move |form| choice.set(Some(form.measure_stages)));
    export.set_purpose(studio_app::ExportPurpose::Benchmark);
    window.invoke_show_export_setup();
    animate(platform, window);
    let (x, y, right, bottom) = find_item_rect(
        window,
        "Measure decoder stages",
        true,
        Some(AccessibleRole::Checkbox),
    )
    .unwrap_or_else(|| unreachable!("Missing decoder stage control"));
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(measured.get(), Some(false));
    for _ in 0..3 {
        press(window, Key::Backtab);
    }
    press(window, " ");
    for _ in 0..3 {
        press(window, Key::Tab);
    }
    press(window, Key::Return);
    assert_eq!(
        measured.get(),
        Some(true),
        "stage control at {x},{y} to {right},{bottom}"
    );
    window.invoke_close_export_setup();
}

fn ready_encode_state(now: Instant, omissions: Omissions) -> AppState {
    let mut state = AppState::default();
    state.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: Some(MediaTool {
                version: "8.0".into(),
                origin: MediaToolOrigin::System,
            }),
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    let mut source_facts = facts();
    source_facts.omissions = omissions;
    let mut effects = state
        .apply(
            Intent::FilesOpened(vec![PathBuf::from("/media/clip.mp4")]),
            now,
        )
        .effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request } => Intent::ProbeAnswered {
                id: request.id,
                result: Ok(source_facts.clone()),
            },
            Effect::CheckDestinations { id, check } => Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            _ => continue,
        };
        effects.extend(state.apply(answer, now).effects);
    }
    state
}

fn wire_encode_sheet_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    pending_check: &Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>>,
    encode_hits: &Rc<Cell<usize>>,
    now: Instant,
) {
    window.on_encode_requested({
        let weak = window.as_weak();
        let hits = encode_hits.clone();
        let state = state.clone();
        let pending_check = pending_check.clone();
        move || {
            hits.set(hits.get() + 1);
            let mut s = state.borrow_mut();
            for effect in s.apply(Intent::ConvertRequested, now).effects {
                if let Effect::CheckDestinations { id, check } = effect {
                    *pending_check.borrow_mut() = Some((id, check));
                }
            }
            if let Some(w) = weak.upgrade() {
                studio_app::render(&w, &s, now);
            }
        }
    });
    window.on_omissions_declined({
        let weak = window.as_weak();
        let state = state.clone();
        move || {
            let mut s = state.borrow_mut();
            s.apply(Intent::OmissionsDeclined, now);
            if let Some(w) = weak.upgrade() {
                studio_app::render(&w, &s, now);
            }
        }
    });
}

pub(super) fn modal_invokers_restore_focus_across_invocation_paths(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    // Path 1: Encode Convert CTA -> async destination check -> video-only sheet
    // -> Escape restores focus + ring to Convert CTA.
    let now = Instant::now();
    let state = Rc::new(RefCell::new(ready_encode_state(
        now,
        Omissions {
            audio: 1,
            ..Omissions::default()
        },
    )));
    studio_app::render(window, &state.borrow(), now);

    let encode_hits = Rc::new(Cell::new(0_usize));
    let pending_check: Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>> =
        Rc::new(RefCell::new(None));
    wire_encode_sheet_callbacks(window, &state, &pending_check, &encode_hits, now);

    // Tab until Return invokes Encode Convert CTA (which enters async destination check).
    let mut convert_ring = None;
    for _ in 0..40 {
        press(window, Key::Tab);
        let ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
        press(window, Key::Return);
        if encode_hits.get() > 0 {
            convert_ring = ring;
            break;
        }
    }
    let convert_ring =
        convert_ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach Encode Convert CTA"));
    assert_eq!(encode_hits.get(), 1);
    assert!(
        !window.get_sheet_open() && state.borrow().convert_waits(),
        "Convert callback must return while awaiting async destination check"
    );

    // Complete the delayed destination check; the omissions sheet opens asynchronously.
    let (id, check) = pending_check
        .borrow_mut()
        .take()
        .unwrap_or_else(|| unreachable!("ConvertRequested must emit CheckDestinations"));
    {
        let mut s = state.borrow_mut();
        s.apply(
            Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            now,
        );
        studio_app::render(window, &s, now);
    }
    assert!(
        window.get_sheet_open(),
        "delayed destination check must open the omissions confirmation sheet"
    );
    press(window, Key::Escape);
    assert!(!window.get_sheet_open());
    assert_eq!(
        spot(platform, window, RING),
        convert_ring,
        "Escape from delayed async sheet must restore FocusRing directly to Encode Convert CTA"
    );

    assert_non_sheet_convert_clears_cta_invoker(
        platform,
        window,
        &state,
        &pending_check,
        &encode_hits,
        convert_ring,
        now,
    );
    assert_analyze_modal_invokers_restore_focus(platform, window, &mut state.borrow_mut(), now);

    // Restore idle Encode workspace for downstream checks (so no indeterminate
    // running progress bar animation remains active).
    *state.borrow_mut() = AppState::default();
    workspace(&mut state.borrow_mut(), Workspace::Encode);
    studio_app::render(window, &state.borrow(), now);
}

fn assert_non_sheet_convert_clears_cta_invoker(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    pending_check: &Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>>,
    encode_hits: &Cell<usize>,
    convert_ring: (usize, usize, usize, usize),
    now: Instant,
) {
    // Starting a conversion whose destination check resolves without opening a sheet
    // must clear the CTA invoker so a later automatic confirmation does not steal focus back.
    *state.borrow_mut() = ready_encode_state(now, Omissions::default());
    studio_app::render(window, &state.borrow(), now);
    let hits_before = encode_hits.get();
    press(window, Key::Return);
    assert_eq!(encode_hits.get(), hits_before + 1);
    assert!(!window.get_sheet_open());
    if let Some((id, check)) = pending_check.borrow_mut().take() {
        let mut s = state.borrow_mut();
        s.apply(
            Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            now,
        );
        studio_app::render(window, &s, now);
    }
    assert!(!window.get_sheet_open() && !state.borrow().convert_waits());
    press(window, Key::Tab);
    let away_ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
    assert_ne!(away_ring, Some(convert_ring));
    window.invoke_show_sheet();
    assert!(window.get_sheet_open());
    press(window, Key::Escape);
    assert!(!window.get_sheet_open());
    assert_ne!(
        try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING),
        Some(convert_ring),
        "automatic sheet after non-sheet Convert must not restore focus to stale Convert CTA"
    );
}

fn assert_analyze_modal_invokers_restore_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    state: &mut AppState,
    now: Instant,
) {
    workspace(state, Workspace::Analyze);
    studio_app::render(window, state, now);
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_inspect_detail(0);

    let export = window.global::<studio_app::DecodeExport>();
    export.set_can_start(true);
    export.set_can_frame(true);
    export.set_selected_count(1);
    let weak = window.as_weak();
    export.on_cancel(move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_close_export_setup();
        }
    });

    let decisions = window.global::<studio_app::EncoderDecisions>();
    decisions.set_can_open_in_analyze(true);
    decisions.set_attached(false);
    let decisions_hits = Rc::new(Cell::new(0_usize));
    let hits = decisions_hits.clone();
    let weak = window.as_weak();
    decisions.on_open_from_analyze(move || {
        hits.set(hits.get() + 1);
        if let Some(w) = weak.upgrade() {
            w.global::<studio_app::EncoderDecisions>().set_shown(true);
        }
    });
    let weak = window.as_weak();
    decisions.on_close(move || {
        if let Some(w) = weak.upgrade() {
            w.global::<studio_app::EncoderDecisions>().set_shown(false);
        }
    });

    for (target, name) in [
        (studio_app::ExportPurpose::Frame, "Frame…"),
        (studio_app::ExportPurpose::Benchmark, "Benchmark…"),
    ] {
        let hits = Rc::new(Cell::new(0_usize));
        let weak = window.as_weak();
        let opened = hits.clone();
        export.on_open(move |purpose| {
            if purpose == target
                && let Some(w) = weak.upgrade()
            {
                opened.set(opened.get() + 1);
                w.global::<studio_app::DecodeExport>().set_purpose(target);
                w.invoke_show_export_setup();
            }
        });
        assert_analyze_trigger_restores_focus(
            platform,
            window,
            &hits,
            || window.get_export_open(),
            || {
                if decisions.get_shown() {
                    press(window, Key::Escape);
                }
            },
            name,
        );
    }
    assert_analyze_trigger_restores_focus(
        platform,
        window,
        &decisions_hits,
        || decisions.get_shown(),
        || {
            if window.get_export_open() {
                press(window, Key::Escape);
            }
        },
        "Decisions",
    );
    atlas_origin(platform, window);
    extraction_controls(platform, window);
}

fn extraction_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let analysis = window.global::<studio_app::Analysis>();
    let panel = window.global::<studio_app::References>();
    analysis.set_inspect_detail(4);
    panel.set_can_preview(true);
    panel.set_extract_open(true);
    let action = Rc::new(Cell::new(None));
    panel.on_preview_extraction({
        let action = action.clone();
        move || action.set(Some(0))
    });
    panel.on_step({
        let action = action.clone();
        move |step| action.set(Some(step))
    });
    panel.on_export_media({
        let action = action.clone();
        move || action.set(Some(2))
    });
    panel.on_reduce_case({
        let action = action.clone();
        move || action.set(Some(3))
    });
    panel.on_save_case({
        let action = action.clone();
        move || action.set(Some(4))
    });
    for (label, step) in [
        ("Preview extraction", 0),
        ("Previous", -1),
        ("Next", 1),
        ("Export clip…", 2),
        ("Find smaller case", 3),
        ("Stop search", 3),
        ("Save case…", 4),
    ] {
        panel.set_can_reduce(step >= 2);
        panel.set_reducing(label == "Stop search");
        panel.set_case_ready(matches!(step, 2 | 4));
        let _ = pixels(platform, window);
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(action.take(), Some(step));
        let focused = (0..64).any(|_| {
            press(window, Key::Tab);
            try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING).is_some_and(
                |(left, top, _, _)| {
                    (f32::from(u16::try_from(left).unwrap_or_default()) - x).abs() <= 5.0
                        && (f32::from(u16::try_from(top).unwrap_or_default()) - y).abs() <= 5.0
                },
            )
        });
        assert!(focused, "Tab did not reach {label}");
        press(window, Key::Return);
        assert_eq!(action.take(), Some(step));
        if panel.get_case_ready() {
            window.invoke_show_extract(panel.get_range());
            let _ = pixels(platform, window);
            press(window, Key::Escape);
            let _ = pixels(platform, window);
            press(window, Key::Return);
            assert_eq!(action.take(), Some(step), "Return to {label}");
        }
        panel.set_range("Keep unit indices 0–2".into());
        panel.set_previous(true);
        panel.set_next(true);
    }
    let confirmed = Rc::new(Cell::new(false));
    window.on_confirm_extract({
        let confirmed = confirmed.clone();
        move || confirmed.set(true)
    });
    for first in [false, true] {
        window.set_confirm_first(first);
        for (key, allow) in [(Key::Escape, false), (Key::Return, false), (Key::Tab, true)] {
            window.invoke_show_extract(panel.get_range());
            let _ = pixels(platform, window);
            assert!(window.get_modal_open());
            press(window, key);
            if allow {
                press(window, Key::Return);
            }
            assert_eq!(confirmed.take(), allow);
            assert!(!window.get_modal_open());
        }
    }
    window.set_confirm_first(cfg!(windows));
    panel.set_range(slint::SharedString::new());
    panel.set_can_preview(false);
    panel.set_can_reduce(false);
    panel.set_case_ready(false);
    analysis.set_inspect_detail(0);
}

fn atlas_origin(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let analysis = window.global::<studio_app::Analysis>();
    let panel = window.global::<studio_app::Layers>();
    let opened = Rc::new(Cell::new(None));
    panel.on_open_origin({
        let opened = opened.clone();
        move |index| opened.set(Some(index))
    });
    let canvas = Rc::new(Cell::new(None));
    panel.on_show_canvas({
        let canvas = canvas.clone();
        move |index| canvas.set(Some(index))
    });
    let label = "Show OBU at byte 37";
    panel.set_rows(
        Rc::new(VecModel::from(vec![studio_app::LayerDetail {
            label: "Atlas 5 · Canvas check".into(),
            value: "Verified · 144 × 64 · 8-bit · Nearest neighbor · Grain skipped".into(),
            context: "Global scope · Selected temporal unit".into(),
            origin: label.into(),
            can_show_canvas: true,
            ..Default::default()
        }]))
        .into(),
    );
    analysis.set_inspect_detail(3);
    let _ = pixels(platform, window);
    let (x, y, right, bottom) = find_item_rect(window, label, false, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Missing atlas source control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert_eq!(opened.get(), Some(0));
    let (x, y, right, bottom) =
        find_item_rect(window, "Show Canvas", false, Some(AccessibleRole::Button))
            .unwrap_or_else(|| unreachable!("Missing canvas control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert_eq!(canvas.get(), Some(0));
    let findings = Rc::new(Cell::new(false));
    panel.on_metadata_findings({
        let findings = findings.clone();
        move || findings.set(true)
    });
    panel.set_has_hdr(true);
    let _ = pixels(platform, window);
    let (x, y, right, bottom) = find_item_rect(
        window,
        "Show Metadata Findings",
        false,
        Some(AccessibleRole::Button),
    )
    .unwrap_or_else(|| unreachable!("Missing metadata findings control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert!(findings.take());
    panel.set_has_hdr(false);
    panel.set_rows(slint::ModelRc::default());
    analysis.set_inspect_detail(0);
    let playback = window.global::<studio_app::Playback>();
    let selected = Rc::new(Cell::new(None));
    playback.on_follow_canvas_input({
        let selected = selected.clone();
        move |mask| selected.set(Some(mask))
    });
    playback.set_canvas(true);
    playback.set_can_choose_input(true);
    playback.set_sample_text("Background 47 · Weight 29/256".into());
    playback.set_pixel(studio_app::PixelReading {
        known: true,
        ..Default::default()
    });
    let _ = pixels(platform, window);
    for (label, mask) in [("Show Texture", false), ("Show Mask", true)] {
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(selected.take(), Some(mask));
    }
    playback.set_can_choose_input(false);
    let choice = Rc::new(Cell::new(None));
    playback.on_set_canvas({
        let choice = choice.clone();
        move |second| choice.set(Some(second))
    });
    playback.set_can_set_canvas(true);
    playback.set_canvas_anchor("Select a sample for A.".into());
    for (label, second) in [("Set A", false), ("Compare as B", true)] {
        let _ = pixels(platform, window);
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(choice.take(), Some(second));
        playback.set_canvas_anchor("A · Atlas 5 · Y (20, 8)".into());
        playback.set_can_compare_canvas(true);
    }
    playback.set_canvas_anchor(slint::SharedString::new());
    playback.set_can_set_canvas(false);
    playback.set_can_compare_canvas(false);
    playback.set_canvas(false);
    playback.set_pixel(studio_app::PixelReading::default());
    playback.set_sample_text(slint::SharedString::new());
}

fn assert_analyze_trigger_restores_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    hits: &Rc<Cell<usize>>,
    is_open: impl Fn() -> bool,
    dismiss_other: impl Fn(),
    name: &str,
) {
    let mut ring = None;
    for _ in 0..64 {
        press(window, Key::Tab);
        let candidate = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
        press(window, Key::Return);
        if is_open() {
            ring = candidate;
            break;
        }
        dismiss_other();
    }
    let ring = ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach Analyze {name}"));
    let before = hits.get();
    press(window, Key::Escape);
    assert!(!is_open());
    assert_eq!(
        spot(platform, window, RING),
        ring,
        "Escape must restore FocusRing directly to Analyze {name} trigger"
    );
    press(window, Key::Return);
    assert!(is_open());
    assert_eq!(hits.get(), before + 1);
    press(window, Key::Escape);
    assert!(!is_open());
}
