// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

fn engine_answered(options: Option<OptionsIdentity>) -> Intent {
    Intent::EngineAnswered(Ok(Capabilities {
        encode_outputs: OutputKind::ALL.to_vec(),
        media_tool: None,
        analysis_framings: Vec::new(),
        analysis_evidence: None,
        options,
        vmaf: None,
    }))
}

/// Applies `intent` and answers its source reads and destination checks.
fn apply_answered(state: &mut AppState, intent: Intent, now: Instant) {
    let mut effects = state.apply(intent, now).effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request } => Intent::ProbeAnswered {
                id: request.id,
                result: Ok(facts()),
            },
            Effect::CheckDestinations { id, check } => Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            _ => continue,
        };
        effects.extend(state.apply(answer, now).effects);
    }
}

fn start_single_conversion_job(now: Instant) -> (AppState, u64) {
    let mut state = AppState::default();
    state.apply(engine_answered(None), now);
    let opened = Intent::FilesOpened(vec![PathBuf::from("/media/clip-a.y4m")]);
    apply_answered(&mut state, opened, now);
    let mut start_effects = state.apply(Intent::ConvertRequested, now).effects;
    let mut job_id = None;
    while let Some(effect) = start_effects.pop() {
        match effect {
            Effect::CheckDestinations { id, check } => {
                start_effects.extend(
                    state
                        .apply(
                            Intent::DestinationsChecked {
                                id,
                                result: Ok(check.run(&NoFiles)),
                            },
                            now,
                        )
                        .effects,
                );
            }
            Effect::Start { id, .. } => job_id = Some(id),
            _ => {}
        }
    }
    (
        state,
        job_id.unwrap_or_else(|| unreachable!("expected conversion job to start")),
    )
}

pub(super) fn jobs_panel_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    benchmark_results_keys(platform, window);
    a_long_list_has_pages(platform, window);
    jobs_panel_background_updates_do_not_steal_focus(platform, window);
    change_settings_makes_a_finished_encode_editable(platform, window);
}

/// From a finished encode, one key opens its settings and Convert is ready.
/// In Jobs, the same action also closes the panel over Encode.
fn change_settings_makes_a_finished_encode_editable(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let (mut state, job_id) = start_single_conversion_job(now);
    let destination = state.items()[0].destination().path.clone();
    for event in [
        Event::Stage {
            stage: Stage::Publishing,
        },
        Event::Completed {
            report: JobReport {
                trace: None,
                pass_digest: None,
                destination: WirePath::from_path(&destination),
                bytes: 640,
                frames: 3,
                checks: Vec::new(),
                published: None,
                disclosures: Vec::new(),
                timing: None,
            },
        },
    ] {
        let input = JobInput::Event(event);
        state.apply(Intent::Job { id: job_id, input }, now);
    }
    let identity = OptionsIdentity {
        schema: 1,
        codec_revision: "shell".into(),
    };
    state.apply(engine_answered(Some(identity)), now);
    let asked = Rc::new(Cell::new(0_usize));
    window.on_change_settings_requested({
        let asked = asked.clone();
        move || asked.set(asked.get() + 1)
    });
    studio_app::render(window, &state, now);
    animate(platform, window);
    assert_eq!(window.get_job_view(), studio_app::JobView::Completed);
    assert!(window.get_locked() && !window.get_can_encode());
    for _ in 0..30 {
        press(window, Key::Tab);
        press(window, " ");
        press(window, Key::Escape);
        if asked.get() > 0 {
            break;
        }
    }
    assert_eq!(asked.get(), 1, "no Tab stop reached Change Settings");

    let item = state.items()[0].id();
    apply_answered(&mut state, Intent::ChangeSettings(item), now);
    studio_app::render(window, &state, now);
    animate(platform, window);
    assert_eq!(window.get_rows().row_count(), 2, "the result stays");
    assert_eq!(window.get_selected_row(), 1);
    assert!(!window.get_locked() && window.get_can_encode());

    let action = Rc::new(Cell::new(None));
    window.on_job_action({
        let action = action.clone();
        move |at, kind| action.set(Some((at, kind)))
    });
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::JobRow {
            key: "convert:9".into(),
            kind: "Convert".into(),
            name: "clip.y4m".into(),
            can_change_settings: true,
            ..Default::default()
        },
    ])));
    let closed = animate(platform, window);
    window.invoke_show_jobs();
    assert!(animate(platform, window) != closed, "Jobs did not open");
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(
        action.get(),
        Some((0, studio_app::JobAction::ChangeSettings))
    );
    assert!(
        animate(platform, window) == closed,
        "Change Settings left the Jobs panel over Encode"
    );
    window.set_jobs(slint::ModelRc::default());
    studio_app::render(window, &AppState::default(), now);
    animate(platform, window);
}

