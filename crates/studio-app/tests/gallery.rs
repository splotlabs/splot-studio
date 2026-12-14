// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Headless integration tests for the developer-only component gallery and all
//! shared Splot Studio UI primitives (`ui/controls.slint`, `ui/tokens.slint`,
//! `ui/focus.slint`).
//!
//! Runs on Slint's `MinimalSoftwareWindow`, so no display server is required.

use std::rc::Rc;

use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};

#[allow(missing_docs, clippy::all, clippy::pedantic)]
mod gallery_ui {
    slint::slint! {
        #[edition = "1.19"]
        #[style = "native"]
        export { GalleryWindow, Palette } from "../examples/gallery/gallery.slint";
    }
}

use gallery_ui::{GalleryWindow, Palette};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

const LIGHT_RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
const DARK_RING: Rgb8Pixel = Rgb8Pixel::new(0x5E, 0xE7, 0xFF);

fn press(window: &GalleryWindow, key: impl Into<SharedString>) {
    let text = key.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn render(
    platform: &MinimalSoftwareWindow,
    window: &GalleryWindow,
    width: u32,
    height: u32,
) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (width * height) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width as usize);
    });
    buffer
}

fn count_color(pixels: &[Rgb8Pixel], color: Rgb8Pixel) -> usize {
    pixels.iter().filter(|&&p| p == color).count()
}

fn verify_themes_and_viewports(platform: &MinimalSoftwareWindow, window: &GalleryWindow) {
    // 1. Light theme focus ring + deterministic software render.
    window
        .global::<Palette>()
        .set_color_scheme(ColorScheme::Light);
    window.invoke_focus_action();
    let light_a = render(platform, window, 1180, 1080);
    let light_b = render(platform, window, 1180, 1080);
    assert!(
        count_color(&light_a, LIGHT_RING) > 0,
        "Light focus ring (#0B72A8) did not render on focused ActionButton"
    );
    assert!(
        light_a == light_b,
        "Gallery render with freeze-motion=true was not pixel-deterministic"
    );

    // 2. Dark theme focus ring.
    window
        .global::<Palette>()
        .set_color_scheme(ColorScheme::Dark);
    window.invoke_focus_action();
    let dark = render(platform, window, 1180, 1080);
    assert!(
        count_color(&dark, DARK_RING) > 0,
        "Dark focus ring (#5EE7FF) did not render on focused ActionButton"
    );

    // 3. Compact viewport (460x540) in both themes.
    window.window().set_size(PhysicalSize::new(460, 540));
    window.invoke_focus_action();
    let compact_dark = render(platform, window, 460, 540);
    assert!(
        count_color(&compact_dark, DARK_RING) > 0,
        "Dark focus ring did not render at compact 460x540 viewport"
    );
    window
        .global::<Palette>()
        .set_color_scheme(ColorScheme::Light);
    let compact_light = render(platform, window, 460, 540);
    assert!(
        count_color(&compact_light, LIGHT_RING) > 0,
        "Light focus ring did not render at compact 460x540 viewport"
    );

    // 4. Non-default 1.5x DPI scale factor.
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    window.window().set_size(PhysicalSize::new(1770, 1620));
    window.invoke_focus_action();
    let hidpi = render(platform, window, 1770, 1620);
    assert!(
        count_color(&hidpi, LIGHT_RING) > 0,
        "Focus ring did not render at 1.5x DPI scale"
    );

    // Restore 1.0x scale and standard desktop size for interaction checks.
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.window().set_size(PhysicalSize::new(1180, 1080));
    let _ = render(platform, window, 1180, 1080);
}

fn verify_keyboard_invariants(window: &GalleryWindow) {
    // ActionButton keyboard activation, busy suppression, disabled suppression.
    window.invoke_focus_action();
    press(window, Key::Return);
    assert_eq!(window.get_action_clicks(), 1);

    window.invoke_focus_busy_action();
    press(window, Key::Return);
    press(window, " ");
    assert_eq!(
        window.get_busy_clicks(),
        0,
        "busy ActionButton must not invoke clicked"
    );

    window.invoke_focus_disabled_action();
    press(window, Key::Return);
    press(window, " ");
    assert_eq!(
        window.get_disabled_clicks(),
        0,
        "disabled ActionButton must not invoke clicked"
    );

    // Segmented keyboard traversal (Left, End, Home).
    assert_eq!(window.get_quality_index(), 1);
    window.invoke_focus_segmented();
    press(window, Key::LeftArrow);
    assert_eq!(window.get_quality_index(), 0);
    press(window, Key::End);
    assert_eq!(window.get_quality_index(), 2);
    press(window, Key::Home);
    assert_eq!(window.get_quality_index(), 0);
}

