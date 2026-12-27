// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Advanced editor in compiled Slint with a real engine and Y4M source.
//! The software renderer needs no display. Build the sibling engine first
//! with `cargo build -p studio-engine` in the same profile.

#[path = "advanced/coverage.rs"]
mod coverage;
#[path = "advanced/passes.rs"]
mod passes;

use std::cell::RefCell;

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    self, EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{
    ComponentHandle, EventLoopError, LogicalPosition, LogicalSize, Model, PlatformError, Rgb8Pixel,
    SharedString,
};
use studio_app::engine::ENGINE_NAME;
use studio_app::journal::{self, Journal, JournalState, Loaded};
use studio_app::{Advanced, AppWindow, CommonRow, Palette, Prepared, Studio};
use studio_domain::options::OptionValue;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

type Event = Box<dyn FnOnce() + Send>;

struct Headless {
    window: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
    events: Sender<Event>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.borrow().clone())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.events.clone())))
    }
}

struct Proxy(Sender<Event>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Event) -> Result<(), EventLoopError> {
        self.0
            .send(event)
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn engine() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "Build the engine at {} first.",
        path.display()
    );
    path
}

fn y4m() -> Vec<u8> {
    let mut bytes = b"YUV4MPEG2 W64 H48 F25:1 Ip A1:1 C420jpeg\n".to_vec();
    for sample in [80, 100, 120, 140] {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend([sample; 64 * 48]);
        bytes.extend([128; 2 * 32 * 24]);
    }
    bytes
}

struct Rig {
    studio: Studio,
    events: Receiver<Event>,
    platform: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
    journal: PathBuf,
}

impl Rig {
    fn new(source: PathBuf, journal: PathBuf) -> Self {
        let window = Rc::new(RefCell::new(MinimalSoftwareWindow::new(
            RepaintBufferType::NewBuffer,
        )));
        let (tx, events) = mpsc::channel();
        platform::set_platform(Box::new(Headless {
            window: window.clone(),
            events: tx,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));

        let prepared = Prepared {
            instance: None,
            journal: Some(journal.clone()),
            startup: studio_app::state::Startup::default(),
        };
        Self {
            studio: Self::start(prepared, vec![source]),
            events,
            platform: window,
            journal,
        }
    }

    fn start(prepared: Prepared, sources: Vec<PathBuf>) -> Studio {
        let studio = studio_app::build_with_engine(prepared, sources, Ok(engine()))
            .unwrap_or_else(|error| unreachable!("{error}"));
        studio
            .window()
            .window()
            .set_size(LogicalSize::new(960.0, 680.0));
        studio
            .window()
            .show()
            .unwrap_or_else(|error| unreachable!("{error}"));
        studio
    }

    fn reopen(self, data: &Path, sources: Vec<PathBuf>) -> Self {
        let Self {
            studio,
            events,
            platform,
            ..
        } = self;
        studio
            .window()
            .hide()
            .unwrap_or_else(|error| unreachable!("{error}"));
        drop(studio);
        // Deliver pending callbacks before the next controller starts.
        while let Ok(event) = events.try_recv() {
            event();
        }
        *platform.borrow_mut() = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let studio_app::Opening::Owner(prepared) = studio_app::prepare(Ok(data.to_path_buf()))
        else {
            unreachable!("The previous session must release its journal.");
        };
        Self {
            studio: Self::start(*prepared, sources),
            events,
            platform,
            journal: data.join(journal::FILE_NAME),
        }
    }

    fn window(&self) -> &AppWindow {
        self.studio.window()
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            platform::update_timers_and_animations();
            if done() {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "Timed out waiting for {what}.");
            let wait = platform::duration_until_next_timer_update()
                .unwrap_or(left)
                .min(left)
                .min(Duration::from_millis(20));
            if let Ok(event) = self.events.recv_timeout(wait) {
                event();
            }
        }
    }

    fn saved(&self, what: &str, done: impl Fn(&Journal) -> bool) -> Journal {
        let read = || match journal::load(&self.journal) {
            Loaded::Found(journal) => Some(journal),
            _ => None,
        };
        self.until(what, || read().as_ref().is_some_and(&done));
        read().unwrap_or_else(|| unreachable!("Cannot read the saved settings."))
    }

