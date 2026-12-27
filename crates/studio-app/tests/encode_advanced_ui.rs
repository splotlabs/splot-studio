// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Fast headless UI regression checks for DS08 Encode, `AdvancedEditor`, and
//! `ExperimentPanel` controls without spawning an external engine process.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString, VecModel,
};
use studio_app::session::{ExperimentInput, Session};
use studio_app::state::AppState;
use studio_app::{
    Advanced, AdvancedOptionRow, AppWindow, CommonRow, Experiment, FieldRow, Palette,
};

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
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

/// The window after its animations end: Slint scrolls smoothly to the focus.
fn pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let size = window.window().size();
    let width = size.width as usize;
    let mut buf = vec![Rgb8Pixel::default(); width * size.height as usize];
    for _ in 0..20 {
        CLOCK.set(CLOCK.get() + Duration::from_millis(200));
        slint::platform::update_timers_and_animations();
        window.window().request_redraw();
        assert!(platform.draw_if_needed(|renderer| {
            renderer.render(&mut buf, width);
        }));
        if !window.window().has_active_animations() {
            return buf;
        }
    }
    unreachable!("The animations did not end.")
}

fn ring_box(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) -> Option<(usize, usize, usize, usize)> {
    let width = window.window().size().width as usize;
    let spots: Vec<(usize, usize)> = pixels(platform, window)
        .into_iter()
        .enumerate()
        .filter(|(_, p)| *p == RING)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    Some((
        spots.iter().map(|s| s.0).min()?,
        spots.iter().map(|s| s.1).min()?,
        spots.iter().map(|s| s.0).max()?,
        spots.iter().map(|s| s.1).max()?,
    ))
}

fn sample_rows() -> Vec<AdvancedOptionRow> {
    vec![
        AdvancedOptionRow {
            key: "keyint".into(),
            label: "Keyframe interval".into(),
            group: "Structure".into(),
            modified: true,
        },
        AdvancedOptionRow {
            key: "tune".into(),
            label: "Tuning metric".into(),
            group: "Rate control".into(),
            modified: false,
        },
        AdvancedOptionRow {
            key: "cdef".into(),
            label: "CDEF filter".into(),
            group: "Filtering".into(),
            modified: false,
        },
    ]
}

fn check_empty_hero_primary_button_full_width(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    window.set_can_add(true);
    let open_hits = Rc::new(RefCell::new(0_usize));
    window.on_open_requested({
        let hits = open_hits.clone();
        move || *hits.borrow_mut() += 1
    });

    // Tab until Return activates the empty-state PrimaryButton("Open…").
    let mut hero_ring = None;
    for _ in 0..24 {
        press(window, Key::Tab);
        let ring = ring_box(platform, window);
        press(window, Key::Return);
        if *open_hits.borrow() > 0 {
            hero_ring = ring;
            break;
        }
    }
    let ring = hero_ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach Open… CTA"));
    assert!(
        ring.2.saturating_sub(ring.0) >= 360,
        "empty-state PrimaryButton(\"Open…\") must span the hero area width, got {ring:?}"
    );
    // In narrow single-column layout (600x540), crossing the 910px wide-layout
    // threshold mounts the narrow SourcePane; Tab again to focus its Open… CTA.
    // Return on the way opens Advanced, which hides that pane until the loop
    // comes back to the same button.
    window.window().set_size(PhysicalSize::new(600, 540));
    *open_hits.borrow_mut() = 0;
    let mut narrow_hero_ring = None;
    for _ in 0..64 {
        press(window, Key::Tab);
        let ring = ring_box(platform, window);
        press(window, Key::Return);
        if *open_hits.borrow() > 0 {
            narrow_hero_ring = ring;
            break;
        }
    }
    let narrow_ring =
        narrow_hero_ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach narrow Open…"));
    assert!(
        narrow_ring.2.saturating_sub(narrow_ring.0) >= 480,
        "narrow empty-state PrimaryButton(\"Open…\") must span the hero area width, got {narrow_ring:?}"
    );
}

fn wire_advanced_editor(window: &AppWindow) -> Rc<RefCell<String>> {
    let all_rows = sample_rows();
    window.set_advanced_open(true);
    window.set_advanced_expert_enabled(true);
    window.set_advanced_options(Rc::new(VecModel::from(all_rows.clone())).into());
    window.set_advanced_selected("keyint".into());
    window.set_advanced_selected_visible(true);
    window.on_advanced_select({
        let weak = window.as_weak();
        move |key| {
            if let Some(w) = weak.upgrade() {
                w.set_advanced_selected(key);
            }
        }
    });
    let last_query = Rc::new(RefCell::new(String::new()));
    window.on_advanced_search({
        let weak = window.as_weak();
        let all = all_rows;
        let last_query = last_query.clone();
        move |q| {
            *last_query.borrow_mut() = q.to_string();
            let Some(w) = weak.upgrade() else {
                return;
            };
            let needle = q.to_lowercase();
            let filtered: Vec<AdvancedOptionRow> = all
                .iter()
                .filter(|r| {
                    needle.is_empty()
                        || r.key.to_lowercase().contains(&needle)
                        || r.label.to_lowercase().contains(&needle)
                })
                .cloned()
                .collect();
            let sel = w.get_advanced_selected();
            w.set_advanced_selected_visible(filtered.iter().any(|r| r.key == sel));
            w.set_advanced_options(Rc::new(VecModel::from(filtered)).into());
        }
    });
    last_query
}