fn verify_text_and_check_fields(platform: &MinimalSoftwareWindow, window: &GalleryWindow) {
    // TextField: explicit keyboard focus shows FocusRing, typing/accepted works,
    // pointer click focuses for typing WITHOUT showing FocusRing, and
    // read-only/disabled ignore input.
    window.invoke_focus_default_field();
    let field_kb_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&field_kb_frame, LIGHT_RING) > 0,
        "keyboard-focused TextField must show FocusRing"
    );
    press(window, "2");
    press(window, Key::Return);
    assert_eq!(window.get_last_accepted(), window.get_field_default());
    assert!(
        window.get_field_default().contains('2'),
        "editable TextField did not accept typed character"
    );

    window.invoke_focus_action();
    let _ = render(platform, window, 1180, 1080);
    let field_pos = LogicalPosition::new(
        window.get_default_field_center_x(),
        window.get_default_field_center_y(),
    );
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved {
        position: field_pos,
    });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: field_pos,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: field_pos,
        button: PointerEventButton::Left,
    });
    let field_click_frame = render(platform, window, 1180, 1080);
    assert_eq!(
        count_color(&field_click_frame, LIGHT_RING),
        0,
        "pointer-clicked TextField must not show FocusRing"
    );
    press(window, "7");
    assert!(
        window.get_field_default().contains('7'),
        "pointer-clicked TextField did not receive typing focus"
    );
    // Calling focus-input() while the field already holds pointer focus must
    // immediately reveal the keyboard focus ring.
    window.invoke_focus_default_field();
    let refocus_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&refocus_frame, LIGHT_RING) > 0,
        "focus-input() must show FocusRing even when TextField already has pointer focus"
    );
}

fn verify_hovered_text_field_focus_and_click(
    platform: &MinimalSoftwareWindow,
    window: &GalleryWindow,
) {
    // Tabbing into TextField while the pointer hovers over it must still show
    // the keyboard focus ring, preserve it across non-pointer text/cursor and
    // selection updates, and then clear it on a left click while placing the
    // caret at the clicked position.
    window.invoke_focus_segmented();
    let _ = render(platform, window, 1180, 1080);
    let native = window.window();
    let field_start = LogicalPosition::new(
        window.get_default_field_left_x() + 9.0,
        window.get_default_field_center_y(),
    );
    native.dispatch_event(WindowEvent::PointerMoved {
        position: field_start,
    });
    press(window, Key::Tab);
    let hover_tab_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&hover_tab_frame, LIGHT_RING) > 0,
        "Tabbing into a hovered TextField must show FocusRing"
    );
    let len = i32::try_from(window.get_field_default().len()).unwrap_or(0);
    window.invoke_select_default_field_range(len, len);
    let _ = render(platform, window, 1180, 1080);
    window.set_field_default("clip_1080p.y4m".into());
    let clamped_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&clamped_frame, LIGHT_RING) > 0,
        "Non-key text/cursor update on hovered TextField must preserve FocusRing"
    );
    window.invoke_select_default_field_range(0, 4);
    let selection_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&selection_frame, LIGHT_RING) > 0,
        "Accessibility/programmatic selection change on hovered TextField must preserve FocusRing"
    );
    let before_click = window.get_field_default().to_string();
    native.dispatch_event(WindowEvent::PointerPressed {
        position: field_start,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: field_start,
        button: PointerEventButton::Left,
    });
    let tab_then_click_frame = render(platform, window, 1180, 1080);
    assert_eq!(
        count_color(&tab_then_click_frame, LIGHT_RING),
        0,
        "Clicking inside a keyboard-focused TextField must clear FocusRing"
    );
    press(window, "8");
    assert_eq!(
        window.get_field_default().as_str(),
        format!("8{before_click}"),
        "Tab-then-click must collapse selection, place caret at start, and insert without replacing"
    );
    // Right-clicking an unfocused TextField's padding must transfer focus to
    // that field (without showing FocusRing) before opening its context menu.
    window.invoke_focus_action();
    let _ = render(platform, window, 1180, 1080);
    let field_padding = LogicalPosition::new(
        window.get_default_field_left_x() + 3.0,
        window.get_default_field_center_y(),
    );
    native.dispatch_event(WindowEvent::PointerMoved {
        position: field_padding,
    });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: field_padding,
        button: PointerEventButton::Right,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: field_padding,
        button: PointerEventButton::Right,
    });
    let _ = render(platform, window, 1180, 1080);
    // Dismiss the opened context menu popup so focus returns to its parent focus target.
    press(window, Key::Escape);
    let right_click_frame = render(platform, window, 1180, 1080);
    assert_eq!(
        count_color(&right_click_frame, LIGHT_RING),
        0,
        "Right-clicking TextField padding must not show FocusRing"
    );
    press(window, "9");
    assert!(
        window.get_field_default().contains('9'),
        "Right-clicking unfocused TextField padding must transfer editing focus to the field"
    );
    // Move pointer away so hover state does not linger into subsequent checks.
    native.dispatch_event(WindowEvent::PointerExited);
}