    fn pixels(&self) -> Vec<slint::Rgb8Pixel> {
        let size = self.window().window().size();
        let width = size.width as usize;
        let mut buffer = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
        self.window().window().request_redraw();
        assert!(self.platform.borrow().draw_if_needed(|renderer| {
            renderer.render(&mut buffer, width);
        }));
        buffer
    }
}

fn keys(window: &AppWindow) -> Vec<String> {
    window
        .get_advanced_options()
        .iter()
        .map(|option| option.key.to_string())
        .collect()
}

fn edit(window: &AppWindow, id: &str, value: &str) {
    assert!(
        window
            .get_advanced_fields()
            .iter()
            .any(|field| field.id == id)
    );
    window.invoke_advanced_edit(id.into(), value.into());
}

fn check_native_width(rig: &Rig) {
    let window = rig.window();
    let native = window.window();
    for (width, compact) in [(640.0, true), (920.0, false), (640.0, true)] {
        let scale = native.scale_factor();
        let height = native.size().to_logical(scale).height;
        let size = LogicalSize::new(width, height);
        native.set_size(size);
        // The controller repeats its fit after the compositor settles.
        let settled = Instant::now() + Duration::from_millis(350);
        rig.until("the resized Advanced layout", || {
            Instant::now() >= settled && window.get_compact_advanced() == compact
        });
        assert_eq!(native.size().width, size.to_physical(scale).width);
        assert_eq!(
            rig.pixels().len(),
            (native.size().width * native.size().height) as usize
        );
    }
}

fn common(window: &AppWindow, option: &str, id: &str) -> CommonRow {
    window
        .global::<Advanced>()
        .get_settings()
        .iter()
        .find(|row| row.option == option && row.field.id == id)
        .unwrap_or_else(|| unreachable!("No common setting {option} {id}."))
}

/// The errors at the common settings after the engine answers.
fn settled_errors(rig: &Rig, what: &str) -> String {
    let window = rig.window();
    rig.until(what, || window.get_advanced_status().is_empty());
    let settings = window.global::<Advanced>().get_settings();
    settings.iter().map(|row| row.error.to_string()).collect()
}

/// Makes every common choice with the real engine, while the option editor is closed.
fn check_common_settings(rig: &Rig) {
    let window = rig.window();
    let settings = window.global::<Advanced>();
    let settled = |what: &str| settled_errors(rig, what);
    rig.until("the resolved keyframe interval", || {
        common(window, "keyint", "value").field.text == "120"
    });
    assert_eq!(settled("the first policy"), "");
    // The first choice removes the override, so it must be the codec default.
    // The engine must accept every choice with the values that Studio starts with.
    for row in settings.get_settings().iter() {
        assert!(!row.modified && !row.nested, "{}", row.field.label);
        let (option, id) = (row.option, row.field.id);
        for (index, choice) in row.field.choices.iter().enumerate() {
            let current = common(window, &option, &id);
            assert_eq!(current.modified, index > 1, "{option} {choice}");
            if index == 0 {
                assert_eq!(current.field.text, choice, "{option}");
                continue;
            }
            settings.invoke_change(option.clone(), id.clone(), choice.clone());
            assert_eq!(settled("a common choice"), "", "{option} {choice}");
            assert_eq!(common(window, &option, &id).field.text, choice);
            assert_eq!(settings.get_changed(), 1);
        }
        settings.invoke_reset(option.clone());
    }
    assert_eq!(
        (settled("the reset"), settings.get_changed()),
        (String::new(), 0)
    );

    check_common_settings_flow(rig);
}

