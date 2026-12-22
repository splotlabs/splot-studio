// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Run the compiled Slint window with the real engine and files at 8 and
//! 10 bits. Each test uses the software renderer in its own process.
//! Build the engine first with `cargo build -p studio-engine` in the same
//! profile. Only Unix runs the worker loss checks, which use `ps`.
//!
//! The workflow follows a verified encode through Compare and Analyze.
//! It checks the pictures, measurements, references and validation results.
//! It then clones the settings, changes the quality and verifies that the
//! two results stay separate. The same journal must survive cancellation,
//! worker loss, a restart and changes to the source or output.
//!
//! The keyboard drives the experiment panel through trial selection,
//! ranking, navigation, interruption and recovery. Separate tests compare
//! rate–distortion curves and check the saved reports at each depth.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{self, EventLoopProxy, Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, EventLoopError, LogicalSize, Model, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::engine::ENGINE_NAME;
use studio_app::experiment::{Experiment, TrialOutcome};
use studio_app::journal::{self, Journal, JournalItem, JournalState, Loaded};
use studio_app::{
    Analysis, AppWindow, ComparePictures, CompareState, Comparison, DecisionTraces, JobAction,
    JobView, QualityMetrics, References, StageState, Studio, TimelineUi, WorkspaceView,
};
use studio_domain::compare::Reference;
use studio_domain::job::{JobReport, JobSpec, Stage};

/// Long enough for a debug-build encode of a small clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
const FRAMES: usize = 24;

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

/// A progressive 4:2:0 Y4M of 64 x 36 pictures with a moving pattern, at
/// 25 pictures per second. Ten-bit samples are little-endian. `seed` makes
/// another content of the same size.
fn y4m(depth: u8, seed: usize) -> Vec<u8> {
    clip(depth, seed, FRAMES)
}

fn clip(depth: u8, seed: usize, frames: usize) -> Vec<u8> {
    let (width, height) = (64_usize, 36_usize);
    let format = if depth == 8 {
        "C420jpeg"
    } else {
        "C420p10 XYSCSS=420P10"
    };
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 {format}\n").into_bytes();
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    for f in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (w, h, offset) in [(width, height, 0), (cw, ch, 60), (cw, ch, 130)] {
            for y in 0..h {
                for x in 0..w {
                    let value = (x * 7 + y * 3 + f * 5 + offset + seed * 31) % 200 + 16;
                    if depth == 8 {
                        bytes.push(u8::try_from(value).unwrap_or(0));
                    } else {
                        let value = u16::try_from(value * 4 + f % 4).unwrap_or(0);
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
            }
        }
    }
    bytes
}

struct Rig {
    studio: Studio,
    events: Receiver<Event>,
    platform: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
    data: PathBuf,
    pixels: RefCell<Vec<Rgb8Pixel>>,
}

impl Rig {
    fn start(data: &Path, source: PathBuf) -> Self {
        let window = Rc::new(RefCell::new(MinimalSoftwareWindow::new(
            RepaintBufferType::ReusedBuffer,
        )));
        let (tx, events) = mpsc::channel();
        platform::set_platform(Box::new(Headless {
            window: window.clone(),
            events: tx,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        Self::open(events, window, data, vec![source])
    }

    fn open(
        events: Receiver<Event>,
        platform: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
        data: &Path,
        sources: Vec<PathBuf>,
    ) -> Self {
        let studio_app::Opening::Owner(prepared) = studio_app::prepare(Ok(data.to_path_buf()))
        else {
            unreachable!("The data folder of the scenario is taken.");
        };
        let studio = studio_app::build_with_engine(*prepared, sources, Ok(engine()))
            .unwrap_or_else(|error| unreachable!("{error}"));
        studio
            .window()
            .window()
            .set_size(LogicalSize::new(1100.0, 900.0));
        studio
            .window()
            .show()
            .unwrap_or_else(|error| unreachable!("{error}"));
        Self {
            studio,
            events,
            platform,
            data: data.to_path_buf(),
            pixels: RefCell::default(),
        }
    }

    /// Quits and starts again on the same data folder.
    fn restart(self) -> Self {
        let Self {
            studio,
            events,
            platform,
            data,
            ..
        } = self;
        studio
            .window()
            .hide()
            .unwrap_or_else(|error| unreachable!("{error}"));
        drop(studio);
        while let Ok(event) = events.try_recv() {
            event();
        }
        *platform.borrow_mut() = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        Self::open(events, platform, &data, Vec::new())
    }

    fn window(&self) -> &AppWindow {
        self.studio.window()
    }

    fn compare(&self) -> Comparison<'_> {
        self.window().global::<Comparison>()
    }

    fn pictures(&self) -> ComparePictures<'_> {
        self.window().global::<ComparePictures>()
    }

    fn metrics(&self) -> QualityMetrics<'_> {
        self.window().global::<QualityMetrics>()
    }

    /// Check each event so Stop can interrupt a running job. Draw when the
    /// queue empties or the wait ends so the picture area reports its size.
    fn until(&self, what: &str, timeout: Duration, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            platform::update_timers_and_animations();
            if done(self) {
                self.frame();
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "Timed out waiting for {what}. Compare: {:?} {}. Pictures: {}. Analyze: {}.",
                self.compare().get_state(),
                self.compare().get_message(),
                self.pictures().get_message(),
                self.window().global::<Analysis>().get_notice(),
            );
            if let Ok(event) = self.events.try_recv() {
                event();
                continue;
            }
            self.frame();
            let wait = platform::duration_until_next_timer_update()
                .unwrap_or(left)
                .min(left)
                .min(Duration::from_millis(20));
            if let Ok(event) = self.events.recv_timeout(wait) {
                event();
            }
        }
    }

    fn frame(&self) {
        self.platform.borrow().draw_if_needed(|renderer| {
            let size = self.window().window().size();
            let width = size.width as usize;
            let mut pixels = self.pixels.borrow_mut();
            pixels.resize(width * size.height as usize, Rgb8Pixel::default());
            renderer.render(&mut pixels, width);
        });
    }

    fn journal(&self) -> Option<Journal> {
        match journal::load(&self.data.join(journal::FILE_NAME)) {
            Loaded::Found(journal) => Some(journal),
            _ => None,
        }
    }

    fn saved(&self, what: &str, done: impl Fn(&Journal) -> bool) -> Journal {
        self.until(what, ANSWER_TIMEOUT, |rig| {
            rig.journal().as_ref().is_some_and(&done)
        });
        self.journal()
            .unwrap_or_else(|| unreachable!("Cannot read the journal."))
    }

    /// The row of Jobs of conversion `n`, in list order.
    fn job_row(&self, n: usize) -> i32 {
        self.window()
            .get_jobs()
            .iter()
            .enumerate()
            .filter(|(_, job)| job.kind == "Convert")
            .nth(n)
            .and_then(|(at, _)| i32::try_from(at).ok())
            .unwrap_or_else(|| unreachable!("No Jobs row for conversion {n}."))
    }

    /// Approves the checked proposal that Clone Settings or Re-encode made.
    fn approve(&self, title: &str) {
        let window = self.window();
        self.until(title, ANSWER_TIMEOUT, |_| {
            window.get_job_related_ready() || window.get_job_related_failed()
        });
        assert!(
            window.get_job_related_ready(),
            "{}",
            window.get_job_related_detail()
        );
        assert_eq!(window.get_job_related_title(), title);
        window.invoke_job_related_approve();
    }

    fn panel(&self) -> studio_app::Experiment<'_> {
        self.window().global::<studio_app::Experiment>()
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window().window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// Replaces the text of the focused line with `text`, key by key. The
    /// text is short: the keys delete before and after the cursor.
    fn retype(&self, text: &str) {
        for _ in 0..24 {
            self.press(Key::Delete);
            self.press(Key::Backspace);
        }
        for c in text.chars() {
            self.press(c.to_string());
        }
    }

    /// The experiment that the journal keeps.
    fn experiment(&self) -> Option<Experiment> {
        self.journal()?.view.experiment
    }

    /// Writes the window in `scheme` at `scale` to the folder that
    /// `SPLOT_STUDIO_TEST_SNAPSHOTS` names, as a PPM file.
    fn snapshot(&self, scheme: slint::language::ColorScheme, scale: f32, file_name: &str) {
        use std::io::Write;
        let Some(folder) = std::env::var_os("SPLOT_STUDIO_TEST_SNAPSHOTS").map(PathBuf::from)
        else {
            return;
        };
        fs::create_dir_all(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let native = self.window().window();
        let palette = self.window().global::<studio_app::Palette>();
        palette.set_color_scheme(scheme);
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        native.set_size(LogicalSize::new(1100.0, 900.0));
        native.request_redraw();
        let (width, height) = (native.size().width, native.size().height);
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        self.platform.borrow().draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            renderer.render(&mut pixels, width as usize);
            renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
        });
        let mut out =
            fs::File::create(folder.join(file_name)).unwrap_or_else(|e| unreachable!("{e}"));
        write!(out, "P6\n{width} {height}\n255\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rgb: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        out.write_all(&rgb).unwrap_or_else(|e| unreachable!("{e}"));
        native.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        native.set_size(LogicalSize::new(1100.0, 900.0));
        palette.set_color_scheme(slint::language::ColorScheme::Light);
    }

    /// Avoid parsing the journal for each preflight event. The journal
    /// must still confirm that the target job has a temporary file.
    fn wait_for_output(&self, what: &str, state: impl Fn(&Self) -> Option<JournalState>) {
        self.until(what, JOB_TIMEOUT, |rig| {
            rig.window()
                .get_job_headline()
                .starts_with(studio_app::present::stage(Stage::Encoding))
                && matches!(
                    state(rig),
                    Some(JournalState::Running {
                        partial: Some(_),
                        ..
                    })
                )
        });
    }

    fn encode_state(&self, index: usize) -> Option<JournalState> {
        self.journal()?
            .items
            .get(index)
            .map(|item| item.state.clone())
    }
}

