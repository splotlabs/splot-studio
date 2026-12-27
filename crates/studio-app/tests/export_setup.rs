// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The compiled Analyze export form, the real worker, and a writable journal.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString, VecModel,
};
use studio_app::analysis::{Document, Input as AnalysisInput};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::export_setup::Draft;
use studio_app::journal::{self, Loaded, Writer};
use studio_app::preview::{self, Dirty};
use studio_app::recovery::{RealDisk, recover};
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, DecodeExport, ExportPurpose, ExportSourceRow};
use studio_domain::preview::PictureBox;
use studio_domain::protocol::Event;

const CLIP: &[u8] = include_bytes!(
    "../../studio-engine/tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
);

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Rig {
    session: Rc<RefCell<Session>>,
    rx: Receiver<(Route, Delivery)>,
    prepared: bool,
    saved: bool,
}

impl Rig {
    fn wait(&mut self, ready: impl Fn(&Session) -> bool) -> Result<(), Box<dyn std::error::Error>> {
        self.wait_observing(ready, |_| {})
    }

    fn wait_observing(
        &mut self,
        ready: impl Fn(&Session) -> bool,
        mut observe: impl FnMut(&Delivery),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready(&self.session.borrow()) {
            let (route, delivery) = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            observe(&delivery);
            self.prepared |= matches!(&delivery, Delivery::Event(e) if matches!(e.body, Event::ExportPrepared { .. }));
            self.saved |= matches!(
                (&route, &delivery),
                (Route::ExportSaved(_), Delivery::JournalSaved(Ok(())))
            );
            self.session
                .borrow_mut()
                .deliver(route, delivery, Instant::now());
        }
        Ok(())
    }
}

fn press(window: &AppWindow, key: Key) {
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn wire_window(window: &AppWindow, rig: &Rig, destination: PathBuf, target: ExportPurpose) {
    let export = window.global::<DecodeExport>();
    let draft = Rc::new(RefCell::new(None::<Draft>));
    export.on_open({
        let window = window.as_weak();
        let draft = draft.clone();
        let session = rig.session.clone();
        move |purpose| {
            if purpose != target {
                return;
            }
            let session = session.borrow();
            let pending = session
                .export_draft(purpose)
                .unwrap_or_else(|error| unreachable!("{error}"));
            let window = window
                .upgrade()
                .unwrap_or_else(|| unreachable!("The window closed."));
            pending.render(&window);
            *draft.borrow_mut() = Some(pending);
            window.invoke_show_export_setup();
        }
    });
    export.on_cancel({
        let window = window.as_weak();
        move || {
            if let Some(window) = window.upgrade() {
                window.invoke_close_export_setup();
            }
        }
    });
    export.on_choose_destination({
        let window = window.as_weak();
        let session = rig.session.clone();
        move |form| {
            let pending = draft
                .borrow_mut()
                .take()
                .unwrap_or_else(|| unreachable!("The form did not open."));
            // Supply a real destination without opening the OS picker in the headless test.
            let plan = pending
                .plan(&form)
                .unwrap_or_else(|error| unreachable!("{error}"));
            let mut session = session.borrow_mut();
            session.export_start(plan.requests(&destination));
            assert_eq!(session.export_notice(), None);
            assert!(session.export_checking() && session.export_active());
            let window = window
                .upgrade()
                .unwrap_or_else(|| unreachable!("The window closed."));
            window.invoke_close_export_setup();
        }
    });
}

fn open_frame(source: PathBuf, journal_path: PathBuf) -> Result<Rig, Box<dyn std::error::Error>> {
    let mut rig = open_document(source, journal_path)?;
    rig.wait(|session| session.export_frame_source().is_some() && !session.analysis().waiting())?;
    Ok(rig)
}

fn export_rig(journal_path: PathBuf) -> Result<Rig, Box<dyn std::error::Error>> {
    let engine = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        engine.is_file(),
        "Build studio-engine in the same profile first."
    );
    let state = match journal::load(&journal_path) {
        Loaded::Missing => AppState::default(),
        Loaded::Found(queue) => AppState::new(Startup {
            recovered: Some(recover(queue, &RealDisk)),
            problem: None,
            graphics: None,
        }),
        _ => return Err("Cannot restore the export queue.".into()),
    };
    let journal = Writer::spawn(journal_path, |_| {})?;
    let (tx, rx) = mpsc::channel();
    let session = Session::new(
        state,
        Ok(engine),
        Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        }),
        Some(journal),
    );
    Ok(Rig {
        session: Rc::new(RefCell::new(session)),
        rx,
        prepared: false,
        saved: false,
    })
}

fn open_document(
    source: PathBuf,
    journal_path: PathBuf,
) -> Result<Rig, Box<dyn std::error::Error>> {
    let mut rig = export_rig(journal_path)?;
    {
        let mut session = rig.session.borrow_mut();
        session.dispatch(
            Intent::WorkspaceRequested(Workspace::Analyze),
            Instant::now(),
        );
        session.analysis_input(AnalysisInput::Open(vec![source]));
        session.preview_input(preview::Input::Resized {
            stage: PictureBox::clamped(716, 240),
            thumb: PictureBox::clamped(64, 36),
        });
    }
    rig.wait(|session| {
        session
            .analysis()
            .shown()
            .and_then(Document::summary)
            .is_some()
    })?;
    Ok(rig)
}