/// The common settings with the keys, a quality step, Undo, a refusal and Convert.
fn check_common_settings_flow(rig: &Rig) {
    let window = rig.window();
    let settings = window.global::<Advanced>();
    let settled = |what: &str| settled_errors(rig, what);

    // The focus stays on the row while the rows of its mode come and go.
    let mode = "value/@mode";
    for _ in 0..40 {
        press_key(window, Key::Tab);
        press_key(window, Key::DownArrow);
        animate(rig);
        if common(window, "rate_control", mode).modified {
            break;
        }
    }
    for wanted in ["Average bitrate", "Constant bitrate", "Fixed quantizer"] {
        press_key(window, Key::DownArrow);
        animate(rig);
        assert_eq!(common(window, "rate_control", mode).field.text, wanted);
    }
    window.invoke_advanced_reset("all".into());
    window.invoke_quality_selected(2);
    settled("the reset after the keys");

    // A quality step ends a bitrate mode. Undo brings the mode back.
    settings.invoke_change("rate_control".into(), mode.into(), "Average bitrate".into());
    settings.invoke_change(
        "rate_control".into(),
        "value/bitrate_kbps".into(),
        "3000".into(),
    );
    assert!(window.get_rate_overridden());
    window.invoke_quality_selected(1);
    assert_eq!((window.get_quality_index(), settings.get_changed()), (1, 0));
    window.invoke_advanced_undo();
    assert_eq!(
        common(window, "rate_control", "value/bitrate_kbps")
            .field
            .text,
        "3000"
    );

    // A refusal of the engine shows at its own row, without the option editor.
    settings.invoke_change(
        "rate_control".into(),
        mode.into(),
        "Constant bitrate".into(),
    );
    settings.invoke_change(
        "rate_control".into(),
        "value/buffer_ms".into(),
        "100".into(),
    );
    settled("the refused buffer");
    assert!(
        !common(window, "rate_control", "value/initial_ms")
            .error
            .is_empty()
    );
    assert!(!window.get_advanced_expert_enabled());
    window.invoke_advanced_reset("all".into());
    assert_eq!(
        (settled("the reset"), settings.get_changed()),
        (String::new(), 0)
    );

    // Convert returns to an invalid value, and the next key goes to that field.
    settings.invoke_change("keyint".into(), "value".into(), "abc".into());
    window.set_advanced_open(false);
    platform::update_timers_and_animations();
    window.invoke_encode_requested();
    animate(rig);
    assert!(window.get_advanced_open() && !window.get_advanced_expert_enabled());
    assert_eq!(settings.get_focus_option(), "keyint");
    press_key(window, "7");
    settings.invoke_flush();
    let row = common(window, "keyint", "value");
    assert!(
        row.field.text.contains('7') && !row.error.is_empty(),
        "{row:?}"
    );
    settings.invoke_reset("keyint".into());
    assert_eq!(settled("the last reset"), "");
}

fn change_key_interval(rig: &Rig) {
    let window = rig.window();
    for query in ["keyint", "Keyframe interval"] {
        window.invoke_advanced_search(query.into());
        assert_eq!(keys(window), ["keyint", "min_keyint"]);
    }
    window.invoke_advanced_select("keyint".into());
    rig.until("the inherited keyframe interval", || {
        !window.get_advanced_effective().is_empty()
    });
    let inherited = window.get_advanced_effective();
    assert_ne!(inherited, "3");
    assert!(
        window
            .get_advanced_fields()
            .iter()
            .any(|field| { field.id == "value/@state" && field.text == "Inherit" })
    );

    edit(window, "value", "0");
    rig.until("the keyframe interval error", || {
        !window.get_advanced_error().is_empty()
    });
    edit(window, "value", "3");
    rig.until("the valid keyframe interval", || {
        window.get_advanced_effective() == "3" && window.get_advanced_error().is_empty()
    });
    assert_eq!(window.get_advanced_origin(), "explicit");
    window.invoke_advanced_search("".into());
    window.invoke_advanced_modified(true);
    assert_eq!(keys(window), ["keyint"]);

    window.invoke_advanced_reset("selected".into());
    assert_eq!(keys(window), Vec::<String>::new());
    assert!(window.get_advanced_can_undo());
    window.invoke_advanced_undo();
    assert_eq!(keys(window), ["keyint"]);
    assert!(window.get_advanced_can_redo());
    window.invoke_advanced_redo();
    assert_eq!(keys(window), Vec::<String>::new());
    window.invoke_advanced_undo();
    window.invoke_advanced_modified(false);
}