fn completed(item: &JournalItem) -> (&JobSpec, &JobReport) {
    match &item.state {
        JournalState::Completed { job, report } => (job, report),
        state => unreachable!("The job did not complete. {state:?}"),
    }
}

/// Whether `state` is not a lost job whose temporary file waits for its
/// cleanup, which runs on another thread after the loss.
#[cfg(unix)]
fn cleaned(state: Option<&JournalState>) -> bool {
    !matches!(
        state,
        Some(JournalState::Lost {
            partial: journal::JournalPartial::Pending { .. },
            ..
        })
    )
}

fn ended(state: Option<&JournalState>) -> bool {
    matches!(
        state,
        Some(
            JournalState::Completed { .. }
                | JournalState::Failed { .. }
                | JournalState::Cancelled { .. }
                | JournalState::Lost { .. }
        )
    )
}

/// The engine processes of `role` that this test process started.
#[cfg(unix)]
fn engine_children(role: &str) -> Vec<u32> {
    let listing = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,args="])
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    let me = std::process::id();
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse::<u32>().ok()?;
            let parent = words.next()?.parse::<u32>().ok()?;
            let args: Vec<&str> = words.collect();
            let engine = args.first().is_some_and(|a| a.contains(ENGINE_NAME));
            (parent == me && engine && args.get(1) == Some(&role)).then_some(pid)
        })
        .collect()
}

/// Encode, verification, Compare with Source, pictures, metrics, Analyze
/// and back, Clone Settings with a changed CRF and the second encode.
#[allow(clippy::too_many_lines)]
fn happy_path(rig: &Rig, depth: u8) {
    let window = rig.window();
    rig.until("the source", ANSWER_TIMEOUT, |_| window.get_can_encode());
    // The quickest preset keeps the debug-build encode short.
    window.invoke_priority_selected(0);
    window.invoke_encode_requested();
    rig.until("the first encode", JOB_TIMEOUT, |_| {
        window.get_job_view() == JobView::Completed
    });
    // Post-encode verification: every check passed.
    let checks: Vec<_> = window.get_job_checks().iter().collect();
    assert_ne!(checks.len(), 0);
    for check in &checks {
        assert_eq!(
            check.outcome, "Passed",
            "{}: {} {}",
            check.name, check.outcome, check.detail
        );
    }
    let first = rig.saved("the first job", |j| {
        ended(j.items.first().map(|i| &i.state))
    });
    let (first_job, first_report) = completed(&first.items[0]);
    let first_bytes = fs::read(first_report.destination.to_path_buf().unwrap_or_default())
        .unwrap_or_else(|e| unreachable!("{e}"));

    // Result handoff: no file dialog and no new item.
    assert!(window.get_can_compare_result());
    window.invoke_compare_result_requested();
    assert_eq!(window.get_workspace(), WorkspaceView::Compare);
    rig.until("the pair", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() != CompareState::Reading
    });
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(window.get_rows().row_count(), 1);
    let frames = i32::try_from(FRAMES).unwrap_or(0);
    assert!(
        rig.compare()
            .get_alignment()
            .contains(&format!("{FRAMES} pictures match")),
        "{}",
        rig.compare().get_alignment()
    );
    assert!(
        rig.compare()
            .get_b()
            .lines
            .iter()
            .any(|line| line.contains(&format!("{depth}-bit"))),
        "{:?}",
        rig.compare().get_b().lines.iter().collect::<Vec<_>>()
    );
    // Side A is the source: Analyze does not read it, and it has no job.
    let a = rig.compare().get_a_actions();
    assert!(!a.can_analyze && !a.can_reuse && a.reason.contains("source"));

    // The aligned pictures, then a row in the middle.
    let shown = |rig: &Rig| {
        let area = rig.pictures();
        area.get_available() && area.get_state() == StageState::Picture
    };
    rig.until("the first pictures", ANSWER_TIMEOUT, shown);
    assert_eq!(rig.pictures().get_rows(), frames);
    rig.pictures().invoke_seek(3);
    rig.until("row 4", ANSWER_TIMEOUT, |rig| {
        shown(rig) && rig.pictures().get_row() == 3
    });

    // Metrics of every matched pair. A step in the pictures selects the
    // row of its pair in the table, and a row of the table moves the pictures.
    rig.metrics().invoke_measure();
    rig.until("the metrics", ANSWER_TIMEOUT, |rig| {
        rig.metrics().get_measured() && !rig.metrics().get_running()
    });
    assert!(!rig.metrics().get_partial());
    assert_eq!(rig.metrics().get_total(), frames);
    rig.pictures().invoke_step(1);
    rig.until("the metric row of row 5", ANSWER_TIMEOUT, |rig| {
        rig.pictures().get_row() == 4 && rig.metrics().get_selected() == 4
    });
    rig.metrics().invoke_select(5);
    rig.until("the pictures of metric row 6", ANSWER_TIMEOUT, |rig| {
        rig.pictures().get_row() == 5
    });
    rig.pictures().invoke_seek(4);
    rig.until("row 5 again", ANSWER_TIMEOUT, |rig| {
        rig.metrics().get_selected() == 4
    });
    let measured = rig.metrics().get_aggregate().iter().collect::<Vec<_>>();

    // Open the compared output of side B in Analyze: one document, its
    // timeline, and output 4 selected.
    let b = rig.compare().get_b_actions();
    assert!(b.can_analyze && b.can_reuse, "{}", b.reason);
    assert_eq!(b.analyze_text, "Open Output 5 in Analyze");
    rig.compare().invoke_analyze(1);
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    let timeline = window.global::<TimelineUi>();
    rig.until("output 4 in Analyze", JOB_TIMEOUT, |_| {
        timeline.get_selection_detail().contains("Output 5")
    });
    let analyze = window.global::<Analysis>();
    assert_eq!(analyze.get_documents().row_count(), 1);
    assert!(timeline.get_built());
    // Stream inspection: the selected element and its bytes.
    assert!(!analyze.get_selected_line().is_empty());
    assert!(!analyze.get_selected_offset().is_empty());
    references_and_back(rig);
    validation_and_back(rig);

    // Back to Compare: the same pair, row, policy and measurement. Nothing
    // is read again.
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(rig.pictures().get_row(), 4);
    assert_eq!(rig.metrics().get_selected(), 4);
    assert!(rig.metrics().get_measured());
    rig.until("the pictures of row 5", ANSWER_TIMEOUT, shown);
    // Compare with Source again reads both files again. They did not
    // change: the pair, its row and its measurement stay.
    window.invoke_workspace_chosen(0);
    window.invoke_compare_result_requested();
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert!(
        rig.compare()
            .get_message()
            .ends_with(" again to check that they did not change."),
        "{}",
        rig.compare().get_message()
    );
    rig.until("the check of both files", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_notice().contains("did not change")
    });
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(rig.pictures().get_row(), 4);
    assert!(rig.metrics().get_measured());
    assert_eq!(rig.metrics().get_selected(), 4);
    // Open in Analyze again: the open document and its timeline, at once.
    rig.pictures().invoke_seek(6);
    rig.until("row 7", ANSWER_TIMEOUT, |rig| {
        shown(rig) && rig.compare().get_b_actions().analyze_text == "Open Output 7 in Analyze"
    });
    rig.compare().invoke_analyze(1);
    rig.until("output 6 in Analyze", ANSWER_TIMEOUT, |_| {
        timeline.get_selection_detail().contains("Output 7")
    });
    assert_eq!(analyze.get_documents().row_count(), 1);
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.pictures().get_row(), 6);

    // Clone Settings from Compare, a changed CRF and a second encode.
    rig.compare().invoke_clone_settings(1);
    assert_eq!(window.get_workspace(), WorkspaceView::Encode);
    rig.approve("Clone settings");
    rig.until("the cloned request", ANSWER_TIMEOUT, |_| {
        window.get_rows().row_count() == 2 && window.get_can_encode()
    });
    let crf = window.get_crf();
    window.invoke_crf_edited(crf + 8);
    window.invoke_encode_requested();
    rig.until("the second encode", JOB_TIMEOUT, |rig| {
        window.get_job_view() != JobView::Running && ended(rig.encode_state(1).as_ref())
    });
    let journal = rig.saved("both jobs", |j| j.items.len() == 2);
    let (second_job, second_report) = completed(&journal.items[1]);
    // The old job, its file and its metrics stay. The new one differs.
    assert_eq!(journal.items[0], first.items[0]);
    assert_eq!(completed(&journal.items[0]).0, first_job);
    assert_eq!(
        fs::read(first_report.destination.to_path_buf().unwrap_or_default()).unwrap_or_default(),
        first_bytes
    );
    assert_eq!(second_job.source, first_job.source);
    assert_ne!(second_report.destination, first_report.destination);
    assert_eq!(
        i32::from(second_job.settings.base.crf.get()),
        i32::from(first_job.settings.base.crf.get()) + 8
    );
    assert_eq!(
        second_job.settings.base.preset,
        first_job.settings.base.preset
    );
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(
        rig.metrics().get_aggregate().iter().collect::<Vec<_>>(),
        measured
    );
    let saved = journal.view.comparison.unwrap_or_else(|| unreachable!());
    assert_eq!(saved.setup.a, Reference::EncodeSource);
    assert_eq!(saved.setup.b.path, first_report.destination);

    // The revised result pairs from Jobs. The earlier measurement does not
    // apply to it.
    let pair = |row: usize, report: &JobReport| {
        window.invoke_job_action(rig.job_row(row), JobAction::Compare);
        rig.until("the pair", ANSWER_TIMEOUT, |rig| {
            rig.compare().get_state() == CompareState::Ready
                && rig.compare().get_b().name == file_name(&report.destination)
                && rig.compare().get_stop_label().is_empty()
        });
    };
    let aggregate = |rig: &Rig| rig.metrics().get_aggregate().iter().collect::<Vec<_>>();
    pair(1, second_report);
    // The measurement of the first result does not carry over. A new one
    // measures the revised result, with other values.
    assert!(!rig.metrics().get_measured());
    assert_eq!(aggregate(rig), []);
    rig.metrics().invoke_measure();
    rig.until("the metrics of the revised result", ANSWER_TIMEOUT, |rig| {
        rig.metrics().get_measured() && !rig.metrics().get_running()
    });
    let revised = aggregate(rig);
    assert_ne!(revised, measured);
    // Back to the first result: its own measurement comes back, kept apart
    // from the revised one. Then the revised one comes back too.
    pair(0, first_report);
    rig.until("the kept measurement", ANSWER_TIMEOUT, |rig| {
        aggregate(rig) == measured
    });
    assert!(!rig.metrics().get_measured());
    assert!(
        rig.metrics().get_status().starts_with("Saved measurement."),
        "{}",
        rig.metrics().get_status()
    );
    pair(1, second_report);
    rig.until("the kept revised measurement", ANSWER_TIMEOUT, |rig| {
        aggregate(rig) == revised
    });
    changed_result(rig, second_report);
}

