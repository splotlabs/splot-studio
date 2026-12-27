// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

pub(super) fn transients_dismiss_on_escape_and_restore_invoker(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let mut state = AppState::default();
    let now = Instant::now();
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
    studio_app::render(window, &state, now);
    // Move keyboard focus onto the chrome bar: Investigation toolbar button.
    // Account for in-window MenuBar height across native styles (cupertino ~24px, fluent ~32-40px).
    let mut inv_box = None;
    for _ in 0..30 {
        press(window, Key::Tab);
        let frame = pixels(platform, window);
        if let Some(box_pos) = try_spot_in(&frame, SIZE.0 as usize, RING)
            && box_pos.1 < 96
            && box_pos.0 > 450
        {
            inv_box = Some(box_pos);
            break;
        }
    }
    let inv_box = inv_box
        .unwrap_or_else(|| unreachable!("expected keyboard focus on Investigation toolbar button"));
    let before_inv = pixels(platform, window);
    press(window, Key::Return);
    assert!(
        pixels(platform, window) != before_inv,
        "Return on Investigation did not open the popup"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_inv,
        "Escape on Investigation did not dismiss popup and restore focus ring"
    );
    assert_eq!(
        spot(platform, window, RING),
        inv_box,
        "Escape did not restore focus to Investigation invoker"
    );

    // Tab advances directly from Investigation to Jobs; Space opens Jobs and Escape restores Jobs.
    press(window, Key::Tab);
    let jobs_box = spot(platform, window, RING);
    assert!(
        jobs_box.0 > inv_box.0 && jobs_box.1 == inv_box.1,
        "Tab after Investigation should land on Jobs: inv={inv_box:?} jobs={jobs_box:?}"
    );
    let before_jobs = pixels(platform, window);
    press(window, " ");
    assert!(
        pixels(platform, window) != before_jobs,
        "Space on Jobs did not open the Jobs popup"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_jobs,
        "Escape on Jobs did not dismiss popup and restore focus ring"
    );
    assert_eq!(
        spot(platform, window, RING),
        jobs_box,
        "Escape did not restore focus to Jobs invoker"
    );

    stale_toolbar_invoker_not_restored_after_outside_click(platform, window, inv_box, jobs_box);
    experiment_invoker_restores_in_both_toolbar_tiers_and_not_on_navigation(
        platform, window, jobs_box,
    );

    // About popup opens with Close focused and dismisses cleanly on Escape and Return.
    let before_about = pixels(platform, window);
    window.invoke_show_about();
    assert!(
        pixels(platform, window) != before_about,
        "About popup did not open"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_about,
        "Escape did not dismiss About popup"
    );
    window.invoke_show_about();
    assert!(
        pixels(platform, window) != before_about,
        "About popup did not re-open"
    );
    press(window, Key::Return);
    assert!(
        pixels(platform, window) == before_about,
        "Return on About's initial Close focus did not dismiss About popup"
    );
}