fn check_context_edits(rig: &Rig) {
    let window = rig.window();
    let key = "preset.min_block_log2";
    assert!(!keys(window).iter().any(|shown| shown == key));
    window.invoke_advanced_search(key.into());
    assert_eq!(keys(window), [key]);
    window.invoke_advanced_select(key.into());
    edit(window, "value/@all", "4");
    edit(window, "value/key", "3");

    let requested = OptionValue::List([3, 4, 4, 4].map(OptionValue::Integer).to_vec());
    rig.saved("the four frame values", |journal| {
        journal.settings.values.get(key) == Some(&requested)
    });
    edit(window, "value/@frames", "All frames");
    assert!(!window.get_advanced_error().is_empty());
    let current = |id: &str| {
        window
            .get_advanced_fields()
            .iter()
            .find(|field| field.id == id)
            .map(|field| field.text)
    };
    assert_eq!(current("value/key").as_deref(), Some("3"));
    assert_eq!(current("value/base").as_deref(), Some("4"));
    window.invoke_advanced_reset("group".into());
    rig.saved("the group reset", |journal| {
        !journal.settings.values.contains_key(key)
            && journal.settings.values.get("keyint") == Some(&OptionValue::Integer(3))
    });
}

fn check_structural_drafts(rig: &Rig) {
    let window = rig.window();
    window.invoke_advanced_search("rate control".into());
    window.invoke_advanced_select("rate_control".into());
    edit(window, "value/@mode", "constant_qp");
    edit(window, "value/qp", "abc");
    assert!(!window.get_advanced_error().is_empty());
    edit(window, "value/@mode", "crf");
    rig.until("the valid CRF mode", || {
        window.get_advanced_error().is_empty()
            && window
                .get_advanced_fields()
                .iter()
                .any(|field| field.id == "value/crf")
    });
    window.invoke_advanced_reset("selected".into());

    window.invoke_advanced_search("tiles".into());
    window.invoke_advanced_select("tiles".into());
    edit(window, "value/@mode", "explicit");
    edit(window, "value/widths/@add", "");
    edit(window, "value/widths/@add", "");
    edit(window, "value/widths/1", "abc");
    edit(window, "value/widths/@remove0", "");
    assert!(
        window
            .get_advanced_fields()
            .iter()
            .any(|field| { field.id == "value/widths/0" && field.text == "abc" })
    );
    window.invoke_encode_requested();
    assert_eq!(window.get_advanced_focus_field(), "value/widths/0");
    assert!(window.get_can_encode());
    edit(window, "value/widths/@remove0", "");
    rig.until("the removed invalid list entry", || {
        window.get_advanced_error().is_empty()
    });
    window.invoke_advanced_reset("selected".into());
}

fn check_nested_error_focus(rig: &Rig) {
    let window = rig.window();
    window.invoke_advanced_search("rate control".into());
    window.invoke_advanced_select("rate_control".into());
    edit(window, "value/@mode", "constant_qp");
    edit(window, "value/qp", "300");
    window.invoke_advanced_search("keyint".into());
    rig.until("the quantizer field error focus", || {
        window.get_advanced_selected() == "rate_control"
            && window.get_advanced_focus_field() == "value/qp"
            && !window.get_advanced_error().is_empty()
    });
    assert!(keys(window).iter().any(|option| option == "rate_control"));
    window.invoke_advanced_reset("selected".into());
    rig.until("the rate control reset", || {
        window.get_advanced_error().is_empty()
    });
}

/// Text that no key committed keeps its raw meaning, and never outlives its control.
fn check_uncommitted_text(rig: &Rig) {
    let window = rig.window();
    let settings = window.global::<Advanced>();
    let columns = |window: &AppWindow| common(window, "tiles", "value/cols_log2").field.text;
    settings.invoke_change("tiles".into(), "value/@mode".into(), "Grid".into());
    // The option editor shows the logarithm, and the common list the count.
    settings.invoke_draft("tiles".into(), "value/cols_log2".into(), "2".into());
    settings.invoke_flush();
    assert_eq!(columns(window), "4");
    settings.invoke_reset("tiles".into());

    // A quality step and Undo take the control of the bitrate away.
    for (text, undo) in [("abc", false), ("700", false), ("abc", true), ("700", true)] {
        let average = "Average bitrate";
        settings.invoke_change("rate_control".into(), "value/@mode".into(), average.into());
        if text == "abc" {
            settings.invoke_change(
                "rate_control".into(),
                "value/bitrate_kbps".into(),
                text.into(),
            );
            let row = common(window, "rate_control", "value/bitrate_kbps");
            assert!(row.field.text == text && !row.error.is_empty());
        } else {
            settings.invoke_draft(
                "rate_control".into(),
                "value/bitrate_kbps".into(),
                text.into(),
            );
        }
        if undo {
            while common(window, "rate_control", "value/@mode").modified {
                window.invoke_advanced_undo();
            }
        } else {
            window.invoke_quality_selected(1);
        }
        assert!(!common(window, "rate_control", "value/@mode").modified);
        settings.invoke_flush();
        assert_eq!(settled_errors(rig, "the quality"), "", "{text} {undo}");
        settings.invoke_change("rate_control".into(), "value/@mode".into(), average.into());
        let row = common(window, "rate_control", "value/bitrate_kbps");
        assert!(
            row.error.is_empty() && row.field.text != "abc",
            "{text} {undo}"
        );
        settings.invoke_reset("rate_control".into());
    }
}