/// Reference navigation in Analyze and the way back: the selection of
/// output 4 comes back, and Compare keeps its row.
fn references_and_back(rig: &Rig) {
    let window = rig.window();
    let analyze = window.global::<Analysis>();
    let timeline = window.global::<TimelineUi>();
    let references = window.global::<References>();
    analyze.invoke_evidence_view(4);
    references.invoke_inspect();
    rig.until("the references of output 4", ANSWER_TIMEOUT, |_| {
        !references.get_busy()
            && (references.get_links().row_count() > 0 || !references.get_status().is_empty())
    });
    // Output 4 is an inter frame: it has references.
    let before = timeline.get_selection_detail();
    let at = references
        .get_links()
        .iter()
        .position(|link| link.available)
        .unwrap_or_else(|| unreachable!("{}", references.get_status()));
    references.invoke_follow(i32::try_from(at).unwrap_or(0));
    rig.until("the referenced frame", ANSWER_TIMEOUT, |_| {
        timeline.get_selection_detail() != before
    });
    analyze.invoke_back();
    rig.until("output 4 again", ANSWER_TIMEOUT, |_| {
        timeline.get_selection_detail() == before
    });
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.pictures().get_row(), 4);
    window.invoke_workspace_chosen(1);
}

/// Validation of the compared stream in Analyze and the way back to
/// Compare with the same row. An encoder output has no finding to open:
/// `tests/compare.rs` opens a real finding of another stream and returns.
fn validation_and_back(rig: &Rig) {
    let window = rig.window();
    let analyze = window.global::<Analysis>();
    analyze.invoke_validate_stream();
    rig.until("the validation", JOB_TIMEOUT, |_| {
        !analyze.get_validation_running() && !analyze.get_findings_status().is_empty()
    });
    analyze.invoke_evidence_view(2);
    rig.until("the findings", ANSWER_TIMEOUT, |_| {
        analyze.get_evidence_tab() == 2
    });
    assert!(
        analyze.get_findings_status().contains("checks"),
        "{}",
        analyze.get_findings_status()
    );
    if analyze.get_evidence_rows().row_count() > 0 {
        let before = analyze.get_selected_offset();
        analyze.invoke_evidence_pick(0);
        rig.until("the finding", ANSWER_TIMEOUT, |_| {
            analyze.get_selected_offset() != before
        });
    }
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(rig.pictures().get_row(), 4);
    assert_eq!(rig.metrics().get_selected(), 4);
    window.invoke_workspace_chosen(1);
}