fn stale_toolbar_invoker_not_restored_after_outside_click(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    inv_box: (usize, usize, usize, usize),
    jobs_box: (usize, usize, usize, usize),
) {
    // If Investigation was opened from the toolbar, dismissed via outside click,
    // and then later opened via show_investigation() (menu/shortcut) while focus
    // is on Jobs, Escape must NOT restore the stale Investigation toolbar invoker.
    press(window, Key::Backtab);
    assert_eq!(spot(platform, window, RING), inv_box);
    press(window, Key::Return);
    let outside = LogicalPosition::new(20.0, 620.0);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: outside,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: outside,
            button: PointerEventButton::Left,
        });
    press(window, Key::Tab);
    assert_eq!(spot(platform, window, RING), jobs_box);
    window.invoke_show_investigation();
    press(window, Key::Escape);
    // Also verify clicking outside Investigation dismisses it cleanly via
    // close-on-click-outside (Slint consumes the dismissing click without
    // firing InvestigationPanel.close), and focusing Jobs afterward is never
    // overridden back to Investigation.
    press(window, Key::Backtab);
    assert_eq!(spot(platform, window, RING), inv_box);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    let before_inv = animate(platform, window);
    press(window, Key::Return);
    assert!(
        pixels(platform, window) != before_inv,
        "Investigation popup did not open before outside click"
    );
    #[allow(clippy::cast_precision_loss)]
    let jobs_center = LogicalPosition::new(
        usize::midpoint(jobs_box.0, jobs_box.2) as f32,
        usize::midpoint(jobs_box.1, jobs_box.3) as f32,
    );
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: jobs_center,
    });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: jobs_center,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: jobs_center,
            button: PointerEventButton::Left,
        });
    // Move pointer off Jobs and finish its short hover fade-out animation so
    // the frame matches `before_inv`.
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    assert!(
        animate(platform, window) == before_inv,
        "outside click must dismiss Investigation popup cleanly"
    );
    // Advance to Jobs so subsequent toolbar assertions start from Jobs.
    press(window, Key::Tab);
    assert_eq!(spot(platform, window, RING), jobs_box);
}

fn curve_table_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let panel = window.global::<studio_app::Experiment>();
    let curves = window.global::<studio_app::Curves>();
    panel.set_rows(Rc::new(VecModel::from(vec![studio_app::TrialRow::default(); 2])).into());
    curves.set_rows(
        Rc::new(VecModel::from(vec![
            studio_app::CurveRow {
                anchor: true,
                label: "Anchor point".into(),
                x_share: 0.25,
                y_share: 0.75,
                ..Default::default()
            },
            studio_app::CurveRow {
                label: "Test point".into(),
                x_share: 0.75,
                y_share: 0.25,
                ..Default::default()
            },
        ]))
        .into(),
    );
    curves.set_plot(studio_app::CurvePlot {
        anchor: "M 250 750 L 500 500".into(),
        test: "M 500 500 L 750 250".into(),
        ..Default::default()
    });
    curves.on_select({
        let weak = window.as_weak();
        move |i| {
            if let Some(window) = weak.upgrade() {
                window.global::<studio_app::Curves>().set_selected(i);
            }
        }
    });
    press(window, Key::Return);
    press(window, Key::Backtab);
    press(window, Key::Backtab);
    curve_reference_controls(platform, window);
    for _ in 0..8 {
        press(window, Key::Tab);
        press(window, Key::End);
        if curves.get_selected() == 1 {
            break;
        }
    }
    assert_eq!(curves.get_selected(), 1);
    press(window, Key::UpArrow);
    assert_eq!(curves.get_selected(), 0);
    press(window, Key::DownArrow);
    assert_eq!(curves.get_selected(), 1);
    press(window, Key::Home);
    assert_eq!(curves.get_selected(), 0);
    let _ = animate(platform, window);
    for (label, role, expected) in [
        ("Select Test point", AccessibleRole::Button, 1),
        ("Anchor point", AccessibleRole::ListItem, 0),
    ] {
        let (x, y, right, bottom) = find_item_rect(window, label, true, Some(role))
            .unwrap_or_else(|| unreachable!("{label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
        assert_eq!(curves.get_selected(), expected, "{label}");
    }
    curve_export_controls(platform, window);
    curve_table_scroll(platform, window);
    press(window, Key::Escape);
    assert!(!panel.get_shown());
    curves.set_active(false);
    panel.set_rows(slint::ModelRc::default());
    curves.set_rows(slint::ModelRc::default());
    curves.set_plot(studio_app::CurvePlot::default());
}

fn curve_reference_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    curves.set_can_keep(true);
    curves.on_keep_anchor({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<studio_app::Curves>()
                    .set_reference("Preset 10".into());
            }
        }
    });
    curves.on_clear_reference({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<studio_app::Curves>()
                    .set_reference("".into());
            }
        }
    });
    press(window, Key::RightArrow);
    assert!(curves.get_active(), "Right opens BD-rate from Trials");
    let _ = animate(platform, window);
    for label in ["Keep anchor", "Clear reference"] {
        let (x, y, right, bottom) =
            find_item_rect(window, label, true, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("{label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
        let _ = animate(platform, window);
        assert_eq!(
            curves.get_reference().is_empty(),
            label == "Clear reference"
        );
    }
    curves.set_can_keep(false);
}

fn curve_export_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    let selected = Rc::new(Cell::new(""));
    let record = |format| {
        let selected = selected.clone();
        move || selected.set(format)
    };
    curves.on_export_json(record("JSON"));
    curves.on_export_csv(record("CSV"));
    curves.set_can_export(true);
    for format in ["JSON", "CSV"] {
        let label = format!("Export {format}…");
        for busy in [true, false] {
            curves.set_exporting(busy);
            let _ = animate(platform, window);
            let (x, y, right, bottom) =
                find_item_rect(window, &label, true, Some(AccessibleRole::Button))
                    .unwrap_or_else(|| unreachable!("{label}"));
            click_at(window, x.midpoint(right), y.midpoint(bottom));
            assert_eq!(selected.replace(""), if busy { "" } else { format });
        }
    }
    curves.set_can_export(false);
}