fn check_invalid_submission(rig: &Rig, source: &Path) {
    let window = rig.window();
    edit(window, "value", "abc");
    window.invoke_advanced_search("tile groups".into());
    window.set_advanced_open(false);
    platform::update_timers_and_animations();
    window.invoke_encode_requested();
    rig.until("the invalid field to reopen", || {
        window.get_advanced_open()
            && window.get_advanced_selected() == "keyint"
            && window.get_advanced_focus_field() == "value"
    });
    assert!(keys(window).iter().any(|option| option == "keyint"));
    assert!(!window.get_advanced_error().is_empty());
    assert!(
        window
            .get_advanced_fields()
            .iter()
            .any(|field| field.id == "value" && field.text == "abc")
    );
    assert!(window.get_can_encode());
    assert!(!source.with_extension("ivf").exists());
    edit(window, "value", "3");
    rig.until("the corrected keyframe interval", || {
        window.get_advanced_error().is_empty()
    });
}

fn source_fixture(dir: &Path) -> PathBuf {
    let source = dir.join("advanced.y4m");
    fs::write(&source, y4m()).unwrap_or_else(|e| unreachable!("{e}"));
    source
}

#[test]
fn advanced_edits_and_submits_the_displayed_policy() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("studio-app-advanced-{}", std::process::id())));
    fs::create_dir(&scratch.0).unwrap_or_else(|e| unreachable!("{e}"));
    let source = source_fixture(&scratch.0);
    let rig = Rig::new(source.clone(), scratch.0.join(journal::FILE_NAME));
    let window = rig.window();
    rig.saved("the source probe", |journal| {
        journal
            .items
            .first()
            .is_some_and(|item| item.facts.is_some())
    });
    rig.until("the Convert action", || window.get_can_encode());
    let simple = rig.pixels();
    window.set_advanced_open(true);
    rig.until("the option catalog", || !keys(window).is_empty());
    assert!(simple != rig.pixels(), "The window did not show Advanced.");
    check_common_settings(&rig);
    window.set_advanced_expert_enabled(true);
    rig.until("every option", || keys(window).len() > 100);
    check_cut_setting_row_keeps_scroll(&rig);
    check_native_width(&rig);
    coverage::check_catalog(&rig).unwrap_or_else(|error| unreachable!("{error}"));
    coverage::check_explicit_values(&rig);

    change_key_interval(&rig);
    check_context_edits(&rig);
    check_nested_error_focus(&rig);
    check_structural_drafts(&rig);
    check_uncommitted_text(&rig);

    window.invoke_advanced_search("keyint".into());
    window.invoke_advanced_select("keyint".into());
    let original_preset = window.get_preset();
    let next_preset = 10;
    assert_ne!(original_preset, next_preset);
    // One edit applies the preset. A later rate factor and Undo keep it.
    window.invoke_preset_edited(next_preset);
    assert_eq!(window.get_preset(), next_preset);
    let original_crf = window.get_crf();
    window.invoke_crf_edited(original_crf + 1);
    assert_eq!(window.get_preset(), next_preset);
    window.invoke_advanced_undo();
    assert_eq!(
        (window.get_preset(), window.get_crf()),
        (next_preset, original_crf)
    );
    rig.until("the new preset", || {
        window.get_preset() == next_preset && window.get_advanced_effective() == "3"
    });
    let edited = rig.saved("the custom settings", |journal| {
        i32::from(journal.settings.base.preset.get()) == next_preset
            && journal.settings.values.get("keyint") == Some(&OptionValue::Integer(3))
    });

    window.set_advanced_open(false);
    platform::update_timers_and_animations();
    assert_eq!(window.global::<Advanced>().get_changed(), 1);
    window.set_advanced_open(true);
    rig.until("the restored validated interval", || {
        window.get_advanced_effective() == "3"
            && window.get_advanced_error().is_empty()
            && window.get_advanced_status().is_empty()
    });
    assert!(window.get_can_encode());
    check_invalid_submission(&rig, &source);
    window.invoke_encode_requested();
    let completed = rig.saved("the encode to finish", |journal| {
        journal.items.first().is_some_and(|item| {
            matches!(
                &item.state,
                JournalState::Completed { .. }
                    | JournalState::Failed { .. }
                    | JournalState::Lost { .. }
            )
        })
    });
    let item = &completed.items[0];
    let JournalState::Completed { job, report } = &item.state else {
        unreachable!("The encode did not complete. {:?}", item.state);
    };
    assert_eq!(report.frames, 4);
    assert_eq!(job.settings, edited.settings);
    let interval = item
        .attempt_policy
        .iter()
        .find(|option| option.key == "keyint")
        .unwrap_or_else(|| unreachable!("The job must record its keyframe interval."));
    assert_eq!(interval.requested, Some(OptionValue::Integer(3)));
    assert_eq!(interval.value, OptionValue::Integer(3));
    assert_eq!(interval.origin, OptionValue::Choice("explicit".into()));
    let output = fs::read(source.with_extension("ivf")).unwrap_or_default();
    assert_eq!(output.get(0..4), Some(&b"DKIF"[..]));
    assert_eq!(output.get(8..12), Some(&b"AV02"[..]));
    assert_eq!(u64::try_from(output.len()), Ok(report.bytes));
    assert_eq!(fs::read(source).unwrap_or_default(), y4m());
    passes::workflow(rig, &scratch.0).unwrap_or_else(|error| unreachable!("{error}"));
}

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