fn check_advanced_roving_filter_and_compact_stacking(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let last_query = wire_advanced_editor(window);

    // Narrow below wide-layout so compact-advanced is true; at 600px AdvancedEditor is side-by-side.
    window.window().set_size(PhysicalSize::new(600, 540));
    let _ = pixels(platform, window);

    // Tab to the roving option list and step with DownArrow to "tune".
    let mut landed = false;
    for _ in 0..40 {
        press(window, Key::Tab);
        if let Some(r) = ring_box(platform, window)
            && (140..=188).contains(&r.2.saturating_sub(r.0))
            && (24..=80).contains(&r.3.saturating_sub(r.1))
        {
            press(window, Key::DownArrow);
            if window.get_advanced_selected() == "tune" {
                landed = true;
                break;
            }
        }
    }
    assert!(
        landed,
        "roving option list must accept DownArrow to select tune"
    );

    // DS01-013: Resize from 600x540 (side-by-side) to 460x540 (full-width stacked)
    // and back while keeping live keyboard focus.
    window.window().set_size(PhysicalSize::new(460, 540));
    let stacked_ring =
        ring_box(platform, window).unwrap_or_else(|| unreachable!("stacked SettingRow ring"));
    assert!(
        stacked_ring.2.saturating_sub(stacked_ring.0) > 260,
        "DS01-013: 460x540 AdvancedEditor must stack full-width, got {stacked_ring:?}"
    );
    press(window, Key::DownArrow);
    assert_eq!(window.get_advanced_selected().as_str(), "cdef");

    window.window().set_size(PhysicalSize::new(600, 540));
    let side_ring =
        ring_box(platform, window).unwrap_or_else(|| unreachable!("side-by-side SettingRow ring"));
    assert!(
        side_ring.2.saturating_sub(side_ring.0) <= 188,
        "widening to 600x540 must restore 184px side-by-side index, got {side_ring:?}"
    );

    // Filtering out the last arrow-navigated row ("cdef") and then restoring it must
    // NOT steal keyboard focus out of the Search TextField.
    let mut reached_search = false;
    for _ in 0..16 {
        press(window, Key::Backtab);
        let _ = pixels(platform, window);
        press(window, "k");
        if last_query.borrow().as_str() == "k" {
            reached_search = true;
            break;
        }
    }
    assert!(
        reached_search,
        "Backtab must reach Search encoder options TextField"
    );
    assert_eq!(
        window.get_advanced_options().row_count(),
        1,
        "query 'k' must filter out 'cdef'"
    );
    // Clear 'k' so 'cdef' is recreated in the model; typing 't' must stay in Search.
    press(window, Key::Backspace);
    let _ = pixels(platform, window);
    assert_eq!(window.get_advanced_options().row_count(), 3);
    press(window, "t");
    assert_eq!(
        last_query.borrow().as_str(),
        "t",
        "restoring a previously arrow-navigated option row must not steal focus from Search"
    );
    window.set_advanced_expert_enabled(false);
    window.set_advanced_open(false);
}

/// One step of Speed preset is the edit. No second control must apply it,
/// and a later rate factor keeps it.
fn check_speed_preset_applies_at_once(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    window.set_advanced_open(true);
    window.set_preset(8);
    let edited = Rc::new(Cell::new(None));
    window.on_preset_edited({
        let edited = edited.clone();
        move |preset| edited.set(Some(preset))
    });
    for _ in 0..40 {
        press(window, Key::Tab);
        press(window, Key::UpArrow);
        let _ = pixels(platform, window);
        if edited.get().is_some() {
            break;
        }
    }
    assert_eq!(edited.get(), Some(9), "no Tab stop stepped Speed preset");
    window.set_crf(window.get_crf() + 1);
    let _ = pixels(platform, window);
    assert_eq!(window.get_preset(), 9);
    window.set_advanced_open(false);
}