#[test]
fn a_keyboard_selected_frame_exports_through_the_journal_and_worker()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("studio-export-ui-{}", std::process::id())));
    std::fs::create_dir(&scratch.0)?;
    let source = scratch.0.join("decoded samples.ivf");
    std::fs::write(&source, CLIP)?;
    let journal_path = scratch.0.join("queue.json");
    let mut rig = open_frame(source.clone(), journal_path.clone())?;

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))?;
    let window = studio_app::new_window()?;
    window.window().set_size(LogicalSize::new(800.0, 680.0));
    window.show()?;
    {
        let session = rig.session.borrow();
        studio_app::render(&window, session.state(), Instant::now());
        studio_app::render_analysis(&window, session.analysis());
        studio_app::render_preview(
            &window,
            session.state(),
            session.preview(),
            Dirty {
                picture: true,
                view: true,
                thumbs: false,
            },
        );
    }
    let export = window.global::<DecodeExport>();
    export.set_can_frame(true);
    export.set_can_start(true);
    let destination = scratch.0.join("output.yuv");
    wire_window(&window, &rig, destination.clone(), ExportPurpose::Frame);
    for _ in 0..48 {
        press(&window, Key::Tab);
        press(&window, Key::Return);
        if window.get_export_open() {
            break;
        }
    }
    assert!(window.get_export_open());
    assert_eq!(export.get_purpose(), ExportPurpose::Frame);
    assert!(export.get_frame_details().contains("10-bit"));
    press(&window, Key::Tab);
    press(&window, Key::Return);
    assert!(!window.get_export_open());
    rig.wait(|session| !session.export_checking())?;
    assert_eq!(rig.session.borrow().export_notice(), None);
    studio_app::render_jobs(&window, &rig.session.borrow().jobs());
    assert!(window.get_jobs().iter().any(|job| job.kind == "Export raw"));
    assert!(!destination.exists());

    rig.wait(|session| !session.export_active())?;
    assert!(rig.prepared && rig.saved);
    studio_app::render_jobs(&window, &rig.session.borrow().jobs());
    let row = window
        .get_jobs()
        .iter()
        .find(|job| job.kind == "Export raw")
        .unwrap_or_else(|| unreachable!("No export row."));
    assert_eq!(row.state, "Completed");
    assert_eq!(row.detail.lines().next(), Some("Exported 1 frame."));
    assert!(row.detail.contains("output.yuv.layout.json"));
    assert_eq!(std::fs::metadata(destination)?.len(), 36_984);
    let layout = std::fs::read(scratch.0.join("output.yuv.layout.json"))?;
    let layout = serde_json::from_slice::<serde_json::Value>(&layout)?;
    assert_eq!(layout["frames"], 1);
    assert_eq!(layout["outputs"][0]["ordinal"], 0);
    assert_eq!(layout["frame_bytes"], 36_984);
    assert_eq!(layout["sample_format"]["bit_depth"], 10);
    assert_eq!(layout["endianness"], "little");
    assert_eq!(std::fs::read(source)?, CLIP);
    assert!(std::fs::read_to_string(journal_path)?.contains("output.yuv"));
    check_benchmark(&scratch, &platform, &window, &mut rig)?;
    check_compact_export_setup_scrollable_dialog(&platform, &window);
    rig.session.borrow_mut().shutdown()?;
    let queue = scratch.0.join("queue.json");
    assert!(matches!(journal::load(&queue),Loaded::Found(j) if j.version==36));
    check_replaced_source(&scratch, &window)?;
    let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&queue)?)?;
    data["version"] = 35.into();
    std::fs::write(&queue, serde_json::to_vec(&data)?)?;
    assert!(!matches!(journal::load(&queue), Loaded::Found(_)));
    check_extract(&scratch, &window)?;
    check_case(&scratch, &window)?;
    check_mismatch(&scratch, &window)
}