/// The spinner turns until the work ends, and the work needs its events.
fn animate(rig: &Rig) {
    rig.until("the animations to end", || {
        let _ = rig.pixels();
        !rig.window().window().has_active_animations()
    });
}

fn press_key(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    let native = window.window();
    native.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    native.dispatch_event(WindowEvent::KeyReleased { text });
}

fn focus_ring(rig: &Rig) -> Option<(usize, usize, usize, usize)> {
    let width = rig.window().window().size().width as usize;
    let spots: Vec<(usize, usize)> = rig
        .pixels()
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == RING)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    Some((
        spots.iter().map(|s| s.0).min()?,
        spots.iter().map(|s| s.1).min()?,
        spots.iter().map(|s| s.0).max()?,
        spots.iter().map(|s| s.1).max()?,
    ))
}

/// Tabs to the single roving `AdvancedEditor` option-list Tab stop, verifies
/// `DownArrow` moves to `options[1]`, and verifies one `Tab` exits directly
/// into the detail pane (`DS01-013`).
fn focus_roving_option_list(rig: &Rig, options: &[String]) {
    let window = rig.window();
    let mut found = false;
    for _ in 0..64 {
        press_key(window, Key::Tab);
        animate(rig);
        let Some(r) = focus_ring(rig) else {
            continue;
        };
        let w = r.2.saturating_sub(r.0);
        let h = r.3.saturating_sub(r.1);
        if (140..=184).contains(&w) && (24..=80).contains(&h) {
            press_key(window, Key::DownArrow);
            animate(rig);
            if window.get_advanced_selected() == options[1] {
                found = true;
                break;
            }
        }
    }
    assert!(
        found,
        "could not Tab to the AdvancedEditor roving option list and step with DownArrow"
    );

    // DS01-013: Pressing Tab once exits the entire 30+ option index directly
    // into the detail pane (to the right of the index), and Backtab returns.
    let row1_ring = focus_ring(rig).unwrap_or_else(|| unreachable!("SettingRow 1 focus ring"));
    press_key(window, Key::Tab);
    animate(rig);
    let detail_ring = focus_ring(rig).unwrap_or_else(|| unreachable!("detail pane focus ring"));
    assert!(
        detail_ring.0 >= row1_ring.2.saturating_sub(4),
        "DS01-013: one Tab from option list must exit to detail pane, row={row1_ring:?}, next={detail_ring:?}"
    );
    press_key(window, Key::Backtab);
    animate(rig);
}