/// The common settings work from the keyboard in the narrow window, with
/// Convert in the same view and the option editor closed.
fn check_common_settings_from_the_keyboard(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let choices = ["Off", "On"].map(SharedString::from).to_vec();
    let row = |option: &str, kind: &str, choices: Vec<SharedString>| CommonRow {
        section: "VIDEO".into(),
        option: option.into(),
        field: FieldRow {
            id: "value".into(),
            label: option.into(),
            kind: kind.into(),
            text: "120".into(),
            choices: Rc::new(VecModel::from(choices)).into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let settings = window.global::<Advanced>();
    settings.set_settings(
        Rc::new(VecModel::from(vec![
            row("keyint", "text", Vec::new()),
            row("film_grain", "choice", choices),
        ]))
        .into(),
    );
    let events = Rc::new(RefCell::new(Vec::new()));
    let change = {
        let events = events.clone();
        move |option, field, text| events.borrow_mut().push(format!("{option} {field} {text}"))
    };
    settings.on_change(change.clone());
    settings.on_commit_draft(change);
    let log = |name: &'static str| {
        let events = events.clone();
        move || events.borrow_mut().push(name.into())
    };
    window.on_encode_requested(log("convert"));
    window.on_advanced_save_preset(log("save"));
    window.set_can_encode(true);
    window.set_show_primary(true);
    window.set_advanced_preset_files_ready(true);
    window.window().set_size(PhysicalSize::new(600, 540));
    window.set_advanced_open(true);
    assert!(window.get_compact_advanced());

    let tab_until = |key: &dyn Fn(), wanted: &str| {
        for _ in 0..40 {
            press(window, Key::Tab);
            let _ = pixels(platform, window);
            key();
            let _ = pixels(platform, window);
            if events.borrow().iter().any(|event| event == wanted) {
                events.borrow_mut().clear();
                return;
            }
        }
        unreachable!("no Tab stop gave {wanted}: {:?}", events.borrow());
    };
    tab_until(&|| press(window, Key::Return), "convert");
    // A choice has one Tab stop, and the arrow key applies it at once.
    tab_until(&|| press(window, Key::RightArrow), "film_grain value On");
    // Text that no key committed reaches the setting when Advanced closes.
    for _ in 0..40 {
        press(window, Key::Backtab);
        press(window, "9");
        window.global::<Advanced>().invoke_flush();
        if !events.borrow().is_empty() {
            break;
        }
    }
    assert!(
        events.borrow()[0].starts_with("keyint value "),
        "{events:?}"
    );
    // The menu before the first setting holds the preset files.
    events.borrow_mut().clear();
    for key in [Key::Backtab, Key::Return, Key::DownArrow, Key::Return] {
        press(window, key);
        let _ = pixels(platform, window);
    }
    assert_eq!(events.borrow().last().map(String::as_str), Some("save"));
    events.borrow_mut().clear();
    press(window, Key::Tab);
    press(window, "8");
    window.set_advanced_open(false);
    let _ = pixels(platform, window);
    assert_eq!(events.borrow().len(), 1, "{events:?}");
    assert!(events.borrow()[0].contains('8'));
}

fn check_experiment_per_field_invalid_state(window: &AppWindow) {
    let mut session = Session::new(
        AppState::default(),
        Err("no engine".into()),
        Arc::new(|_, _| {}),
        None,
    );
    let _ = session.experiment_input(ExperimentInput::Show, Instant::now());
    studio_app::render_experiment(window, &session);

    let exp = window.global::<Experiment>();
    // With no usable source, plan-problem is true, yet valid default CRF/preset text
    // must NOT be marked invalid.
    assert!(exp.get_plan_problem());
    assert!(
        !exp.get_crfs_invalid() && !exp.get_presets_invalid(),
        "non-field plan blocker must not mark valid CRF or preset fields invalid"
    );

    // Invalid CRF text marks ONLY crfs-invalid, leaving presets valid.
    let _ = session.experiment_input(
        ExperimentInput::Typed("999".into(), "6, 8".into()),
        Instant::now(),
    );
    studio_app::render_experiment(window, &session);
    assert!(exp.get_crfs_invalid() && !exp.get_crfs_error().is_empty());
    assert!(!exp.get_presets_invalid() && exp.get_presets_error().is_empty());

    // Invalid preset text marks ONLY presets-invalid, leaving CRFs valid.
    let _ = session.experiment_input(
        ExperimentInput::Typed("28, 34".into(), "99".into()),
        Instant::now(),
    );
    studio_app::render_experiment(window, &session);
    assert!(!exp.get_crfs_invalid() && exp.get_crfs_error().is_empty());
    assert!(exp.get_presets_invalid() && !exp.get_presets_error().is_empty());
}

#[test]
fn ds08_encode_advanced_and_experiment_ui_invariants() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    check_empty_hero_primary_button_full_width(&platform, &window);
    check_advanced_roving_filter_and_compact_stacking(&platform, &window);
    check_speed_preset_applies_at_once(&platform, &window);
    check_common_settings_from_the_keyboard(&platform, &window);
    check_experiment_per_field_invalid_state(&window);
}