fn check_benchmark(
    scratch: &Scratch,
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    rig: &mut Rig,
) -> Result<(), Box<dyn std::error::Error>> {
    rig.session.borrow_mut().start_hello(
        studio_domain::protocol::BuildIdentity {
            name: "export-test".into(),
            version: "0".into(),
        },
        Instant::now(),
    );
    rig.wait(|s| s.state().capabilities().is_some())?;
    let path = scratch.0.join("benchmark.json");
    wire_window(window, rig, path.clone(), ExportPurpose::Benchmark);
    rig.prepared = false;
    rig.saved = false;
    let export = window.global::<DecodeExport>();
    export.invoke_open(ExportPurpose::Benchmark);
    assert!(window.get_export_open());
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); 800 * 680];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, 800);
    });
    let stages =
        find_popup_item_bounds(window, "Measure decoder stages").ok_or("Missing stage checkbox")?;
    click_bounds_center(window, stages);
    let confirm =
        find_popup_item_bounds(window, "Choose Destination").ok_or("Missing destination button")?;
    click_bounds_center(window, confirm);
    assert!(!window.get_export_open());
    let mut response = None;
    rig.wait_observing(|s| !s.export_active(), |delivery| {
        if matches!(delivery,Delivery::Event(e) if matches!(e.body,Event::ExportStage {stage:studio_domain::export::ExportStage::Decoding})) {
            let start = Instant::now();
            window.invoke_show_jobs();
            press(window,Key::Tab);
            window.window().request_redraw();
            platform.draw_if_needed(|renderer| {
                renderer.render(&mut buffer,800);
                response = Some(start.elapsed());
            });
            window.invoke_close_jobs();
        }
    })?;
    eprintln!(
        "Jobs open, Tab and software draw during decode {:?}",
        response.ok_or("Missing redraw")?
    );
    assert!(rig.saved && rig.prepared);
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    let row = window
        .get_jobs()
        .iter()
        .find(|row| row.kind == "Decode benchmark")
        .ok_or("Missing benchmark")?;
    assert_eq!(row.state, "Completed", "{}", row.detail);
    assert!(row.detail.contains("Median") && row.detail.contains("5 runs"));
    let bytes = std::fs::read_to_string(path)?;
    assert!(!bytes.contains("decoded samples"));
    let report: serde_json::Value = serde_json::from_str(&bytes)?;
    assert!(row.detail.contains("Stage report"));
    assert_eq!(
        report["stage_profile"]["on"]["captures"][0]["status"],
        "complete"
    );
    assert_eq!(
        report["settings"]["profile"]["codec_revision"],
        report["build"]["codec"]
    );
    assert_eq!(report["settings"]["sink"], "null");
    assert_eq!(report["settings"]["threads"], 1);
    assert_eq!(report["runs"].as_array().map(Vec::len), Some(5));
    check_results(scratch, window, rig, &report)
}

fn check_results(
    scratch: &Scratch,
    window: &AppWindow,
    rig: &mut Rig,
    report: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let index = window
        .get_jobs()
        .iter()
        .position(|row| row.can_benchmark)
        .ok_or("Missing results")?;
    let view = window.global::<studio_app::BenchmarkResults>();
    rig.session.borrow_mut().open_benchmark(index);
    assert!(rig.session.borrow().benchmark_busy());
    rig.session.borrow_mut().close_benchmark();
    rig.session.borrow_mut().open_benchmark(index);
    rig.wait(|s| !s.benchmark_busy())?;
    rig.session.borrow().render_benchmark(window);
    assert!(view.get_ready(), "{}", view.get_message());
    let capture = &report["stage_profile"]["on"]["captures"][0];
    let recorded = &capture["recorded"];
    let time = |value: &serde_json::Value| value.as_u64().map(studio_app::present::jobs::time_text);
    let value = |facts: slint::ModelRc<studio_app::Fact>, label: &str| {
        facts
            .iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value.to_string())
    };
    assert_eq!(
        value(view.get_totals(), "Calls"),
        recorded["calls"].as_u64().map(studio_app::present::count)
    );
    for (label, key) in [
        ("All calls", "inclusive_ns"),
        ("Without overlaps", "covered_ns"),
    ] {
        assert_eq!(value(view.get_totals(), label), time(&recorded[key]));
    }
    let top = capture["rows"]
        .as_array()
        .ok_or("No rows")?
        .iter()
        .max_by_key(|row| row["time"]["inclusive_ns"].as_u64())
        .ok_or("Empty capture")?;
    let displayed = view.get_hot().row_data(0).ok_or("No hot spot")?;
    assert!(
        displayed
            .detail
            .contains(&time(&top["time"]["inclusive_ns"]).ok_or("No time")?)
    );
    let added = report["stage_profile"]["median_delta_ns"]
        .as_i64()
        .ok_or("No added time")?;
    assert!(
        value(view.get_observer(), "Added time").is_some_and(
            |text| text.contains(&studio_app::present::jobs::time_text(added.unsigned_abs()))
        )
    );
    compare_repeat(scratch, window, rig, report)?;
    change_during_visit(window, rig, Change::Locating)?;
    rig.session.borrow_mut().visit_benchmark(0);
    rig.wait(|s| !s.benchmark_busy() && !s.analysis().waiting())?;
    rig.session.borrow().render_benchmark(window);
    assert!(!view.get_active(), "{}", view.get_message());
    let session = rig.session.borrow();
    let selected = session
        .analysis()
        .shown()
        .and_then(Document::selected)
        .ok_or("No frame selected")?;
    let studio_domain::analysis::Element::Obu { obu } = &selected.row.element else {
        return Err("Wrong element".into());
    };
    let unit = obu.packet.ok_or("Missing packet")?;
    let mut header = 32;
    for _ in 0..unit {
        header += 12 + usize::try_from(u32::from_le_bytes(CLIP[header..header + 4].try_into()?))?;
    }
    let relative = obu.header.offset - u64::try_from(header + 12)?;
    assert!(
        displayed
            .location
            .ends_with(&format!("unit {unit}, byte {relative}")),
        "{} vs {unit} + {relative}",
        displayed.location
    );
    drop(session);
    rig.session.borrow_mut().open_benchmark(index);
    rig.wait(|s| !s.benchmark_busy())?;
    change_during_visit(window, rig, Change::AfterStop)
}