/// `SettingRow` uses a single roving Tab stop with arrow navigation (`DS01-013`),
/// keeps `-3px` outset focus rings, preserves scroll when clicking a partially
/// cut row (`#223`), and keeps live focus across compact `460x540` stacking.
fn check_cut_setting_row_keeps_scroll(rig: &Rig) {
    let window = rig.window();
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let options = keys(window);
    assert!(options.len() >= 4, "need at least 4 options in catalog");
    window.invoke_advanced_select(options[0].clone().into());
    rig.until("first option selected", || {
        window.get_advanced_selected() == options[0]
    });
    animate(rig);

    focus_roving_option_list(rig, &options);
    // Focus the next row and return so both rows are already inside the outer
    // ScrollView before measuring coordinates.
    press_key(window, Key::DownArrow);
    rig.until("pre-scroll options[2]", || {
        window.get_advanced_selected() == options[2]
    });
    animate(rig);
    press_key(window, Key::UpArrow);
    rig.until("pre-scroll back to options[1]", || {
        window.get_advanced_selected() == options[1]
    });
    animate(rig);

    let full = focus_ring(rig).unwrap_or_else(|| unreachable!("SettingRow 1 focus ring"));
    let full_height = full.3 - full.1;
    let native = window.window();
    let wheel = |delta: i32| {
        #[allow(clippy::cast_precision_loss)]
        native.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new((full.0 + 24) as f32, (full.1 + 10) as f32),
            delta_x: 0.0,
            delta_y: delta as f32,
        });
    };

    // Scroll content up in small steps until the top edge of `index-scroll`
    // clips SettingRow 1 while at least 12 px of its bottom remain visible.
    let mut steps = 0_i32;
    let mut cut = full;
    for _ in 0..40 {
        wheel(-8);
        steps += 1;
        if let Some(now) = focus_ring(rig)
            && (now.3 - now.1) < full_height.saturating_sub(4)
            && (now.3 - now.1) >= 12
        {
            cut = now;
            break;
        }
    }
    assert!(
        (cut.3 - cut.1) < full_height.saturating_sub(4) && (cut.3 - cut.1) >= 12,
        "index-scroll did not cut SettingRow 1: full={full:?}, cut={cut:?}"
    );

    // Scroll back, move focus to SettingRow 2 below it via DownArrow, then restore the exact cut.
    wheel(8 * steps);
    press_key(window, Key::DownArrow);
    rig.until("second option selected", || {
        window.get_advanced_selected() == options[2]
    });
    animate(rig);
    wheel(-8 * steps);
    animate(rig);
    let ring_next_before =
        focus_ring(rig).unwrap_or_else(|| unreachable!("SettingRow 2 focus ring"));

    // Click the visible bottom slice of cut SettingRow 1 (inset past the -3px outset FocusRing).
    #[allow(clippy::cast_precision_loss)]
    let position = LogicalPosition::new((cut.0 + 24) as f32, (cut.3 - 8) as f32);
    native.dispatch_event(WindowEvent::PointerMoved { position });
    native.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    animate(rig);
    assert_eq!(
        window.get_advanced_selected(),
        options[1],
        "clicking cut SettingRow 1 did not select it"
    );

    // DownArrow advances from focused SettingRow 1 right back to visible SettingRow 2;
    // its focus ring sits at the exact same pixel if index-scroll stayed still (#223).
    press_key(window, Key::DownArrow);
    rig.until("returned to options[2]", || {
        window.get_advanced_selected() == options[2]
    });
    animate(rig);
    assert_eq!(
        focus_ring(rig),
        Some(ring_next_before),
        "index-scroll scrolled when clicking cut SettingRow 1"
    );
    // Scroll back to the top so later checks start from the default scroll position.
    wheel(8 * steps);
    animate(rig);

    // Native AccessKit Action::Focus (FocusReason::PointerClick) targeting a
    // SettingRow PressFocus node must focus that row and accept keyboard input.
    check_accesskit_focus_setting_row(rig, &options[0]);

    check_compact_stacked_preserves_focus(rig, &options);
}