fn a_long_list_has_pages(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let row = studio_app::JobRow {
        key: "validate:9".into(),
        kind: "Validate".into(),
        name: "stream.obu".into(),
        can_remove: true,
        ..Default::default()
    };
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(vec![row; 2])));
    window.set_jobs_first(100);
    window.set_jobs_after(7);
    let asked = Rc::new(Cell::new(None));
    window.on_jobs_page({
        let asked = asked.clone();
        move |at| asked.set(Some(at))
    });
    let removed = Rc::new(Cell::new(None));
    window.on_job_remove({
        let removed = removed.clone();
        move |at| removed.set(Some(at))
    });
    window.set_can_clear_validations(true);
    let cleared = Rc::new(Cell::new(false));
    window.on_clear_validations({
        let cleared = cleared.clone();
        move || cleared.set(true)
    });
    window.invoke_show_jobs();
    animate(platform, window);
    assert_eq!(asked.take(), Some(-1), "the panel opens at the running job");
    press(window, Key::Tab);
    press(window, Key::Return);
    assert!(cleared.take(), "clear the finished validations");
    window.set_can_clear_validations(false);
    animate(platform, window);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(asked.take(), Some(99), "previous page");
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(asked.take(), Some(102), "next page");
    press(window, Key::Tab);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(removed.take(), Some(101));
    window.invoke_close_jobs();
    window.set_jobs(slint::ModelRc::default());
    window.set_jobs_first(0);
    window.set_jobs_after(0);
    animate(platform, window);
}

fn benchmark_results_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let view = window.global::<studio_app::BenchmarkResults>();
    let action = Rc::new(Cell::new(-1));
    let opened = action.clone();
    view.on_open(move |i| opened.set(i));
    let visited = action.clone();
    view.on_visit(move |i| visited.set(i + 1));
    let back = action.clone();
    view.on_back(move || back.set(2));
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::JobRow {
            key: "export:9".into(),
            kind: "Decode benchmark".into(),
            name: "stream.ivf".into(),
            can_benchmark: true,
            can_show: true,
            can_remove: true,
            ..Default::default()
        },
    ])));
    window.invoke_show_jobs();
    animate(platform, window);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(action.get(), 0);
    view.set_hot(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::HotRow {
            location: "walk · Unit 0 + 7 B".into(),
            detail: "1 call".into(),
        },
    ])));
    view.set_observer(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::Fact::default(),
    ])));
    view.set_ready(true);
    view.set_active(true);
    animate(platform, window);
    let back_ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING)
        .unwrap_or_else(|| unreachable!("Back to Jobs needs a visible focus ring"));
    assert!(back_ring.1 > 120 && back_ring.3 < 280, "{back_ring:?}");
    press(window, Key::Tab);
    press(window, Key::RightArrow);
    assert_eq!(view.get_page(), 1);
    animate(platform, window);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(action.get(), 1);
    press(window, Key::Escape);
    assert_eq!(action.get(), 2);
    view.set_active(false);
    window.invoke_close_jobs();
    animate(platform, window);
}

fn jobs_panel_background_updates_do_not_steal_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let (mut state, job_id) = start_single_conversion_job(now);
    let mut analysis = Analysis::new();

    let shown = Rc::new(RefCell::new(Vec::new()));
    window.on_job_show({
        let shown = shown.clone();
        move |idx| shown.borrow_mut().push(idx)
    });

    studio_app::render_jobs(window, &studio_app::jobs::list(&state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    window.invoke_show_jobs();
    // Initial focus is Close; Tab moves to row 0's Show button.
    press(window, Key::Tab);

    // Background job starts (Analyze read adds row 1, count 1 -> 2) and row 0 advances progress.
    state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Stage {
                stage: Stage::Encoding,
            }),
        },
        now,
    );
    state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Progress {
                progress: Progress {
                    frames_read: 6,
                    frames_encoded: 5,
                    bytes_written: 4096,
                    frames_coded_milli: 5000,
                },
            }),
        },
        now,
    );
    let _ = analysis.input(studio_app::analysis::Input::Open(vec![PathBuf::from(
        "/media/second.ivf",
    )]));
    studio_app::render_jobs(window, &studio_app::jobs::list(&state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 2);

    // DS01-004: Focus must stay on row 0's Show button, never stolen to Close.
    press(window, Key::Return);
    assert_eq!(
        &*shown.borrow(),
        &[0],
        "background job addition must not steal focus away from row 0 Show to Close"
    );
    press(window, Key::Escape);
    studio_app::render_jobs(window, &[]);

    jobs_panel_preserves_identity_and_non_row_focus(platform, window);
}