fn check_replaced_source(
    scratch: &Scratch,
    window: &AppWindow,
) -> Result<(), Box<dyn std::error::Error>> {
    // Windows protects the open source against writes until the workers exit.
    std::fs::write(scratch.0.join("decoded samples.ivf"), b"replacement")?;
    let mut rig = export_rig(scratch.0.join("queue.json"))?;
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    let index = window
        .get_jobs()
        .iter()
        .position(|row| row.can_benchmark)
        .ok_or("Missing restored benchmark")?;
    let view = window.global::<studio_app::BenchmarkResults>();
    rig.session.borrow_mut().open_benchmark(index);
    rig.wait(|s| !s.benchmark_busy())?;
    rig.session.borrow().render_benchmark(window);
    assert!(view.get_ready(), "{}", view.get_message());
    rig.session.borrow_mut().visit_benchmark(0);
    rig.wait(|s| !s.benchmark_busy())?;
    rig.session.borrow().render_benchmark(window);
    assert!(
        view.get_message().contains("source changed"),
        "{}",
        view.get_message()
    );
    rig.session.borrow_mut().close_benchmark();
    rig.session.borrow_mut().shutdown()?;
    Ok(())
}

fn check_extract(scratch: &Scratch, window: &AppWindow) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = include_bytes!("../../studio-engine/tests/inspect/fixtures/c16-closure-8.ivf");
    let source = scratch.0.join("original.ivf");
    std::fs::write(&source, bytes)?;
    let queue = scratch.0.join("extract-queue.json");
    let mut rig = open_frame(source.clone(), queue.clone())?;
    rig.session
        .borrow_mut()
        .preview_input(preview::Input::Seek(2));
    rig.wait(|s| {
        s.preview()
            .view()
            .picture
            .is_some_and(|p| p.header.frame == 2)
            && !s.analysis().waiting()
    })?;
    for input in [
        AnalysisInput::EvidenceView(4),
        AnalysisInput::PreviewExtraction,
    ] {
        rig.session.borrow_mut().analysis_input(input);
        rig.wait(|s| !s.analysis().waiting())?;
    }
    let (doc, plan) = rig
        .session
        .borrow()
        .extraction()
        .map(|(id, p)| (id, p.clone()))
        .ok_or("Missing preview")?;
    let summary = studio_app::export_setup::extract_summary(&plan).ok_or("Missing target")?;
    assert!(summary.contains("Picture #3 · IVF · 8-bit"));
    let destination = scratch.0.join("clip.ivf");
    rig.session
        .borrow_mut()
        .export_extract(doc + 1, &plan, &destination);
    assert!(!rig.session.borrow().export_active());
    assert!(rig.session.borrow().export_notice().is_some());
    check_failed_save(&mut rig, window, &queue, &scratch.0.join("blocked.ivf"))?;
    rig.prepared = false;
    rig.saved = false;
    window.on_confirm_extract({
        let session = rig.session.clone();
        let path = destination.clone();
        move || {
            session.borrow_mut().export_extract(doc, &plan, &path);
        }
    });
    window.invoke_show_extract(summary.into());
    press(window, Key::Tab);
    press(window, Key::Return);
    assert!(rig.session.borrow().export_checking());
    rig.wait(|s| !s.export_active())?;
    assert!(rig.prepared && rig.saved);
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    let row = window
        .get_jobs()
        .iter()
        .find(|job| job.kind == "Extract AV2" && job.detail.contains("clip.ivf"))
        .ok_or("Missing extract job")?;
    assert_eq!(row.state, "Completed", "{}", row.detail);
    assert!(row.detail.contains("Source output 3 maps to output 3"));
    assert!(row.detail.contains("clip.ivf.mapping.json"));
    assert_eq!(std::fs::read(destination)?, bytes);
    assert_eq!(std::fs::read(source)?, bytes);
    let mapping = std::fs::read(scratch.0.join("clip.ivf.mapping.json"))?;
    let mapping: serde_json::Value = serde_json::from_slice(&mapping)?;
    assert_eq!(mapping["mapping"][2]["requested"], true);
    rig.session.borrow_mut().shutdown()?;
    assert!(matches!(journal::load(&queue), Loaded::Found(j) if j.version == 32));
    let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&queue)?)?;
    data["version"] = 31.into();
    std::fs::write(&queue, serde_json::to_vec(&data)?)?;
    assert!(!matches!(journal::load(&queue), Loaded::Found(_)));
    Ok(())
}

fn check_failed_save(
    rig: &mut Rig,
    window: &AppWindow,
    queue: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;

    let (doc, plan) = rig
        .session
        .borrow()
        .extraction()
        .map(|(id, p)| (id, p.clone()))
        .ok_or("Missing preview")?;
    rig.session
        .borrow_mut()
        .export_extract(doc, &plan, destination);
    let backup = queue.with_extension("backup");
    let mut started = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (route, delivery) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
        let mut failed = false;
        match (&route, &delivery) {
            (Route::ExportSaved(_), Delivery::JournalSaved(result)) if !started => {
                result.as_ref().map_err(Clone::clone)?;
                // Block replacement of the journal before the worker prepares its files.
                fs::rename(queue, &backup)?;
                fs::create_dir(queue)?;
                started = true;
            }
            (Route::ExportSaved(_), Delivery::JournalSaved(result)) => {
                assert!(result.is_err());
                fs::remove_dir(queue)?;
                fs::rename(&backup, queue)?;
                failed = true;
            }
            (_, Delivery::Event(event)) if matches!(event.body, Event::ExportPrepared { .. }) => {
                rig.prepared = true;
            }
            _ => {}
        }
        rig.session
            .borrow_mut()
            .deliver(route, delivery, Instant::now());
        if failed {
            break;
        }
    }
    assert!(rig.prepared);
    rig.wait(|s| !s.export_active())?;
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    assert!(
        window
            .get_jobs()
            .iter()
            .any(|row| row.state == "Failed"
                && row.detail.contains("could not save the export queue"))
    );
    for file in fs::read_dir(destination.parent().ok_or("No output folder")?)? {
        let name = file?.file_name();
        assert!(
            !name.to_string_lossy().contains("blocked.ivf"),
            "{}",
            name.display()
        );
    }
    Ok(())
}