/// Compare with Source on the shown pair after a file changed outside
/// Studio: once with the same size and time and other content, once with
/// a normal change. The pair fails and names side B. With the file as it
/// was, the pair is read again and its measurement comes back. A change
/// that only the picture views found ends when a check passes.
#[allow(clippy::too_many_lines)]
fn changed_result(rig: &Rig, report: &JobReport) {
    let window = rig.window();
    let path = report.destination.to_path_buf().unwrap_or_default();
    let original = fs::read(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let modified = fs::metadata(&path)
        .and_then(|m| m.modified())
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(original.get(..4), Some(&b"DKIF"[..]));
    let measured = rig.metrics().get_aggregate().iter().collect::<Vec<_>>();
    // Windows denies a write while a process reads the file. In Encode
    // the preview process of the comparison is let go.
    let write = |bytes: &[u8], time: std::time::SystemTime| {
        window.invoke_workspace_chosen(0);
        rig.until("the comparison pictures to end", ANSWER_TIMEOUT, |_| true);
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        while let Err(e) = fs::write(&path, bytes).and_then(|()| {
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(time)
        }) {
            assert!(Instant::now() < deadline, "{e}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let check = |what: &str| {
        window.invoke_job_action(rig.job_row(1), JobAction::Compare);
        rig.until(what, ANSWER_TIMEOUT, |rig| {
            rig.compare().get_stop_label().is_empty()
                && rig.compare().get_state() != CompareState::Reading
        });
    };
    // The unused bytes of the IVF file header: the pictures stay the same.
    let mut same_size = original.clone();
    same_size[28] ^= 0x5a;
    let later = modified + Duration::from_secs(5);
    for (bytes, time, what) in [
        (
            &same_size,
            modified,
            "the check of a same-size, same-time change",
        ),
        (&original, later, "the check of a normal change"),
    ] {
        write(bytes, time);
        assert_eq!(
            fs::metadata(&path).map(|m| m.len()).ok(),
            Some(original.len() as u64)
        );
        // The picture views read the file again and find the change. The
        // measurement does not apply from that answer on.
        window.invoke_workspace_chosen(2);
        rig.until("the pictures of the changed file", ANSWER_TIMEOUT, |rig| {
            rig.pictures()
                .get_message()
                .starts_with("A file changed after Studio read it.")
        });
        assert_eq!(rig.metrics().get_aggregate().row_count(), 0, "{what}");
        assert!(
            rig.metrics()
                .get_notice()
                .starts_with("A file changed after Studio read it."),
            "{}",
            rig.metrics().get_notice()
        );
        check(what);
        assert_eq!(rig.compare().get_state(), CompareState::Failed, "{what}");
        assert!(
            rig.compare()
                .get_message()
                .starts_with("The file of side B changed after Studio read it."),
            "{}",
            rig.compare().get_message()
        );
        assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
        // The file as it was: a new read, and the kept measurement.
        write(&original, modified);
        check("the restored file");
        assert_eq!(rig.compare().get_state(), CompareState::Ready);
        rig.until("the kept measurement", ANSWER_TIMEOUT, |rig| {
            rig.metrics().get_aggregate().iter().collect::<Vec<_>>() == measured
        });
    }
    // The picture views find a change, and the file is as it was before the
    // check. The check passes with the same identity, so the measurement
    // and the pictures of the pair apply again.
    write(&same_size, modified);
    window.invoke_workspace_chosen(2);
    rig.until("the pictures of the changed file", ANSWER_TIMEOUT, |rig| {
        rig.pictures()
            .get_message()
            .starts_with("A file changed after Studio read it.")
    });
    assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
    write(&original, modified);
    check("the check of the restored file");
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert_eq!(
        rig.compare().get_notice(),
        "Studio read both files again. They did not change."
    );
    rig.until(
        "the measurement and the pictures after the check",
        ANSWER_TIMEOUT,
        |rig| {
            rig.metrics().get_aggregate().iter().collect::<Vec<_>>() == measured
                && rig.metrics().get_notice().is_empty()
                && !rig
                    .pictures()
                    .get_message()
                    .starts_with("A file changed after Studio read it.")
        },
    );
}

/// The file name of `path`, as Compare shows it.
fn file_name(path: &studio_domain::job::WirePath) -> String {
    path.to_path_buf()
        .ok()
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Clone Settings from side B of Compare, with the slowest preset, and
/// Convert. Returns the index of the new job before any answer of its
/// worker is handled.
fn slow_convert(rig: &Rig) -> usize {
    let window = rig.window();
    let index = rig.journal().map_or(0, |j| j.items.len());
    window.invoke_workspace_chosen(2);
    rig.compare().invoke_clone_settings(1);
    rig.approve("Clone settings");
    rig.until("the cloned request", ANSWER_TIMEOUT, |_| {
        window.get_can_encode()
    });
    window.invoke_preset_edited(window.get_preset_min());
    window.invoke_encode_requested();
    index
}

/// Wait for the worker to create the temporary file before Stop or SIGKILL.
fn slow_encode(rig: &Rig) -> usize {
    let index = slow_convert(rig);
    rig.wait_for_output("the encoder output", |rig| rig.encode_state(index));
    index
}

/// Cancellation: the read of a comparison and an encode stop, and the
/// earlier jobs and their comparison stay.
fn cancellation(rig: &Rig) {
    let window = rig.window();
    // A Stop while the pair is read: the pair closes, nothing else changes.
    // No answer is handled between the request and the Stop, so the read
    // is always running when the Stop comes. Its engine process ends by
    // itself, before the app would kill it.
    #[cfg(unix)]
    let readers = engine_children("inspect");
    window.invoke_job_action(rig.job_row(0), JobAction::Compare);
    assert_eq!(rig.compare().get_state(), CompareState::Reading);
    rig.compare().invoke_close();
    let stopped = Instant::now();
    assert_eq!(rig.compare().get_state(), CompareState::Empty);
    #[cfg(unix)]
    rig.until("the stopped read", ANSWER_TIMEOUT, |_| {
        engine_children("inspect")
            .iter()
            .all(|pid| readers.contains(pid))
    });
    assert!(
        stopped.elapsed() < studio_app::engine::EXIT_GRACE,
        "the engine did not stop the read by itself"
    );
    let quiet = Instant::now() + Duration::from_millis(300);
    rig.until("late answers", ANSWER_TIMEOUT, |_| Instant::now() >= quiet);
    assert_eq!(rig.compare().get_state(), CompareState::Empty);
    window.invoke_job_action(rig.job_row(0), JobAction::Compare);
    rig.until("the first pair again", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() == CompareState::Ready
    });
    let before = rig.journal().unwrap_or_else(|| unreachable!());
    let index = slow_encode(rig);
    // Compare stays usable while the encoder runs, and its job actions
    // say why they wait.
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    let b = rig.compare().get_b_actions();
    assert!(
        !b.can_reuse && b.reason.contains("current encode"),
        "{}",
        b.reason
    );
    assert!(b.can_analyze);
    window.invoke_workspace_chosen(0);
    window.invoke_cancel_requested();
    rig.until("the cancelled encode", JOB_TIMEOUT, |rig| {
        ended(rig.encode_state(index).as_ref())
    });
    let after = rig.journal().unwrap_or_else(|| unreachable!());
    assert!(
        matches!(after.items[index].state, JournalState::Cancelled { .. }),
        "{:?}",
        after.items[index].state
    );
    assert_eq!(after.items[..index], before.items[..index]);
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    assert!(rig.compare().get_b_actions().can_reuse);
}

/// Worker loss: the encoder process is killed. The job is lost, and the
/// earlier jobs and the comparison stay.
#[cfg(unix)]
fn worker_loss(rig: &Rig) {
    let window = rig.window();
    let before = rig.journal().unwrap_or_else(|| unreachable!());
    let lost = slow_encode(rig);
    let workers = engine_children("worker");
    assert_eq!(workers.len(), 1, "{workers:?}");
    for pid in workers {
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        assert!(killed.is_ok_and(|s| s.success()), "could not kill {pid}");
    }
    rig.until("the lost job and its cleanup", JOB_TIMEOUT, |rig| {
        let state = rig.encode_state(lost);
        ended(state.as_ref()) && cleaned(state.as_ref())
    });
    let after = rig.journal().unwrap_or_else(|| unreachable!());
    assert!(
        matches!(after.items[lost].state, JournalState::Lost { .. }),
        "{:?}",
        after.items[lost].state
    );
    assert_eq!(after.items[..lost], before.items[..lost]);
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    let b = rig.compare().get_b_actions();
    assert!(b.can_analyze && b.can_reuse, "{}", b.reason);
}

/// Worker loss in the preflight: the worker is killed before the app
/// handles any of its answers, so the encoder option query cannot have
/// ended and no temporary file exists. The job is lost, as after a kill in
/// the encode, not failed with invalid settings, and Retry stays.
#[cfg(unix)]
fn preflight_loss(rig: &Rig) {
    let window = rig.window();
    let before = rig.journal().unwrap_or_else(|| unreachable!());
    let lost = slow_convert(rig);
    // The worker starts once the destination check answers.
    rig.until("the worker", ANSWER_TIMEOUT, |_| {
        !engine_children("worker").is_empty()
    });
    let workers = engine_children("worker");
    assert_eq!(workers.len(), 1, "{workers:?}");
    for pid in workers {
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        assert!(killed.is_ok_and(|s| s.success()), "could not kill {pid}");
    }
    rig.until("the job lost in its preflight", JOB_TIMEOUT, |rig| {
        ended(rig.encode_state(lost).as_ref())
    });
    let after = rig.journal().unwrap_or_else(|| unreachable!());
    let JournalState::Lost { why, partial, .. } = &after.items[lost].state else {
        unreachable!("{:?}", after.items[lost].state)
    };
    assert!(
        why.starts_with("The worker exited without finishing the job"),
        "{why}"
    );
    assert_eq!(*partial, journal::JournalPartial::None);
    assert_eq!(after.items[..lost], before.items[..lost]);
    let row = window
        .get_rows()
        .row_data(lost)
        .unwrap_or_else(|| unreachable!("no row {lost}"));
    assert_eq!(
        (row.state_text.as_str(), row.action.as_str()),
        ("Stopped unexpectedly", "Retry")
    );
    window.invoke_workspace_chosen(2);
    assert_eq!(rig.compare().get_state(), CompareState::Ready);
    let b = rig.compare().get_b_actions();
    assert!(b.can_analyze && b.can_reuse, "{}", b.reason);
}

/// After a restart the pair is read again and its row comes back; the
/// results keep their actions.
fn restart(rig: Rig) -> Rig {
    let row = rig.pictures().get_row();
    rig.saved("the position", |j| {
        j.view
            .comparison
            .as_ref()
            .is_some_and(|c| c.position.is_some())
    });
    let rig = rig.restart();
    let window = rig.window();
    window.invoke_workspace_chosen(2);
    rig.until("the restored pair", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() == CompareState::Ready && rig.pictures().get_available()
    });
    rig.until("the restored row", ANSWER_TIMEOUT, |rig| {
        rig.pictures().get_row() == row
    });
    // Until the engine describes its options, the job actions say so.
    rig.until("the job actions", ANSWER_TIMEOUT, |rig| {
        let b = rig.compare().get_b_actions();
        b.can_analyze && b.can_reuse && b.reason.is_empty()
    });
    let jobs: Vec<_> = window.get_jobs().iter().collect();
    assert!(jobs.iter().filter(|job| job.can_open_result).count() >= 2);
    assert!(window.get_job_actions_enabled());
    rig
}

/// A replaced source: Compare with Source and Re-encode refuse the job and
/// say why. The converted file still opens in Analyze.
fn source_replacement(rig: &Rig, source: &Path, depth: u8) {
    let window = rig.window();
    rig.compare().invoke_close();
    fs::write(source, y4m(depth, 1)).unwrap_or_else(|e| unreachable!("{e}"));
    window.invoke_job_action(rig.job_row(0), JobAction::Compare);
    rig.until("the refused pair", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() == CompareState::Failed
    });
    assert!(
        rig.compare().get_message().contains("source changed"),
        "{}",
        rig.compare().get_message()
    );
    let b = rig.compare().get_b_actions();
    assert!(!b.can_analyze && !b.reason.is_empty());
    rig.compare().invoke_reencode(1);
    rig.until("the refused re-encode", ANSWER_TIMEOUT, |_| {
        window.get_job_related_failed() || window.get_job_related_ready()
    });
    assert!(window.get_job_related_failed());
    assert!(
        window.get_job_related_detail().contains("source"),
        "{}",
        window.get_job_related_detail()
    );
    window.invoke_job_related_decline();
    // Clone settings checks the source too, and adds nothing.
    let items = rig.journal().map_or(0, |j| j.items.len());
    window.invoke_job_action(rig.job_row(0), JobAction::CloneSettings);
    rig.until("the refused clone", ANSWER_TIMEOUT, |_| {
        window.get_job_related_failed() || window.get_job_related_ready()
    });
    assert!(window.get_job_related_failed());
    assert!(
        window
            .get_job_related_detail()
            .contains("source or its selected track changed"),
        "{}",
        window.get_job_related_detail()
    );
    window.invoke_job_related_decline();
    assert_eq!(rig.journal().map_or(0, |j| j.items.len()), items);
    window.invoke_job_action(rig.job_row(0), JobAction::Analyze);
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    rig.until("the converted file in Analyze", ANSWER_TIMEOUT, |_| {
        !window.global::<Analysis>().get_selected_line().is_empty()
    });
    assert_eq!(rig.journal().map_or(0, |j| j.items.len()), items);
    // The experiment on the old source keeps its results and says that
    // they are about the old source.
    let kept = rig.experiment();
    window.invoke_experiment_requested();
    rig.until(
        "the changed source in the experiment",
        ANSWER_TIMEOUT,
        |rig| rig.panel().get_summary().contains("source file changed"),
    );
    assert!(rig.panel().get_rows().iter().all(|row| row.ranked));
    assert_eq!(rig.experiment(), kept);
    rig.press(Key::Escape);
}

/// The journal state of item `id`.
fn item_state(rig: &Rig, id: Option<u64>) -> Option<JournalState> {
    rig.journal()?
        .items
        .into_iter()
        .find(|item| Some(item.id) == id)
        .map(|item| item.state)
}

/// Opens the panel, types the matrix and queues it with Return: keyboard
/// only. Returns once the panel previewed `count` trials.
fn queue_matrix(rig: &Rig, crfs: &str, presets: &str, count: usize) {
    if rig.panel().get_shown() {
        rig.press(Key::Escape);
        assert!(!rig.panel().get_shown());
    }
    rig.window().invoke_experiment_requested();
    rig.until("the panel", ANSWER_TIMEOUT, |rig| rig.panel().get_shown());
    // The panel opens with the focus in the rate factors.
    rig.retype(crfs);
    rig.press(Key::Tab);
    rig.retype(presets);
    rig.until("the preview", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_plan().row_count() > 0
    });
    let plan: Vec<_> = rig.panel().get_plan().iter().collect();
    assert!(
        rig.panel().get_can_queue(),
        "{plan:?} {} {}",
        rig.panel().get_crfs(),
        rig.panel().get_presets()
    );
    let trials = if count == 1 {
        "1 trial:".to_owned()
    } else {
        format!("{count} trials:")
    };
    assert!(plan[0].starts_with(&trials), "{plan:?}");
    assert!(
        plan.iter()
            .any(|line| line.contains("Basis: each output at most"))
    );
    rig.press(Key::Return);
    rig.until("the queued trials", ANSWER_TIMEOUT, |rig| {
        rig.experiment()
            .is_some_and(|e| e.trials.len() == count && !e.ended())
    });
}