fn verify_readonly_disabled_and_check_fields(window: &GalleryWindow) {
    let readonly_before = window.get_field_readonly();
    window.invoke_focus_readonly_field();
    press(window, "x");
    assert_eq!(
        window.get_field_readonly(),
        readonly_before,
        "read-only TextField must ignore typed input"
    );

    let disabled_before = window.get_field_disabled();
    window.invoke_focus_disabled_field();
    press(window, "x");
    assert_eq!(
        window.get_field_disabled(),
        disabled_before,
        "disabled TextField must ignore typed input"
    );

    // CheckField unchecked -> checked -> unchecked transitions via Space, and
    // pointer click clears keyboard FocusRing.
    assert!(!window.get_check_unchecked());
    window.invoke_focus_check();
    press(window, " ");
    assert!(window.get_check_unchecked());
    press(window, " ");
    assert!(!window.get_check_unchecked());
}

fn verify_ds2_controls(platform: &MinimalSoftwareWindow, window: &GalleryWindow) {
    // CheckField pointer click clears keyboard FocusRing.
    window.invoke_focus_check();
    let check_kb = render(platform, window, 1180, 1080);
    assert!(
        count_color(&check_kb, LIGHT_RING) > 0,
        "keyboard-focused CheckField must show FocusRing"
    );
    let check_pos = LogicalPosition::new(window.get_check_center_x(), window.get_check_center_y());
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved {
        position: check_pos,
    });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: check_pos,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: check_pos,
        button: PointerEventButton::Left,
    });
    assert!(window.get_check_unchecked());
    let check_click = render(platform, window, 1180, 1080);
    assert_eq!(
        count_color(&check_click, LIGHT_RING),
        0,
        "pointer-clicked CheckField must clear keyboard FocusRing"
    );
    native.dispatch_event(WindowEvent::PointerExited);

    // SelectField keyboard selection (Down / Up / Home / End).
    assert_eq!(window.get_format_index(), 0);
    window.invoke_focus_select_field();
    press(window, Key::DownArrow);
    assert_eq!(window.get_format_index(), 1);
    press(window, Key::UpArrow);
    assert_eq!(window.get_format_index(), 0);
    press(window, Key::End);
    assert_eq!(window.get_format_index(), 1);
    press(window, Key::Home);
    assert_eq!(window.get_format_index(), 0);

    // NumberStepper keyboard stepping, direct numeric entry, and min/max clamping.
    assert_eq!(window.get_crf_value(), 20);
    window.invoke_focus_number_stepper();
    press(window, Key::UpArrow);
    assert_eq!(window.get_crf_value(), 21);
    press(window, Key::DownArrow);
    assert_eq!(window.get_crf_value(), 20);
    press(window, Key::PageUp);
    assert_eq!(window.get_crf_value(), 25);
    press(window, Key::PageDown);
    assert_eq!(window.get_crf_value(), 20);
    window.invoke_select_number_stepper_all();
    press(window, "4");
    press(window, "2");
    press(window, Key::Return);
    assert_eq!(
        window.get_crf_value(),
        42,
        "NumberStepper must accept direct numeric entry"
    );
    window.invoke_select_number_stepper_all();
    press(window, "9");
    press(window, "9");
    press(window, "9");
    press(window, Key::Return);
    assert_eq!(
        window.get_crf_value(),
        63,
        "NumberStepper must clamp direct entry at maximum"
    );
    window.invoke_select_number_stepper_all();
    press(window, "0");
    press(window, Key::Return);
    assert_eq!(
        window.get_crf_value(),
        1,
        "NumberStepper must clamp direct entry at minimum"
    );

    // MultilineTextField keyboard focus + typing.
    window.invoke_focus_multiline_field();
    let notes_kb = render(platform, window, 1180, 1080);
    assert!(
        count_color(&notes_kb, LIGHT_RING) > 0,
        "keyboard-focused MultilineTextField must show FocusRing"
    );
    press(window, "!");
    assert!(
        window.get_notes_text().contains('!'),
        "MultilineTextField did not accept typed input"
    );
}