/// Resizing `AdvancedEditor` across its compact stacking threshold (`600x540`
/// side-by-side <-> `460x540` stacked) keeps the option index full-width above
/// the detail pane without recreating controls or losing keyboard focus.
fn check_compact_stacked_preserves_focus(rig: &Rig, options: &[String]) {
    let window = rig.window();
    window.invoke_advanced_select(options[0].clone().into());
    rig.until("options[0] selected for compact check", || {
        window.get_advanced_selected() == options[0]
    });
    window.window().set_size(LogicalSize::new(600.0, 540.0));
    animate(rig);

    // Tab onto the side-by-side option index at 600x540 (compact-advanced is true,
    // AdvancedEditor width > 420px so index is 184px wide).
    let mut focused = false;
    for _ in 0..64 {
        press_key(window, Key::Tab);
        animate(rig);
        if let Some(r) = focus_ring(rig)
            && r.0 < 60
            && (140..=184).contains(&r.2.saturating_sub(r.0))
            && (24..=80).contains(&r.3.saturating_sub(r.1))
        {
            focused = true;
            break;
        }
    }
    assert!(focused, "could not Tab to SettingRow 0 at 600x540");

    // Narrow to minimum 460x540: AdvancedEditor stacks full-width without losing focus.
    window.window().set_size(LogicalSize::new(460.0, 540.0));
    animate(rig);
    let compact_ring =
        focus_ring(rig).unwrap_or_else(|| unreachable!("compact SettingRow focus ring"));
    assert!(
        compact_ring.2.saturating_sub(compact_ring.0) > 260,
        "DS01-013: compact 460x540 AdvancedEditor must stack option index full-width, got {compact_ring:?}"
    );
    press_key(window, Key::DownArrow);
    rig.until("DownArrow works after compact resize without Tab", || {
        window.get_advanced_selected() == options[1]
    });

    // Widen back to 600x540: side-by-side resumes while preserving focus on options[1].
    window.window().set_size(LogicalSize::new(600.0, 540.0));
    animate(rig);
    let side_ring =
        focus_ring(rig).unwrap_or_else(|| unreachable!("side-by-side SettingRow focus ring"));
    assert!(
        side_ring.2.saturating_sub(side_ring.0) <= 184,
        "widening to 600x540 must restore 184px side-by-side index while preserving focus, got {side_ring:?}"
    );
    window.window().set_size(LogicalSize::new(960.0, 680.0));
    animate(rig);
}

fn find_accessible_item(
    root: &slint::private_unstable_api::re_exports::ItemRc,
    match_label: &impl Fn(&str) -> bool,
) -> Option<slint::private_unstable_api::re_exports::ItemRc> {
    use slint::private_unstable_api::re_exports::AccessibleStringProperty;
    if root.is_visible()
        && root
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| match_label(label.as_str()))
    {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(item) = child {
        if let Some(found) = find_accessible_item(&item, match_label) {
            return Some(found);
        }
        child = item.next_sibling();
    }
    None
}

fn check_accesskit_focus_setting_row(rig: &Rig, target_key: &str) {
    use slint::private_unstable_api::re_exports::{FocusReason, ItemRc, WindowInner};
    let window = rig.window();
    assert_ne!(
        window.get_advanced_selected().as_str(),
        target_key,
        "target SettingRow {target_key} should start unselected"
    );
    let inner = WindowInner::from_pub(window.window());
    let root = ItemRc::new_root(
        inner
            .try_component()
            .unwrap_or_else(|| unreachable!("window root component")),
    );
    let suffix = format!(", {target_key}");
    let row = find_accessible_item(&root, &|label| label.contains(&suffix))
        .unwrap_or_else(|| unreachable!("accessible SettingRow for {target_key}"));
    inner.set_focus_item(&row, true, FocusReason::PointerClick);
    animate(rig);
    press_key(window, Key::Return);
    rig.until("AccessKit-focused SettingRow selection", || {
        window.get_advanced_selected().as_str() == target_key
    });
}
