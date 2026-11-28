// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Encode → Compare → Analyze → revised Encode workflow in the whole
//! app: the real compiled window with every callback wired, the real engine
//! and real files, once with an 8-bit and once with a 10-bit source.
//!
//! One scenario at each depth: an encode and its verification, Compare
//! with Source from the result, the aligned pictures and their metrics, a
//! compared output opened in Analyze with a reference followed and the way
//! back, a validation and the way back, Compare with Source again as a
//! check of both files, Clone Settings with a changed setting and a second
//! encode, both measurements kept apart, and a result that changes outside
//! Studio. The same scenario then runs with a stopped pair read, a
//! cancelled encode, a killed encoder process, a restart and a replaced
//! source. The window is driven through its own callbacks; the journal on
//! disk shows what the jobs recorded.
//!
//! Runs headless on Slint's software renderer: one test function, because a
//! process has one Slint platform. Build the engine first (`cargo build -p
//! studio-engine`, same profile). The killed process is found with `ps`, so
//! that part runs on Unix only.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{self, EventLoopProxy, Platform, WindowAdapter};
use slint::{ComponentHandle, EventLoopError, LogicalSize, Model, PlatformError, Rgb8Pixel};
use studio_app::engine::ENGINE_NAME;
use studio_app::journal::{self, Journal, JournalItem, JournalState, Loaded};
use studio_app::{
    Analysis, AppWindow, ComparePictures, CompareState, Comparison, JobAction, JobView,
    QualityMetrics, References, StageState, Studio, TimelineUi, WorkspaceView,
};
use studio_domain::compare::Reference;
use studio_domain::job::{JobReport, JobSpec};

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
    let (width, height) = (64_usize, 36_usize);
    let format = if depth == 8 {
        "C420jpeg"
    } else {
        "C420p10 XYSCSS=420P10"
    };
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 {format}\n").into_bytes();
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    for f in 0..FRAMES {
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
}

impl Rig {
    fn install() -> (Receiver<Event>, Rc<RefCell<Rc<MinimalSoftwareWindow>>>) {
        let window = Rc::new(RefCell::new(MinimalSoftwareWindow::new(
            RepaintBufferType::NewBuffer,
        )));
        let (tx, events) = mpsc::channel();
        platform::set_platform(Box::new(Headless {
            window: window.clone(),
            events: tx,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        (events, window)
    }

    fn open(
        events: Receiver<Event>,
        platform: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
        data: &Path,
        sources: Vec<PathBuf>,
    ) -> Self {
        *platform.borrow_mut() = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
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
        }
    }

    /// Quits and starts again on the same data folder.
    fn restart(self) -> Self {
        let Self {
            studio,
            events,
            platform,
            data,
        } = self;
        studio
            .window()
            .hide()
            .unwrap_or_else(|error| unreachable!("{error}"));
        drop(studio);
        while let Ok(event) = events.try_recv() {
            event();
        }
        Self::open(events, platform, &data, Vec::new())
    }

    /// Ends the app and gives the platform back for the next scenario.
    fn close(self) -> (Receiver<Event>, Rc<RefCell<Rc<MinimalSoftwareWindow>>>) {
        let Self {
            studio,
            events,
            platform,
            ..
        } = self;
        drop(studio);
        while let Ok(event) = events.try_recv() {
            event();
        }
        (events, platform)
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

    /// Runs timers, posted closures and frames until `done` holds. A frame
    /// lays the window out, so the picture area reports its size.
    fn until(&self, what: &str, timeout: Duration, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            platform::update_timers_and_animations();
            self.frame();
            if done(self) {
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
        let native = self.window().window();
        let size = native.size();
        let width = size.width as usize;
        let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
        native.request_redraw();
        self.platform.borrow().draw_if_needed(|renderer| {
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
    // Post-encode verification: every check that ran passed. The
    // independent AVM decode is not in this build (#24) and says so.
    let checks: Vec<_> = window.get_job_checks().iter().collect();
    assert!(checks.iter().any(|check| check.outcome == "Passed"));
    for check in &checks {
        let independent = check.name.contains("AVM") && check.outcome == "Not run";
        assert!(
            check.outcome == "Passed" || independent,
            "{}: {} {}",
            check.name,
            check.outcome,
            check.detail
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
    assert_eq!(b.analyze_text, "Open Output 4 in Analyze");
    rig.compare().invoke_analyze(1);
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    let timeline = window.global::<TimelineUi>();
    rig.until("output 4 in Analyze", JOB_TIMEOUT, |_| {
        timeline.get_selection_detail().contains("Output 4")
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
            .get_notice()
            .contains("reads both files again"),
        "{}",
        rig.compare().get_notice()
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
        shown(rig) && rig.compare().get_b_actions().analyze_text == "Open Output 6 in Analyze"
    });
    rig.compare().invoke_analyze(1);
    rig.until("output 6 in Analyze", ANSWER_TIMEOUT, |_| {
        timeline.get_selection_detail().contains("Output 6")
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
        ended(rig.encode_state(1).as_ref())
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
                && !rig
                    .compare()
                    .get_notice()
                    .contains("reads both files again")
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
            !rig.compare()
                .get_notice()
                .contains("reads both files again")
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
/// Convert: returns once the encoder writes its temporary file, so a stop
/// or a kill lands in the encode, not in its preflight.
fn slow_encode(rig: &Rig) -> usize {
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
    rig.until("the encoder output", JOB_TIMEOUT, |rig| {
        matches!(
            rig.encode_state(index),
            Some(JournalState::Running {
                partial: Some(_),
                ..
            })
        )
    });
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
    rig.until("the lost job", JOB_TIMEOUT, |rig| {
        ended(rig.encode_state(lost).as_ref())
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
}

#[test]
fn a_result_compares_opens_in_analyze_and_encodes_again_at_both_depths() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("studio-app-workflow-{}", std::process::id())));
    let _ = fs::remove_dir_all(&scratch.0);
    let (mut events, mut platform) = Rig::install();
    for depth in [8, 10] {
        let data = scratch.0.join(format!("data-{depth}"));
        fs::create_dir_all(&data).unwrap_or_else(|e| unreachable!("{e}"));
        let source = scratch.0.join(format!("clip-{depth}.y4m"));
        fs::write(&source, y4m(depth, 0)).unwrap_or_else(|e| unreachable!("{e}"));
        let rig = Rig::open(events, platform, &data, vec![source.clone()]);
        happy_path(&rig, depth);
        cancellation(&rig);
        #[cfg(unix)]
        worker_loss(&rig);
        let rig = restart(rig);
        source_replacement(&rig, &source, depth);
        (events, platform) = rig.close();
    }
}