fn curve_table_scroll(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    curves.set_plot(studio_app::CurvePlot::default());
    let rows = (0..8)
        .map(|i| studio_app::CurveRow {
            label: format!("Trial {i}").into(),
            reason: "Incomplete measurement.\n".repeat(8).into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    curves.set_rows(Rc::new(VecModel::from(rows)).into());
    let _ = animate(platform, window);
    let (_, _, _, header) = find_item_rect(window, "Experiment views", true, None)
        .unwrap_or_else(|| unreachable!("Experiment tabs"));
    let (_, _, _, panel) = find_item_rect(window, "Experiment", true, None)
        .unwrap_or_else(|| unreachable!("Experiment panel"));
    for (key, selected) in [
        (Key::End, 7),
        (Key::Home, 0),
        (Key::DownArrow, 1),
        (Key::DownArrow, 2),
    ] {
        press(window, key);
        let _ = animate(platform, window);
        assert_eq!(curves.get_selected(), selected);
        let label = format!("Trial {selected}");
        let (_, top, _, bottom) =
            find_item_rect(window, &label, true, Some(AccessibleRole::ListItem))
                .unwrap_or_else(|| unreachable!("{label} is outside the viewport"));
        // The sums of the layout positions round differently for each font.
        let rounding = 0.01;
        assert!(
            top + rounding >= header && bottom <= panel + rounding,
            "{label}: {top}..{bottom} outside {header}..{panel}"
        );
    }
}

fn experiment_invoker_restores_in_both_toolbar_tiers_and_not_on_navigation(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    jobs_box: (usize, usize, usize, usize),
) {
    window.on_experiment_requested({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.global::<studio_app::Experiment>().set_shown(true);
            }
        }
    });
    window.global::<studio_app::Experiment>().on_close({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.global::<studio_app::Experiment>().set_shown(false);
            }
        }
    });

    // Standard toolbar tier (>= 640px): Tab from Jobs lands on Experiment;
    // Return opens ExperimentPanel, Escape dismisses and restores focus to Experiment.
    press(window, Key::Tab);
    let exp_box = spot(platform, window, RING);
    assert!(
        exp_box.0 > jobs_box.0 && exp_box.1 == jobs_box.1,
        "Tab after Jobs should land on Experiment: jobs={jobs_box:?} exp={exp_box:?}"
    );
    let before_exp = pixels(platform, window);
    press(window, Key::Return);
    assert!(
        window.global::<studio_app::Experiment>().get_shown(),
        "Return on Experiment did not open ExperimentPanel"
    );
    assert!(
        pixels(platform, window) != before_exp,
        "ExperimentPanel did not render when opened"
    );
    press(window, Key::Escape);
    assert!(
        !window.global::<studio_app::Experiment>().get_shown(),
        "Escape did not close ExperimentPanel"
    );
    assert_eq!(
        spot(platform, window, RING),
        exp_box,
        "Escape on Experiment did not restore focus to standard toolbar invoker"
    );
    curve_table_keys(platform, window);
    assert_eq!(spot(platform, window, RING), exp_box);

    // Non-dismissal close (e.g. Change Settings closes Experiment without firing
    // ExperimentPanel.close, then opens Jobs) must keep keyboard focus inside
    // the destination popup rather than stealing focus back to Experiment.
    let closed_all = animate(platform, window);
    press(window, Key::Return);
    assert!(window.global::<studio_app::Experiment>().get_shown());
    window.global::<studio_app::Experiment>().set_shown(false);
    window.invoke_show_jobs();
    let jobs_open = animate(platform, window);
    assert!(
        jobs_open != closed_all,
        "Jobs popup should remain open when Experiment closes for Change Settings"
    );
    assert_ne!(
        try_spot_in(&jobs_open, SIZE.0 as usize, RING),
        Some(exp_box),
        "Experiment non-dismissal close must not steal focus back to the Experiment toolbar button"
    );
    // Escape must reach JobsPanel (proving Experiment close did NOT steal focus back to toolbar).
    press(window, Key::Escape);
    let after_escape = animate(platform, window);
    assert!(
        after_escape != jobs_open,
        "Escape must dismiss Jobs popup because Experiment non-dismissal close did not steal focus"
    );
    let w = SIZE.0 as usize;
    let jobs_region_cleared = (100..SIZE.1 as usize)
        .all(|y| after_escape[y * w + 500..y * w + w] == closed_all[y * w + 500..y * w + w]);
    assert!(
        jobs_region_cleared,
        "Jobs popup pixels (x >= 500, y >= 100) remained visible after Escape"
    );

    experiment_invoker_restores_in_compact_toolbar_tier(platform, window);
}