/// Waits until the trials of the experiment are measured or say why not.
fn settled(rig: &Rig, what: &str) -> Experiment {
    rig.until(what, JOB_TIMEOUT, |rig| {
        !rig.panel().get_can_stop()
            && rig.experiment().is_some_and(|e| {
                e.ended()
                    && e.trials.iter().all(|t| {
                        t.result().is_none() || t.metrics.is_some() || t.unmeasured.is_some()
                    })
            })
            && rig.panel().get_summary().contains("ranked")
            && !rig.panel().get_summary().contains("measures")
    });
    rig.experiment().unwrap_or_else(|| unreachable!())
}

/// Wait until the worker creates the temporary file for this trial.
fn trial_running(rig: &Rig, trial: usize) -> Option<u64> {
    let id = rig.experiment().and_then(|e| e.trials[trial].item);
    rig.wait_for_output("the running trial", |rig| item_state(rig, id));
    id
}

/// Moves the focus with Tab to the table of trials, which must have at
/// least two rows. The table is the control where End selects the last row
/// and Home the first. The first row stays selected.
fn focus_table(rig: &Rig) {
    let panel = rig.panel();
    let last = i32::try_from(panel.get_rows().row_count()).unwrap_or(0) - 1;
    assert!(last > 0, "The table has fewer than two rows.");
    for _ in 0..40 {
        rig.press(Key::Tab);
        rig.press(Key::End);
        let end = panel.get_selected();
        rig.press(Key::Home);
        if end == last && panel.get_selected() == 0 {
            return;
        }
    }
    unreachable!("Tab does not reach the table of trials.");
}

/// The failures of an experiment: a stop of a running trial with one more
/// waiting, a killed encoder and an output folder that refuses writes. The
/// source, the earlier jobs and the completed trials stay.
fn experiment_failures(rig: &Rig, source: &Path) {
    let window = rig.window();
    let source_bytes = fs::read(source).unwrap_or_default();
    // A checked source waits: Clone Settings queues it again.
    window.invoke_workspace_chosen(2);
    rig.compare().invoke_clone_settings(1);
    rig.approve("Clone settings");
    rig.until("the waiting source", ANSWER_TIMEOUT, |_| {
        window.get_can_encode()
    });
    let before = rig.journal().unwrap_or_else(|| unreachable!());

    // Stop: two fast trials complete, the slow third one runs, the fourth waits.
    queue_matrix(rig, "40 50", "0, 10", 4);
    trial_running(rig, 2);
    // From the speed presets, Tab passes Quality and reaches Stop.
    assert!(!rig.panel().get_can_queue() && rig.panel().get_can_stop());
    rig.press(Key::Tab);
    rig.press(Key::Tab);
    rig.press(Key::Return);
    let stopped = settled(rig, "the stopped experiment");
    let outcomes: Vec<_> = stopped.trials.iter().map(|t| t.outcome.clone()).collect();
    assert!(
        matches!(outcomes[0], Some(TrialOutcome::Completed { .. })),
        "{outcomes:?}"
    );
    assert!(
        matches!(outcomes[1], Some(TrialOutcome::Completed { .. })),
        "{outcomes:?}"
    );
    assert_eq!(outcomes[2], Some(TrialOutcome::Cancelled));
    assert!(
        matches!(outcomes[3], Some(TrialOutcome::NotRun { .. })),
        "{outcomes:?}"
    );
    for trial in &stopped.trials[..2] {
        let output = trial.job.destination.to_path_buf().unwrap_or_default();
        assert_eq!(fs::metadata(&output).map(|m| m.len()).ok(), trial.bytes());
    }
    for trial in &stopped.trials[2..] {
        let output = trial.job.destination.to_path_buf().unwrap_or_default();
        assert!(!output.exists(), "{}", output.display());
    }
    // The waiting trial left the queue. Nothing else changed.
    let after = rig.journal().unwrap_or_else(|| unreachable!());
    assert!(
        after
            .items
            .iter()
            .all(|i| Some(i.id) != stopped.trials[3].item)
    );
    assert_eq!(after.items[..before.items.len()], before.items[..]);
    assert_eq!(rig.panel().get_rows().row_count(), 4);

    // A killed encoder: the trial is lost.
    #[cfg(unix)]
    {
        queue_matrix(rig, "40", "0", 1);
        trial_running(rig, 0);
        let workers = engine_children("worker");
        assert_eq!(workers.len(), 1, "{workers:?}");
        for pid in workers {
            let killed = std::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            assert!(killed.is_ok_and(|s| s.success()), "could not kill {pid}");
        }
        let lost = settled(rig, "the lost trial");
        assert!(
            matches!(lost.trials[0].outcome, Some(TrialOutcome::Lost { .. })),
            "{:?}",
            lost.trials[0].outcome
        );
        // Before the folder refuses writes below.
        rig.until("the cleanup of the lost trial", JOB_TIMEOUT, |rig| {
            cleaned(item_state(rig, lost.trials[0].item).as_ref())
        });
        assert!(
            rig.panel()
                .get_rows()
                .row_data(0)
                .is_some_and(|row| { row.status.starts_with("Lost") && !row.ranked })
        );
    }

    // The output folder refuses writes: the trial fails and leaves no file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = source.parent().unwrap_or_else(|| unreachable!());
        let set = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode));
        set(0o555).unwrap_or_else(|e| unreachable!("{e}"));
        queue_matrix(rig, "45", "10", 1);
        let failed = settled(rig, "the failed trial");
        set(0o755).unwrap_or_else(|e| unreachable!("{e}"));
        let trial = &failed.trials[0];
        assert!(
            matches!(&trial.outcome, Some(TrialOutcome::Failed { .. })),
            "{:?}",
            trial.outcome
        );
        assert!(
            !trial
                .job
                .destination
                .to_path_buf()
                .unwrap_or_default()
                .exists()
        );
    }
    assert_eq!(fs::read(source).unwrap_or_default(), source_bytes);
}