fn jobs_panel_preserves_identity_and_non_row_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let empty_state = AppState::default();
    let mut analysis = Analysis::new();
    let _ = analysis.input(studio_app::analysis::Input::Open(vec![PathBuf::from(
        "/media/focused-read.ivf",
    )]));

    let shown = Rc::new(RefCell::new(Vec::new()));
    window.on_job_show({
        let shown = shown.clone();
        move |idx| shown.borrow_mut().push(idx)
    });
    let gen_pass = Rc::new(Cell::new(0_usize));
    window.on_job_generate_pass({
        let n = gen_pass.clone();
        move || n.set(n.get() + 1)
    });

    // Focus the Analyze read at row 0, then insert a conversion ahead of it (row 0 -> row 1).
    studio_app::render_jobs(window, &studio_app::jobs::list(&empty_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    window.invoke_show_jobs();
    press(window, Key::Tab);

    let (conv_state, _) = start_single_conversion_job(now);
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 2);

    // Pressing Enter must act on the shifted Analyze read (index 1), not the inserted conversion (0).
    press(window, Key::Return);
    assert_eq!(
        &*shown.borrow(),
        &[1],
        "inserting a conversion ahead of a focused Analyze read must keep focus on the read"
    );
    press(window, Key::Escape);

    // Non-row control ("Generate first pass…") must keep focus when a background job disappears.
    window.set_job_can_generate_pass(true);
    window.invoke_show_jobs();
    press(window, Key::Tab);
    let _ = analysis.input(studio_app::analysis::Input::Close);
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    press(window, Key::Return);
    assert_eq!(
        gen_pass.get(),
        1,
        "removing a job while focus is on a non-row Jobs control must not steal focus to Close"
    );
    press(window, Key::Escape);
    window.set_job_can_generate_pass(false);
    studio_app::render_jobs(window, &[]);

    jobs_panel_rescues_focus_when_focused_action_disappears(platform, window);
}

fn jobs_panel_rescues_focus_when_focused_action_disappears(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let (mut conv_state, job_id) = start_single_conversion_job(now);
    let analysis = Analysis::new();
    let cancel_hits = Rc::new(Cell::new(0_usize));
    let remove_hits = Rc::new(Cell::new(0_usize));
    window.on_job_cancel({
        let n = cancel_hits.clone();
        move |_| n.set(n.get() + 1)
    });
    window.on_job_remove({
        let n = remove_hits.clone();
        move |_| n.set(n.get() + 1)
    });

    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    let closed_frame = pixels(platform, window);
    window.invoke_show_jobs();
    // Initial focus is Close -> Tab reaches Show -> Tab reaches Cancel.
    press(window, Key::Tab);
    press(window, Key::Tab);
    assert_eq!(
        window.get_focused_job_action().as_str(),
        "cancel",
        "second Tab in Jobs must focus the running conversion's Cancel action"
    );

    // Job finishes in place: row key stays stable, while Cancel disappears.
    conv_state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Cancelled),
        },
        now,
    );
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert!(
        window.get_focused_job_key().is_empty() && window.get_focused_job_action().is_empty(),
        "disappearing Cancel control must clear focused row tracking and rescue focus to Close"
    );
    let close_ring =
        try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING).unwrap_or_else(|| {
            unreachable!("rescued focus on Jobs Close must keep keyboard FocusRing visible")
        });
    assert!(
        close_ring.1 >= 52 && close_ring.3 <= 160 && close_ring.0 >= 800,
        "rescued FocusRing must sit inside the right-anchored Jobs drawer header below the chrome bar, got {close_ring:?}"
    );
    // Return activates Close cleanly without triggering stale Cancel or newly added Remove.
    press(window, Key::Return);
    assert_eq!((cancel_hits.get(), remove_hits.get()), (0, 0));
    let after_close = pixels(platform, window);
    // Skip the top chrome bar (and in-window MenuBar on Linux/Windows) where
    // the Jobs button label updates from "Jobs · 1" to "Jobs".
    let body_start = 120 * SIZE.0 as usize;
    assert_ne!(
        try_spot_in(&after_close, SIZE.0 as usize, RING),
        Some(close_ring),
        "Return on rescued Jobs Close button must dismiss the Jobs popup and move focus out"
    );
    assert!(
        after_close[body_start..] == closed_frame[body_start..],
        "Return on rescued Jobs Close button must dismiss the Jobs popup"
    );
    studio_app::render_jobs(window, &[]);
}