fn find_popup_item_bounds(
    window: &AppWindow,
    label_substring: &str,
) -> Option<(f32, f32, f32, f32)> {
    fn visit(item: &ItemRc, target: &str) -> Option<(f32, f32, f32, f32)> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| label.contains(target))
        {
            let rect = item.geometry();
            let start = item.map_to_native_window(rect.origin);
            let end = item.map_to_native_window(rect.max());
            if end.x > start.x && end.y > start.y {
                return Some((start.x, start.y, end.x, end.y));
            }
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
    let inner = WindowInner::from_pub(window.window());
    for popup in inner.active_popups().iter() {
        let root = ItemRc::new_root(popup.component.clone());
        if let Some(bounds) = visit(&root, label_substring) {
            return Some(bounds);
        }
    }
    None
}

fn render_compact_460x540(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.window().request_redraw();
    let mut buf = vec![Rgb8Pixel::default(); 460 * 540];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, 460);
    });
}

fn click_bounds_center(window: &AppWindow, bounds: (f32, f32, f32, f32)) {
    let center = LogicalPosition::new(
        f32::midpoint(bounds.0, bounds.2),
        f32::midpoint(bounds.1, bounds.3),
    );
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved { position: center });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: center,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: center,
        button: PointerEventButton::Left,
    });
}

fn wire_compact_export_callbacks(
    window: &AppWindow,
    export: &DecodeExport<'_>,
) -> (Rc<RefCell<usize>>, Rc<RefCell<usize>>) {
    let cancels = Rc::new(RefCell::new(0_usize));
    let chooses = Rc::new(RefCell::new(0_usize));
    export.on_cancel({
        let weak = window.as_weak();
        let cancels = cancels.clone();
        move || {
            *cancels.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.invoke_close_export_setup();
            }
        }
    });
    export.on_choose_destination({
        let weak = window.as_weak();
        let chooses = chooses.clone();
        move |_| {
            *chooses.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.invoke_close_export_setup();
            }
        }
    });
    (cancels, chooses)
}

fn check_compact_export_setup_scrollable_dialog(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let export = window.global::<DecodeExport>();
    let (cancels, chooses) = wire_compact_export_callbacks(window, &export);

    let rows: Vec<ExportSourceRow> = (1..=5)
        .map(|i| ExportSourceRow {
            name: format!("stream-{i}.ivf").into(),
            path: format!("/media/batch/stream-{i}.ivf").into(),
            selected: i <= 2,
            depth: 1,
            chroma: 2,
        })
        .collect();
    export.set_purpose(ExportPurpose::Video);
    export.set_sources(Rc::new(VecModel::from(rows)).into());
    export.set_selected_count(2);
    export.set_notice(SharedString::from(
        "Output folder check: existing files will not be overwritten during batch export.",
    ));
    export.set_busy(false);
    export.set_checking(false);

    window.window().set_size(PhysicalSize::new(460, 540));
    window.invoke_show_export_setup();
    assert!(window.get_export_open());
    render_compact_460x540(platform, window);
    render_compact_460x540(platform, window);

    let card = find_popup_item_bounds(window, "Export Decoded Video")
        .unwrap_or_else(|| unreachable!("ExportSetup DialogCard must be visible at 460x540"));
    assert!(
        card.0 >= 0.0 && card.2 <= 460.0 && card.1 >= 0.0 && card.3 <= 540.0,
        "ExportSetup DialogCard must fit inside 460x540 viewport, got {card:?}"
    );

    let cancel_bounds = find_popup_item_bounds(window, "Cancel")
        .unwrap_or_else(|| unreachable!("Cancel footer button must be visible at 460x540"));
    let folder_bounds = find_popup_item_bounds(window, "Choose Folder…")
        .unwrap_or_else(|| unreachable!("Choose Folder… footer button must be visible at 460x540"));
    for (name, b) in [("Cancel", cancel_bounds), ("Choose Folder…", folder_bounds)] {
        assert!(
            b.0 >= 0.0 && b.2 <= 460.0 && b.1 >= 0.0 && b.3 <= 540.0,
            "ExportSetup footer {name} clipped outside 460x540: {b:?}"
        );
    }

    // ScrollContainer must scroll the multi-source form while keeping footer buttons pinned.
    let first_source_before = find_popup_item_bounds(window, "Export stream-1.ivf")
        .unwrap_or_else(|| unreachable!("first ExportSourceRow inside ScrollContainer"));
    let scroll_pos = LogicalPosition::new(
        f32::midpoint(card.0, card.2),
        f32::midpoint(first_source_before.3, cancel_bounds.1),
    );
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: scroll_pos,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: scroll_pos,
            delta_x: 0.0,
            delta_y: -360.0,
        });
    render_compact_460x540(platform, window);
    let notice_after = find_popup_item_bounds(
        window,
        "Output folder check: existing files will not be overwritten during batch export.",
    )
    .unwrap_or_else(|| {
        unreachable!("bottom InlineNotice must scroll into view inside ScrollContainer")
    });
    assert!(
        notice_after.1 >= card.1 && notice_after.3 <= cancel_bounds.1,
        "scrolled ExportSetup InlineNotice must sit cleanly above the pinned footer, got {notice_after:?} (cancel={cancel_bounds:?})"
    );
    let cancel_after = find_popup_item_bounds(window, "Cancel")
        .unwrap_or_else(|| unreachable!("Cancel after scroll"));
    assert!(
        (cancel_after.1 - cancel_bounds.1).abs() < 1.0,
        "ExportSetup footer must remain pinned outside ScrollContainer while scrolling"
    );

    check_benchmark_hides_layer_filter(platform, window);
    click_bounds_center(window, folder_bounds);
    assert_eq!(*chooses.borrow(), 1);
    assert!(!window.get_export_open());

    // Single-source ("Choose Destination…"): Tab+Return activates export, and Escape dismisses.
    export.set_selected_count(1);
    window.invoke_show_export_setup();
    render_compact_460x540(platform, window);
    assert!(
        find_popup_item_bounds(window, "Choose Destination…").is_some(),
        "single-selected ExportSetup must show Choose Destination… footer button"
    );
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(
        *chooses.borrow(),
        2,
        "Tab+Return in ExportSetup must activate Choose Destination…"
    );
    assert!(!window.get_export_open());

    window.invoke_show_export_setup();
    render_compact_460x540(platform, window);
    let before_cancel = *cancels.borrow();
    press(window, Key::Escape);
    assert_eq!(*cancels.borrow(), before_cancel + 1);
    assert!(!window.get_export_open());
}