/// An experiment of two trials at both depths, the 8-bit one with a
/// decision trace: the keyboard queues it, and each trial completes,
/// verifies and is measured. A file at a trial name stays. The table ranks
/// both trials and orders them, the plot shows them, and each trial opens in
/// Compare and Analyze and clones its settings. The experiment and the
/// earlier jobs do not change.
#[allow(clippy::too_many_lines)]
fn experiment_results(rig: &Rig, source: &Path, depth: u8) -> Experiment {
    let window = rig.window();
    let stem = source
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let taken = source.with_file_name(format!("{stem}-crf45-p10.ivf"));
    fs::write(&taken, b"keep").unwrap_or_else(|e| unreachable!("{e}"));
    if depth == 8 {
        window.set_advanced_open(true);
        window.set_advanced_expert_enabled(true);
        window.global::<DecisionTraces>().invoke_toggle(true);
        window.set_advanced_open(false);
    }
    let before = rig.journal().unwrap_or_else(|| unreachable!());
    queue_matrix(rig, "35, 45", "10", 2);
    let done = settled(rig, "the measured trials");
    assert_eq!(
        done.frame_rate,
        Some(studio_domain::job::Rational { num: 25, den: 1 })
    );
    let points = done.rd_points(10).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(points.len(), 2);
    for point in points {
        point.quality().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(point.bits_per_second().is_ok());
    }
    let mut partial = done.clone();
    let stopped = partial.trials[0]
        .metrics
        .as_mut()
        .unwrap_or_else(|| unreachable!());
    stopped.end = studio_domain::compare::metrics::MetricEnd::Cancelled;
    stopped.measured = 2;
    stopped.sse = [1, 0, 0];
    assert!(stopped.validate().is_ok());
    assert_eq!(
        partial.rd_points(10),
        Err(studio_domain::compare::rd::Refusal::Coverage)
    );
    assert_eq!(fs::read(&taken).unwrap_or_default(), b"keep");
    let names: Vec<String> = done
        .trials
        .iter()
        .map(|t| file_name(&t.job.destination))
        .collect();
    assert_eq!(
        names,
        [
            format!("{stem}-crf35-p10.ivf"),
            format!("{stem}-crf45-p10 (2).ivf")
        ]
    );
    for trial in &done.trials {
        let Some(TrialOutcome::Completed {
            wall_us: Some(wall),
            timing: Some(timing),
            result,
        }) = &trial.outcome
        else {
            unreachable!("{:?}", trial.outcome);
        };
        assert!(timing.encoder_us > 0 && timing.verifying_us > 0 && *wall > timing.encoder_us);
        assert_eq!(timing.trace_us > 0, depth == 8);
        let encode = result.encode.as_deref().unwrap_or_else(|| unreachable!());
        assert_eq!(encode.requested.base.crf.get(), trial.crf);
        assert_eq!(encode.frames, FRAMES as u64);
        assert_ne!(encode.effective.len(), 0);
        let metrics = trial.metrics.as_ref().unwrap_or_else(|| unreachable!());
        assert_eq!(metrics.measured, FRAMES as u64);
        assert_eq!(metrics.request.format.bit_depth, depth);
        let Some(JournalState::Completed { job, report }) = item_state(rig, trial.item) else {
            unreachable!();
        };
        assert_eq!(job.trace.is_some(), depth == 8);
        assert_eq!(report.trace.is_some(), depth == 8);
    }
    // The earlier jobs stay as they were.
    let after = rig.journal().unwrap_or_else(|| unreachable!());
    assert_eq!(after.items[..before.items.len()], before.items[..]);

    // Both trials are ranked. A higher rate factor makes a smaller file
    // with a lower PSNR.
    let panel = rig.panel();
    let column = |what: fn(&studio_app::TrialRow) -> SharedString| -> Vec<String> {
        panel
            .get_rows()
            .iter()
            .map(|r| what(&r).to_string())
            .collect()
    };
    assert_eq!(column(|r| r.rank.clone()), ["", ""]);
    assert!(!panel.get_plot_commands().is_empty());
    assert!(panel.get_plot_caption().contains("2 ranked trials"));
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        &format!("experiment-{depth}-light.ppm"),
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        &format!("experiment-{depth}-dark-2x.ppm"),
    );

    // Keyboard only: Tab reaches the table. Before it are the orders Trial,
    // Size and PSNR: Space orders by size, Return by PSNR.
    focus_table(rig);
    rig.press(Key::Backtab);
    rig.press(Key::Backtab);
    rig.press(" ");
    assert_eq!(panel.get_sort(), 1);
    assert_eq!(column(|r| r.crf.clone()), ["45", "35"]);
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(panel.get_sort(), 2);
    assert_eq!(column(|r| r.crf.clone()), ["35", "45"]);
    // Tab goes back to the table. Down and Up select its first row, then
    // Tab and Return open it in Compare.
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    rig.press(Key::UpArrow);
    assert_eq!(panel.get_selected(), 0);
    let shown = panel
        .get_rows()
        .row_data(0)
        .unwrap_or_else(|| unreachable!());
    let trial = &done.trials[usize::try_from(shown.index).unwrap_or_default()];
    let lowest = trial
        .lowest
        .and_then(|p| p.b)
        .unwrap_or_else(|| unreachable!());
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(window.get_workspace(), WorkspaceView::Compare);
    assert!(!panel.get_shown());
    rig.until("the pair of the trial", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() == CompareState::Ready && rig.pictures().get_available()
    });
    assert_eq!(
        rig.compare().get_b().name,
        file_name(&trial.job.destination)
    );
    rig.until("the pair with the largest error", ANSWER_TIMEOUT, |rig| {
        i64::from(rig.pictures().get_row()) == i64::try_from(lowest).unwrap_or(-1)
    });
    // The measurement of the experiment applies to the pair that was read.
    assert!(rig.metrics().get_aggregate().row_count() > 0);

    // Analyze: the output of the trial at its picture with the largest
    // error. After the table come Open in Compare and Open in Analyze.
    window.invoke_experiment_requested();
    rig.until("the panel", ANSWER_TIMEOUT, |rig| rig.panel().get_shown());
    focus_table(rig);
    assert_eq!(
        panel.get_rows().row_data(0).map(|r| r.index),
        Some(shown.index)
    );
    rig.press(Key::Tab);
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    assert!(!panel.get_shown());
    let timeline = window.global::<TimelineUi>();
    rig.until("the picture of the trial in Analyze", JOB_TIMEOUT, |_| {
        timeline
            .get_selection_detail()
            .contains(&format!(" Output {} ", lowest + 1))
    });

    // Clone Settings: Encode takes the settings of the trial. The
    // experiment does not change.
    let kept = rig.experiment();
    window.invoke_experiment_requested();
    rig.until("the panel", ANSWER_TIMEOUT, |rig| rig.panel().get_shown());
    focus_table(rig);
    assert!(panel.get_can_clone(), "{}", panel.get_clone_reason());
    for _ in 0..3 {
        rig.press(Key::Tab);
    }
    rig.press(" ");
    rig.approve("Clone settings");
    rig.until("the cloned settings", ANSWER_TIMEOUT, |_| {
        window.get_crf() == i32::from(trial.crf)
    });
    assert_eq!(rig.experiment(), kept);

    // Escape closes the panel.
    window.invoke_experiment_requested();
    rig.until("the panel", ANSWER_TIMEOUT, |rig| rig.panel().get_shown());
    rig.press(Key::Escape);
    assert!(!panel.get_shown());
    if depth == 8 {
        window.global::<DecisionTraces>().invoke_toggle(false);
    }
    done
}

/// A restart while the trials of an experiment wait: Continue runs them
/// after the restart. Three trials are queued, and Studio quits before the
/// first one can complete, so at least two wait.
fn experiment_continued(rig: Rig) -> Rig {
    queue_matrix(&rig, "36 40 44", "10", 3);
    let rig = rig.restart();
    rig.until("the restored experiment", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_rows().row_count() == 3
    });
    let before = rig.experiment().unwrap_or_else(|| unreachable!());
    let waiting: Vec<usize> = (0..3)
        .filter(|&at| {
            matches!(
                item_state(&rig, before.trials[at].item),
                Some(JournalState::Waiting)
            )
        })
        .collect();
    assert!(waiting.len() >= 2, "{:?}", before.trials);
    // The panel opens in the rate factors. Tab passes Speed presets, Quality and Stop.
    // Return on Continue runs the waiting trials.
    rig.window().invoke_experiment_requested();
    rig.until("Continue", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_shown() && rig.panel().get_can_continue()
    });
    assert!(!rig.panel().get_can_queue() && rig.panel().get_can_stop());
    for _ in 0..4 {
        rig.press(Key::Tab);
    }
    rig.press(Key::Return);
    let done = settled(&rig, "the continued trials");
    for &at in &waiting {
        let trial = &done.trials[at];
        assert!(
            matches!(trial.outcome, Some(TrialOutcome::Completed { .. })),
            "{:?}",
            trial.outcome
        );
        assert!(trial.metrics.is_some(), "{:?}", trial.unmeasured);
    }
    rig.press(Key::Escape);
    assert!(!rig.panel().get_shown());
    rig
}