fn verify_dialog_containment(platform: &MinimalSoftwareWindow, window: &GalleryWindow) {
    // Destructive modal dialog: safe Cancel initial focus, Return -> Cancel,
    // Escape -> Cancel, Tab + Space -> Confirm, Tab containment past Confirm,
    // and focus restoration to Open Dialog on close.
    window.invoke_open_dialog();
    let dialog_frame = render(platform, window, 1180, 1080);
    assert!(window.get_dialog_open());
    assert!(
        count_color(&dialog_frame, LIGHT_RING) > 0,
        "Destructive modal did not render safe initial focus ring on Cancel"
    );
    press(window, Key::Return);
    assert!(!window.get_dialog_open());
    assert_eq!(window.get_dialog_cancels(), 1);
    assert_eq!(window.get_dialog_confirms(), 0);

    window.invoke_open_dialog();
    let _ = render(platform, window, 1180, 1080);
    press(window, Key::Escape);
    assert!(!window.get_dialog_open());
    assert_eq!(window.get_dialog_cancels(), 2);
    assert_eq!(window.get_dialog_confirms(), 0);

    window.invoke_open_dialog();
    let _ = render(platform, window, 1180, 1080);
    press(window, Key::Tab);
    press(window, " ");
    assert!(!window.get_dialog_open());
    assert_eq!(window.get_dialog_cancels(), 2);
    assert_eq!(window.get_dialog_confirms(), 1);

    // Tabbing past Confirm stays trapped inside PopupWindow so Escape still
    // cancels and returns focus to the Open Dialog trigger button.
    window.invoke_open_dialog();
    let _ = render(platform, window, 1180, 1080);
    press(window, Key::Tab);
    press(window, Key::Tab);
    press(window, Key::Escape);
    assert!(!window.get_dialog_open());
    assert_eq!(window.get_dialog_cancels(), 3);
    let restored_frame = render(platform, window, 1180, 1080);
    assert!(
        count_color(&restored_frame, LIGHT_RING) > 0,
        "Closing the dialog must restore keyboard focus ring to Open Dialog"
    );
    press(window, Key::Return);
    assert!(
        window.get_dialog_open(),
        "Restored focus on Open Dialog should re-open the dialog on Return"
    );
    window.invoke_close_dialog();
    assert!(!window.get_dialog_open());
}

fn verify_motion_freeze_determinism(platform: &MinimalSoftwareWindow, window: &GalleryWindow) {
    window.set_freeze_motion(true);
    let base_pass1 = render(platform, window, 1180, 1080);
    let base_pass2 = render(platform, window, 1180, 1080);
    assert_eq!(
        base_pass1, base_pass2,
        "GalleryWindow with Motion.freeze=true must render byte-identically across passes"
    );

    window.invoke_open_dialog();
    let dialog_pass1 = render(platform, window, 1180, 1080);
    assert_ne!(
        dialog_pass1, base_pass1,
        "GalleryWindow DialogCard must visibly render when opened under Motion.freeze=true"
    );
    window.invoke_close_dialog();
    window.invoke_open_dialog();
    let dialog_pass2 = render(platform, window, 1180, 1080);
    assert_eq!(
        dialog_pass1, dialog_pass2,
        "GalleryWindow DialogCard with Motion.freeze=true must settle identically on frame 0"
    );
    window.invoke_close_dialog();
}

#[test]
fn gallery_primitives_themes_viewports_and_keyboard_invariants() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));

    let window = GalleryWindow::new().unwrap_or_else(|e| unreachable!("{e}"));
    window.set_freeze_motion(true);
    window.window().set_size(PhysicalSize::new(1180, 1080));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    verify_themes_and_viewports(&platform, &window);
    verify_keyboard_invariants(&window);
    verify_text_and_check_fields(&platform, &window);
    verify_hovered_text_field_focus_and_click(&platform, &window);
    verify_readonly_disabled_and_check_fields(&window);
    verify_ds2_controls(&platform, &window);
    verify_dialog_containment(&platform, &window);
    verify_motion_freeze_determinism(&platform, &window);
}