fn check_benchmark_hides_layer_filter(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let export = window.global::<DecodeExport>();
    let layer = find_popup_item_bounds(window, "Export one layer")
        .unwrap_or_else(|| unreachable!("Missing layer filter"));
    click_bounds_center(window, layer);
    render_compact_460x540(platform, window);
    assert!(find_popup_item_bounds(window, "Extended").is_some());
    export.set_purpose(ExportPurpose::Benchmark);
    render_compact_460x540(platform, window);
    assert!(find_popup_item_bounds(window, "Export one layer").is_none());
    assert!(find_popup_item_bounds(window, "Extended").is_none());
    export.set_purpose(ExportPurpose::Video);
    render_compact_460x540(platform, window);
}

fn check_case(scratch: &Scratch, window: &AppWindow) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = [1, 8, 2, 8, 0, 1, 8];
    let source = scratch.0.join("private.obu");
    std::fs::write(&source, bytes)?;
    let queue = scratch.0.join("case-queue.json");
    let mut rig = open_document(source.clone(), queue.clone())?;
    rig.wait(|s| !s.analysis().waiting())?;
    for input in [
        AnalysisInput::Validate,
        AnalysisInput::EvidenceRule("trailing-bits/missing-one-bit".into()),
        AnalysisInput::EvidencePick(0),
    ] {
        rig.session.borrow_mut().analysis_input(input);
        rig.wait(|s| !s.analysis().waiting())?;
    }
    let view = window.global::<studio_app::References>();
    studio_app::export_setup::render_reduction(window, &rig.session.borrow());
    studio_app::render_analysis(window, rig.session.borrow().analysis());
    let analysis = window.global::<studio_app::Analysis>();
    assert!(
        view.get_can_reduce(),
        "tab {} · {} · {} · sources {}",
        analysis.get_evidence_tab(),
        analysis.get_findings_status(),
        analysis.get_evidence_copy(),
        rig.session.borrow().export_sources().len()
    );
    check_interrupted_preview(&mut rig, window)?;
    rig.session.borrow_mut().preview_reduction();
    rig.wait(|s| {
        studio_app::export_setup::render_reduction(window, s);
        !view.get_reducing()
    })?;
    assert!(view.get_case_ready(), "{}", view.get_reduction_status());
    let (request, preview) = rig
        .session
        .borrow()
        .reduction_preview()
        .map(|(r, p)| (r.clone(), p.clone()))
        .ok_or("Missing case")?;
    let (_, name, summary) = studio_app::export_setup::case_summary(&request, &preview);
    assert_eq!(name, "malformed");
    assert!(summary.contains("Units 0–1"));
    let destination = scratch.0.join("malformed.obu");
    window.on_confirm_extract({
        let session = rig.session.clone();
        let path = destination.clone();
        move || {
            session
                .borrow_mut()
                .export_reproducer(request.clone(), preview.clone(), &path);
        }
    });
    window.invoke_show_extract(summary.clone().into());
    press(window, Key::Return);
    assert!(
        !window.get_extract_open()
            && !destination.exists()
            && !rig.session.borrow().export_active()
    );
    window.invoke_show_extract(summary.into());
    press(window, Key::Tab);
    press(window, Key::Return);
    assert!(rig.session.borrow().export_checking());
    rig.wait(|s| !s.export_active())?;
    assert!(rig.saved && rig.prepared);
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    let row = window
        .get_jobs()
        .iter()
        .find(|job| job.kind == "Malformed case")
        .ok_or("Missing case job")?;
    assert_eq!(row.state, "Completed", "{}", row.detail);
    assert_eq!(std::fs::read(destination)?, &bytes[..5]);
    assert_eq!(std::fs::read(source)?, bytes);
    rig.session.borrow_mut().shutdown()?;
    assert!(matches!(journal::load(&queue),Loaded::Found(j) if j.version==33));
    let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&queue)?)?;
    data["version"] = 32.into();
    std::fs::write(&queue, serde_json::to_vec(&data)?)?;
    assert!(!matches!(journal::load(&queue), Loaded::Found(_)));
    Ok(())
}