/// After a restart the completed results of the experiment are there, as
/// they were, and the table ranks them again.
fn experiment_restored(rig: &Rig, done: &Experiment) {
    rig.until("the restored experiment", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_rows().row_count() == done.trials.len()
    });
    assert_eq!(rig.experiment().as_ref(), Some(done));
    let rows: Vec<_> = rig.panel().get_rows().iter().collect();
    assert!(
        rows.iter().all(|row| row.ranked && row.quality != "—"),
        "{rows:?}"
    );
}

// Slint shares its event-loop proxy across the process. Run each case in
// its own process and let the test harness control parallelism.
fn isolated(name: &str, depth: u8, scenario: fn(&Path, u8)) -> std::io::Result<()> {
    const CASE: &str = "SPLOT_STUDIO_WORKFLOW";
    if std::env::var(CASE).as_deref() == Ok(name) {
        let scratch = Scratch(
            std::env::temp_dir().join(format!("studio-app-workflow-{}", std::process::id())),
        );
        let _ = fs::remove_dir_all(&scratch.0);
        scenario(&scratch.0, depth);
        return Ok(());
    }

    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", name, "--nocapture"])
        .env(CASE, name)
        .output()?;
    assert!(
        output.status.success(),
        "{name} exited with {}.\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

// Derive the exact child filter from the test name.
macro_rules! workflow {
    ($name:ident, $scenario:ident, $depth:literal) => {
        #[test]
        fn $name() -> std::io::Result<()> {
            isolated(stringify!($name), $depth, $scenario)
        }
    };
}

workflow!(rd_curves_8_bit, curves, 8);
workflow!(rd_curves_10_bit, curves, 10);
workflow!(encode_compare_analyze_8_bit, encode_compare_analyze, 8);
workflow!(encode_compare_analyze_10_bit, encode_compare_analyze, 10);

fn curves(data: &Path, depth: u8) {
    fs::create_dir_all(data).unwrap_or_else(|e| unreachable!("{e}"));
    let short = data.join("three.y4m");
    fs::write(&short, clip(depth, 1, 3)).unwrap_or_else(|e| unreachable!("{e}"));
    let rd = Rig::start(data, short);
    compare_series(&rd);
    reopen_curves(rd);
}

fn encode_compare_analyze(scratch: &Path, depth: u8) {
    let data = scratch.join(format!("data-{depth}"));
    fs::create_dir_all(&data).unwrap_or_else(|e| unreachable!("{e}"));
    let source = scratch.join(format!("clip-{depth}.y4m"));
    fs::write(&source, y4m(depth, 0)).unwrap_or_else(|e| unreachable!("{e}"));
    let rig = Rig::start(&data, source.clone());
    happy_path(&rig, depth);
    cancellation(&rig);
    #[cfg(unix)]
    worker_loss(&rig);
    #[cfg(unix)]
    preflight_loss(&rig);
    experiment_failures(&rig, &source);
    let rig = experiment_continued(rig);
    let done = experiment_results(&rig, &source, depth);
    let rig = restart(rig);
    experiment_restored(&rig, &done);
    source_replacement(&rig, &source, depth);
}

fn compare_series(rig: &Rig) {
    rig.until("the short source", ANSWER_TIMEOUT, |_| {
        rig.window().get_can_encode()
    });
    queue_matrix(rig, "22 30 38 46", "9 10", 8);
    let experiment = settled(rig, "eight measured trials");
    let anchor = experiment
        .rd_points(10)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let test = experiment
        .rd_points(9)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let comparison =
        studio_domain::compare::rd::compare(&anchor, &test).unwrap_or_else(|e| unreachable!("{e}"));
    let window = rig.window();
    let curves = window.global::<studio_app::Curves>();
    let expected = format!(
        "BD-rate {:+.2}% · Test relative to anchor · {:.2}–{:.2} dB · 3 frames",
        comparison.percent, comparison.interval.low, comparison.interval.high
    );
    assert_eq!(curves.get_result(), expected);
    assert_eq!(curves.get_rows().row_count(), 8);
    assert!(curves.get_can_export());
    if experiment.format.bit_depth == 8 {
        analytic_reports(rig, &experiment).unwrap_or_else(|e| unreachable!("{e}"));
    }
    assert!(curves.get_method().contains(comparison.method));
    assert_eq!(curves.get_plot().anchor.matches('C').count(), 3);
    assert_eq!(curves.get_plot().test.matches('C').count(), 3);
    for (row, point) in curves.get_rows().iter().zip(anchor.iter().chain(&test)) {
        assert_eq!(row.crf, point.encode.requested.base.crf.get().to_string());
        assert_eq!(
            row.rate,
            format!("{:.1}", point.bits_per_second().unwrap_or_default())
        );
        assert_eq!(
            row.quality,
            format!("{:.3}", point.quality().unwrap_or_default())
        );
        assert!((0.0..=1.0).contains(&row.x_share) && (0.0..=1.0).contains(&row.y_share));
    }
    rig.press(Key::Escape);
    rig.until("close Trials", ANSWER_TIMEOUT, |rig| {
        !rig.panel().get_shown()
    });
    window.invoke_experiment_requested();
    rig.until("the Trials view", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_shown()
    });
    rig.press(Key::Backtab);
    rig.press(Key::Backtab);
    rig.press(Key::RightArrow);
    assert!(curves.get_active());
    rig.window().window().request_redraw();
    rig.frame();
    // From the view tabs, move past Close to the anchor and then the test.
    rig.press(Key::Tab);
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    assert_eq!(curves.get_anchor_index(), 1);
    assert_eq!(curves.get_test_index(), 0);
    let reversed =
        studio_domain::compare::rd::compare(&test, &anchor).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        curves
            .get_result()
            .contains(&format!("{:+.2}%", reversed.percent))
    );
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    assert_eq!(curves.get_anchor_index(), 0);
    assert_eq!(curves.get_test_index(), 1);
    assert_eq!(curves.get_result(), expected);
    assert!(curves.get_can_keep());
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert!(curves.get_reference().contains("Preset 10"));
    assert_eq!(rig.experiment().as_ref(), Some(&experiment));
    // Return through the tab list before removing the focused button.
    for _ in 0..4 {
        rig.press(Key::Backtab);
    }
    rig.press(Key::LeftArrow);
    assert!(!curves.get_active());
    queue_matrix(rig, "22 30 38 46", "9", 4);
    let next = settled(rig, "the second experiment");
    curves.set_active(true);
    assert_eq!(curves.get_result(), expected);
    assert_eq!(curves.get_anchor_index(), 1);
    assert_eq!(curves.get_test_index(), 0);
    assert_eq!(curves.get_rows().row_count(), 8);
    assert_ne!(
        next.trials[2].job.destination,
        experiment.trials[6].job.destination
    );
    open_curve_points(rig, &experiment.trials[1], &next.trials[2]);
    assert_eq!(rig.experiment().as_ref(), Some(&next));
}

fn open_curve_points(
    rig: &Rig,
    other: &studio_app::experiment::Trial,
    trial: &studio_app::experiment::Trial,
) {
    let window = rig.window();
    let curves = window.global::<studio_app::Curves>();
    curves.invoke_select(6);
    let filename = file_name(&trial.job.destination);
    assert!(curves.get_detail().contains(&filename));
    assert!(curves.get_can_open());
    curves.invoke_compare();
    assert_eq!(window.get_workspace(), WorkspaceView::Compare);
    rig.until("the exact point in Compare", ANSWER_TIMEOUT, |rig| {
        rig.compare().get_state() == CompareState::Ready
            && rig.compare().get_b().name == filename
            && rig.metrics().get_aggregate().row_count() > 0
    });
    window.invoke_experiment_requested();
    rig.until("the experiment", ANSWER_TIMEOUT, |rig| {
        rig.panel().get_shown()
    });
    curves.set_active(true);
    curves.invoke_select(1);
    let lowest = other
        .lowest
        .and_then(|p| p.b)
        .unwrap_or_else(|| unreachable!());
    curves.invoke_analyze();
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    rig.until("the exact point in Analyze", JOB_TIMEOUT, |_| {
        window
            .global::<TimelineUi>()
            .get_selection_detail()
            .contains(&format!(" Output {} ", lowest + 1))
    });
    assert!(
        window
            .global::<Analysis>()
            .get_documents()
            .iter()
            .any(|name| name.contains(&file_name(&other.job.destination)))
    );
}