fn experiment_invoker_restores_in_compact_toolbar_tier(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    // Compact toolbar tier (< 640px): open Experiment via keyboard and verify
    // Escape restores focus to the compact-row Experiment button.
    let (compact_w, compact_h) = (520_u32, 680_u32);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    // Locate compact WorkspaceSwitch, then Tab 3 times to compact Experiment.
    let mut found_switch = false;
    for _ in 0..16 {
        press(window, Key::Tab);
        let frame = pixels_sized(platform, window, compact_w, compact_h);
        if let Some(ring) = try_spot_in(&frame, compact_w as usize, RING)
            && ring.2.saturating_sub(ring.0) > 200
            && ring.1 < 96
        {
            found_switch = true;
            break;
        }
    }
    assert!(
        found_switch,
        "could not focus WorkspaceSwitch in compact toolbar tier"
    );
    press(window, Key::Tab);
    let compact_inv = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Investigation focus ring"));
    press(window, Key::Tab);
    let compact_jobs = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Jobs focus ring"));
    press(window, Key::Tab);
    let compact_exp = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Experiment focus ring"));
    assert!(
        compact_exp.0 > compact_jobs.0 && compact_exp.1 == compact_inv.1,
        "compact toolbar row must order Investigation -> Jobs -> Experiment: inv={compact_inv:?} jobs={compact_jobs:?} exp={compact_exp:?}"
    );
    press(window, Key::Return);
    assert!(
        window.global::<studio_app::Experiment>().get_shown(),
        "Return on compact Experiment did not open ExperimentPanel"
    );
    press(window, Key::Escape);
    assert!(
        !window.global::<studio_app::Experiment>().get_shown(),
        "Escape did not close compact ExperimentPanel"
    );
    assert_eq!(
        try_spot_in(
            &pixels_sized(platform, window, compact_w, compact_h),
            compact_w as usize,
            RING,
        ),
        Some(compact_exp),
        "Escape on Experiment did not restore focus to compact toolbar invoker"
    );

    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}