fn check_mismatch(scratch: &Scratch, window: &AppWindow) -> Result<(), Box<dyn std::error::Error>> {
    use studio_app::compare::{Input, Status};
    use studio_domain::compare::Side;
    let bytes = include_bytes!("../../studio-engine/tests/inspect/fixtures/c16-closure-8.ivf");
    let mut rig = export_rig(scratch.0.join("comparison-queue.json"))?;
    rig.session.borrow_mut().dispatch(
        Intent::WorkspaceRequested(Workspace::Compare),
        Instant::now(),
    );
    for name in ["private-a.ivf", "private-b.ivf"] {
        let path = scratch.0.join(name);
        std::fs::write(&path, bytes)?;
        rig.session
            .borrow_mut()
            .compare_dropped(path, Instant::now());
    }
    rig.wait(|s| matches!(s.compare().status(), Status::Ready(_)))?;
    for input in [Input::Grain(false), Input::Offset(1)] {
        rig.session
            .borrow_mut()
            .compare_input(input, Instant::now());
    }
    rig.session.borrow_mut().find_first_difference();
    rig.wait(|s| s.first_difference().is_some())?;
    rig.session
        .borrow_mut()
        .analyze_mismatch(Side::B, Instant::now());
    rig.session
        .borrow_mut()
        .preview_input(preview::Input::Resized {
            stage: PictureBox::clamped(716, 240),
            thumb: PictureBox::clamped(64, 36),
        });
    rig.wait(|s| {
        s.preview()
            .view()
            .viewer
            .reading
            .is_some_and(|(point, color)| color.code(point.plane) == Some(128))
            && !s.analysis().waiting()
    })?;
    for input in [
        AnalysisInput::EvidenceView(4),
        AnalysisInput::PreviewExtraction,
    ] {
        rig.session.borrow_mut().analysis_input(input);
        rig.wait(|s| !s.analysis().waiting())?;
    }
    let view = window.global::<studio_app::References>();
    studio_app::export_setup::render_reduction(window, &rig.session.borrow());
    assert!(
        view.get_can_reduce(),
        "Missing sample preview. {:?}",
        rig.session.borrow().extraction()
    );
    rig.session.borrow_mut().preview_reduction();
    rig.wait(|s| s.reduction_preview().is_some())?;
    let (request, preview) = rig
        .session
        .borrow()
        .reduction_preview()
        .map(|(r, p)| (r.clone(), p.clone()))
        .ok_or("Missing sample case")?;
    let (_, name, summary) = studio_app::export_setup::case_summary(&request, &preview);
    assert_eq!(name, "mismatch");
    assert!(summary.contains("A 136 · B 128"));
    let destination = scratch.0.join("mismatch.ivf");
    rig.session
        .borrow_mut()
        .export_reproducer(request, preview, &destination);
    rig.wait(|s| !s.export_active())?;
    assert!(rig.saved && rig.prepared);
    let mut expected = bytes[..341].to_vec();
    expected[24] = 2;
    assert_eq!(std::fs::read(destination)?, expected);
    let report = std::fs::read_to_string(scratch.0.join("mismatch.ivf.mapping.json"))?;
    assert!(!report.contains("private-"));
    let value: serde_json::Value = serde_json::from_str(&report)?;
    assert_eq!(value["predicate"]["sample"]["b"], 128);
    assert_eq!(value["case_target"], 1);
    #[cfg(unix)]
    check_replaced_reference(&mut rig, scratch, window)?;
    rig.session.borrow_mut().shutdown()?;
    Ok(())
}

// Windows denies replacement while the verified handle is open.
#[cfg(unix)]
fn check_replaced_reference(
    rig: &mut Rig,
    scratch: &Scratch,
    window: &AppWindow,
) -> Result<(), Box<dyn std::error::Error>> {
    let (request, preview) = rig
        .session
        .borrow()
        .reduction_preview()
        .map(|(r, p)| (r.clone(), p.clone()))
        .ok_or("Missing sample case")?;
    let destination = scratch.0.join("changed.ivf");
    rig.session
        .borrow_mut()
        .export_reproducer(request, preview, &destination);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (route, delivery) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
        let ready = matches!(&delivery, Delivery::Event(e) if matches!(e.body, Event::ExportPublishReady { .. }));
        if ready {
            let reference = scratch.0.join("private-a.ivf");
            let replacement = scratch.0.join("replacement.ivf");
            let modified = std::fs::metadata(&reference)?.modified()?;
            std::fs::copy(&reference, &replacement)?;
            std::fs::File::options()
                .write(true)
                .open(&replacement)?
                .set_modified(modified)?;
            std::fs::rename(replacement, reference)?;
        }
        rig.session
            .borrow_mut()
            .deliver(route, delivery, Instant::now());
        if ready {
            break;
        }
    }
    rig.wait(|s| !s.export_active())?;
    studio_app::render_jobs(window, &rig.session.borrow().jobs());
    assert!(
        window
            .get_jobs()
            .iter()
            .any(|row| row.state == "Failed" && row.detail.contains("comparison file changed"))
    );
    assert!(!destination.exists());
    assert!(!scratch.0.join("changed.ivf.mapping.json").exists());
    Ok(())
}