fn reopen_curves(rig: Rig) {
    use studio_app::investigation::{self, Snapshot};

    // Analyze was opened from the second anchor point. Wait for the
    // corresponding journal write before saving the investigation.
    let view = rig
        .saved("the selected point in Analyze", |j| {
            j.view.workspace == journal::JournalWorkspace::Analyze && j.view.curves.is_some()
        })
        .view;
    let mut expected = view.experiment.clone().unwrap_or_else(|| unreachable!());
    let selection = view.curves.clone();
    let score = rig.window().global::<studio_app::Curves>().get_result();
    check_curve_report(&rig, &view, &score).unwrap_or_else(|e| unreachable!("{e}"));
    let path = rig.data.join("curves.json");
    let snapshot = Snapshot {
        view,
        codec_revision: Some(expected.codec.codec_revision.clone()),
        first_difference: None,
        semantic: None,
    };
    investigation::save(&path, snapshot, None).unwrap_or_else(|e| unreachable!("{e}"));
    let loaded = investigation::load(&path).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(loaded.refused, 0);
    assert_eq!(loaded.view.curves, selection);
    // An investigation file omits queue IDs. The local journal keeps them.
    let rig = rig.restart();
    rig.until("the restored RD comparison", ANSWER_TIMEOUT, |rig| {
        rig.window()
            .global::<studio_app::Curves>()
            .get_rows()
            .row_count()
            == 8
    });
    let curves = rig.window().global::<studio_app::Curves>();
    assert_eq!(curves.get_selected(), 1);
    assert!(curves.get_reference().contains("Preset 10"));
    assert_eq!(curves.get_result(), score);
    assert_eq!(rig.experiment().as_ref(), Some(&expected));
    for trial in &mut expected.trials {
        trial.item = None;
    }
    assert_eq!(loaded.view.experiment, Some(expected));
}

fn check_curve_report(
    rig: &Rig,
    view: &journal::JournalView,
    displayed: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    use studio_app::investigation::{OpenFile, read_open};
    use studio_domain::compare::rd::report::{COMMAND, Report};
    use studio_domain::task::{TASK_REPORT_SCHEMA, TaskReport};

    let experiment = view.experiment.as_ref().ok_or("no experiment")?;
    let selection = view.curves.as_ref().ok_or("no comparison")?;
    let result = selection.report(experiment, false)?;
    let task = TaskReport {
        schema: TASK_REPORT_SCHEMA,
        engine_version: env!("CARGO_PKG_VERSION").into(),
        studio_build_commit: studio_app::BUILD_COMMIT.map(str::to_owned),
        codec_revision: experiment.codec.codec_revision.clone(),
        command: COMMAND.into(),
        status: result.status(),
        publication_failure: None,
        result,
    };
    let path = rig.data.join("bd-rate.json");
    let csv = rig.data.join("bd-rate.csv");
    fs::write(&path, serde_json::to_vec(&task)?)?;
    let OpenFile::Result(view) = read_open(&path)? else {
        unreachable!("Expected BD-rate evidence.");
    };
    assert_eq!(view.summary(), task.result.summary());
    let run = || {
        std::process::Command::new(engine())
            .arg(COMMAND)
            .arg(&path)
            .args(["--json", "--csv"])
            .arg(&csv)
            .output()
    };
    let output = run()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checked = Report::read(&output.stdout)?.result;
    assert_eq!(checked, task.result);
    let bytes = checked.csv()?;
    assert_eq!(fs::read(&csv)?, bytes);
    let score = checked.into_pairs()[0].score()?;
    assert!(displayed.contains(&format!("{:+.2}%", score.percent)));
    let rows = std::str::from_utf8(&bytes)?;
    assert_eq!(rows.lines().count(), 9);
    for line in rows.lines().skip(1) {
        let percent = line
            .split(',')
            .nth(9)
            .ok_or("missing percentage")?
            .parse::<f64>()?;
        assert!((percent - score.percent).abs() <= 1e-10);
    }
    let collision = run()?;
    assert_eq!(collision.status.code(), Some(1));
    let failure = Report::read(&collision.stdout)?;
    assert_eq!(
        failure.status,
        studio_domain::task::TaskStatus::InfrastructureFailure
    );
    assert!(failure.publication_failure.is_some());
    assert_eq!(failure.result, task.result);
    let failed = rig.data.join("failed-delivery.json");
    fs::write(&failed, collision.stdout)?;
    let OpenFile::Result(view) = read_open(&failed)? else {
        unreachable!("Expected checked evidence after delivery failure.");
    };
    assert!(view.summary().ends_with(&task.result.summary()));
    assert_ne!(view.summary(), task.result.summary());
    assert_eq!(fs::read(&csv)?, bytes);
    Ok(())
}

// c13-rd-report. Reuse the two presets as a template. These synthetic
// measurements, file sizes and placeholder digests never enter the queue.
fn analytic_reports(
    rig: &Rig,
    template: &studio_app::experiment::Experiment,
) -> Result<(), Box<dyn std::error::Error>> {
    use studio_app::experiment::{Selection, TrialOutcome};
    use studio_app::investigation::{OpenFile, read_open};
    use studio_domain::compare::rd::report::{COMMAND, Report};
    use studio_domain::task::{TASK_REPORT_SCHEMA, TaskReport, TaskStatus};

    let mut command = std::process::Command::new(engine());
    command.arg(COMMAND);
    for (id, unit, scale) in [('a', 100, 1_u128), ('b', 80, 1), ('c', 80, 16)] {
        let mut experiment = template.clone();
        if id == 'b' {
            // Double the duration. This must not change the source weight.
            experiment.frame_rate.as_mut().ok_or("no frame rate")?.den *= 2;
        }
        for (i, trial) in experiment.trials.iter_mut().enumerate() {
            let Some(TrialOutcome::Completed { result, .. }) = &mut trial.outcome else {
                unreachable!("Expected a measured experiment.");
            };
            let test = trial.preset == 9;
            let index = 3 - i % 4;
            let bytes = (if test { unit } else { 100_u64 }) << index;
            let encode = result.encode.as_mut().ok_or("no job")?;
            encode.bytes = bytes;
            let file = encode.file.as_mut().ok_or("no output")?;
            file.fingerprint.len = bytes;
            file.digest.bytes = bytes;
            file.digest.sha256 = format!("{id}{i:063x}");
            let metric = trial.metrics.as_mut().ok_or("no PSNR")?;
            let identity = &mut metric.request.identity;
            identity.a.digest.as_mut().ok_or("no source")?.sha256 = id.to_string().repeat(64);
            identity.b.fingerprint = file.fingerprint;
            identity.b.digest = Some(file.digest.clone());
            let mse = (64_u128 >> index) * if test { scale } else { 1 };
            metric.sse = experiment
                .format
                .plane_samples()
                .map(|n| u128::from(n) * 3 * mse);
        }
        let result = Selection::default().report(&experiment, false)?;
        let file = TaskReport {
            schema: TASK_REPORT_SCHEMA,
            engine_version: env!("CARGO_PKG_VERSION").into(),
            studio_build_commit: None,
            codec_revision: experiment.codec.codec_revision,
            command: COMMAND.into(),
            status: result.status(),
            publication_failure: None,
            result,
        };
        let path = rig.data.join(format!("synthetic-{id}.json"));
        fs::write(&path, serde_json::to_vec(&file)?)?;
        command.arg(path);
    }
    let path = rig.data.join("combined.json");
    let output = command.args(["--json", "--report"]).arg(&path).output()?;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(fs::read(&path)?, output.stdout);
    let checked = Report::read(&output.stdout)?;
    assert_eq!(checked.status, TaskStatus::Partial);
    let OpenFile::Result(view) = read_open(&path)? else {
        unreachable!("Expected combined evidence.");
    };
    assert_eq!(view.summary(), checked.result.summary());
    assert!(view.summary().contains("2 of 3"));
    assert!(view.summary().contains("-10.5572809000%"));
    let csv = rig.data.join("combined.csv");
    let output = std::process::Command::new(engine())
        .arg(COMMAND)
        .arg(&path)
        .arg("--csv")
        .arg(&csv)
        .output()?;
    assert_eq!(output.status.code(), Some(4));
    assert!(std::str::from_utf8(&output.stdout)?.contains(view.summary()));
    assert_eq!(fs::read(&csv)?, checked.result.csv()?);
    verify_corpus_csv(&fs::read_to_string(csv)?)?;
    let pairs = checked.result.into_pairs();
    assert!(pairs[0].score()?.percent.abs() < 1e-10);
    assert!((pairs[1].score()?.percent + 20.).abs() < 1e-10);
    assert_eq!(
        pairs[2].score(),
        Err(studio_domain::compare::rd::Refusal::NoOverlap)
    );
    Ok(())
}

fn verify_corpus_csv(csv: &str) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(csv.lines().count(), 25);
    for (i, row) in csv.lines().skip(1).enumerate() {
        let aggregate = row.split(',').nth(12).ok_or("missing corpus column")?;
        if i < 16 {
            assert!((aggregate.parse::<f64>()? + 10.557_280_900_008_41).abs() <= 1e-10);
        } else {
            assert_eq!(aggregate, "");
        }
    }
    Ok(())
}