fn check_interrupted_preview(
    rig: &mut Rig,
    window: &AppWindow,
) -> Result<(), Box<dyn std::error::Error>> {
    let view = window.global::<studio_app::References>();
    rig.session.borrow_mut().preview_reduction();
    rig.session.borrow_mut().deliver(
        Route::Reduction(1),
        Delivery::Ended(studio_app::engine::Ending {
            error: None,
            exit: "worker lost".into(),
        }),
        Instant::now(),
    );
    studio_app::export_setup::render_reduction(window, &rig.session.borrow());
    assert!(!view.get_reducing() && !view.get_case_ready());
    rig.session.borrow_mut().preview_reduction();
    rig.session.borrow_mut().stop_reduction();
    rig.wait(|s| {
        studio_app::export_setup::render_reduction(window, s);
        !view.get_reducing()
    })?;
    assert!(!view.get_case_ready() && !rig.prepared);
    Ok(())
}

fn compare_repeat(
    scratch: &Scratch,
    window: &AppWindow,
    rig: &mut Rig,
    report: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let view = window.global::<studio_app::BenchmarkResults>();
    let form = studio_app::ExportForm {
        threads: "1".into(),
        runs: "5".into(),
        measure_stages: true,
        apply_grain: window.global::<DecodeExport>().get_initial_grain(),
        ..Default::default()
    };
    let plan = rig
        .session
        .borrow()
        .export_draft(ExportPurpose::Benchmark)?
        .plan(&form)?;
    rig.session
        .borrow_mut()
        .export_start(plan.requests(&scratch.0.join("repeat.json")));
    rig.wait(|s| !s.export_active())?;
    rig.session.borrow().render_benchmark(window);
    let alternative = view.get_options().row_data(1).ok_or("Missing second job")?;
    let id = alternative
        .split_once(" · ")
        .ok_or("Missing identifier")?
        .0
        .parse()?;
    rig.session.borrow_mut().compare_benchmark(id);
    rig.wait(|s| !s.benchmark_busy())?;
    rig.session.borrow().render_benchmark(window);
    if report["host"]["cpu"].is_string() && report["host"]["available_threads"].is_number() {
        assert!(
            view.get_times().iter().any(|fact| fact.label == "Change"),
            "{}",
            view.get_message()
        );
    } else {
        assert!(view.get_message().contains("unknown"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Change {
    Locating,
    AfterStop,
}

fn change_during_visit(
    window: &AppWindow,
    rig: &mut Rig,
    change: Change,
) -> Result<(), Box<dyn std::error::Error>> {
    rig.wait(|s| !s.analysis().waiting())?;
    rig.session
        .borrow_mut()
        .analysis_input(AnalysisInput::GoTo("invalid".into()));
    assert!(
        rig.session
            .borrow()
            .analysis()
            .shown()
            .and_then(Document::notice)
            .is_some()
    );
    rig.session.borrow_mut().visit_benchmark(0);
    let deadline = Instant::now() + Duration::from_secs(30);
    let view = window.global::<studio_app::BenchmarkResults>();
    loop {
        let (route, mut delivery) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
        let mut session = rig.session.borrow_mut();
        if let Delivery::Event(reply) = &mut delivery
            && let Some(document) = match (change, &reply.body) {
                (Change::Locating, Event::AnalysisLocated { document, .. })
                | (Change::AfterStop, Event::AnalysisBytes { document, .. }) => Some(*document),
                _ => None,
            }
        {
            session.render_benchmark(window);
            assert!(
                view.get_active() && view.get_busy(),
                "{}",
                view.get_message()
            );
            if matches!(change, Change::AfterStop) {
                assert_eq!(view.get_message(), "Checking the Analyze document…");
                session.close_benchmark();
                assert!(!session.analysis().waiting());
            }
            reply.body = Event::AnalysisFailed {
                document,
                code: studio_domain::analysis::AnalysisFailure::SourceChanged,
                message: "The source changed.".into(),
                file: None,
            };
            let outcome = session.deliver(route, delivery, Instant::now());
            assert!(
                !outcome
                    .ui
                    .iter()
                    .any(|effect| matches!(effect, studio_app::session::UiEffect::CloseJobs))
            );
            session.render_benchmark(window);
            if matches!(change, Change::AfterStop) {
                assert!(!view.get_active() && !session.benchmark_busy());
                let doc = session.analysis().shown().ok_or("Missing document")?;
                assert_eq!(doc.id(), document);
                assert!(!doc.in_engine() && !session.analysis().waiting());
                return Ok(());
            }
            assert!(view.get_ready() && view.get_active() && !view.get_busy());
            assert!(view.get_message().contains("try again"));
            return Ok(());
        }
        session.deliver(route, delivery, Instant::now());
        assert!(
            session.benchmark_busy(),
            "The job must wait for the Analyze reply."
        );
    }
}
