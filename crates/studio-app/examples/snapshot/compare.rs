// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compare scenarios: the app's real session and the real inspect engine
//! (`splot-studio-engine`, built in the same profile beside `examples/`)
//! on the committed redistributable fixtures under
//! `tests/fixtures/c01-reference-layout/`, written to an exclusively created
//! temporary folder.
//!
//! `compare-empty` shows the unpaired Side A / Side B cards (no engine needed).
//! `compare-reference-setup` shows the external reference import setup
//! (with a raw-layout validation error when `long` is passed; no engine needed).
//! `compare-pq` shows native Y planes and `compare-hlg` shows a signed difference.
//! `compare-seek` shows the last requested pair after three playback seeks.
//! `compare-zoom-pending` retains both panes during a scale change.
//! `compare-ready` pairs two compatible 8-bit AV2 streams, renders their
//! decoded pictures side by side, completes the first-difference scan, settles
//! the mismatch picture and sample readout, and verifies measured native
//! PSNR/MSE metrics.
//! `compare-incompatible` pairs an 8-bit stream with a 10-bit stream, asserts
//! the bit-depth incompatibility verdict, and settles the decoded picture.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle as _, Model as _};
use studio_app::compare::pictures::{self, Stage};
use studio_app::compare::{self, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::metrics;
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_domain::compare::metrics::{MetricEnd, Psnr};
use studio_domain::compare::{Compatibility, DomainMismatch, DomainProperty, Side};
use studio_domain::preview::GrainPolicy;

const IVF_8BIT_A: &[u8] =
    include_bytes!("../../../../tests/fixtures/c01-reference-layout/c01-reference-layout-8bit.ivf");
const IVF_8BIT_B: &[u8] = include_bytes!(
    "../../../../tests/fixtures/c01-reference-layout/c01-reference-layout-changed-8bit.ivf"
);
const IVF_10BIT_B: &[u8] = include_bytes!(
    "../../../../tests/fixtures/c01-reference-layout/c01-reference-layout-10bit.ivf"
);
const RAW_8BIT_A: &[u8] =
    include_bytes!("../../../../tests/fixtures/c01-reference-layout/layout-8bit-a.yuv");

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh unique temporary directory exclusively (never reuses an
/// existing path or follows a planted symlink).
fn create_unique_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let (secs, nanos) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or((0, 0), |d| (d.as_secs(), u64::from(d.subsec_nanos())));
    for _ in 0..64 {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let tag =
            secs.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (nanos << 32) ^ (u64::from(pid) << 16) ^ seq;
        let dir = base.join(format!("studio-cmp-{tag:016x}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(format!("cannot create snapshot temp dir: {err}")),
        }
    }
    Err("cannot allocate a unique temporary directory for compare snapshot".into())
}

fn find_engine() -> Result<PathBuf, String> {
    if let Some(app) = option_env!("CARGO_BIN_EXE_splot-studio") {
        return Ok(PathBuf::from(app)
            .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX)));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.parent()
        .and_then(|examples| examples.parent())
        .map(|profile| profile.join(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX)))
        .filter(|path| path.is_file())
        .ok_or_else(|| "build the engine first: cargo build -p studio-engine".to_owned())
}

/// A Compare session over the real inspect engine, and the temporary folder of
/// its copied fixtures.
pub struct Scenario {
    // Keep the large session out of the nested snapshot renderer stack frames.
    pub session: Box<Session>,
    rx: Receiver<(Route, Delivery)>,
    folder: PathBuf,
    /// What the table of pairs reports about the rows in view.
    view: std::rc::Rc<std::cell::RefCell<Option<metrics::Input>>>,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        // Stop engine workers before deleting fixtures so Windows releases file handles.
        let _ = self.session.shutdown();
        if let Err(err) = std::fs::remove_dir_all(&self.folder)
            && err.kind() != ErrorKind::NotFound
        {
            eprintln!(
                "snapshot: cannot remove temporary folder {}: {err}",
                self.folder.display()
            );
        }
    }
}

impl Scenario {
    fn file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let path = self.folder.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(path)
    }

    fn wait_until(&mut self, ready: impl Fn(&Session) -> bool) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready(&self.session) {
            let left = deadline.saturating_duration_since(Instant::now());
            let (route, delivery) = self
                .rx
                .recv_timeout(left)
                .map_err(|e| format!("The engine did not answer ({e})."))?;
            self.session.deliver(route, delivery, Instant::now());
        }
        Ok(())
    }

    fn pick_side(&mut self, side: Side, path: PathBuf) {
        let _ = self
            .session
            .compare_input(compare::Input::Pick(side), Instant::now());
        let generation = self.session.compare_dialog_generation();
        let _ = self.session.compare_picked_for(generation, Some(path));
    }

    fn load_pair(
        &mut self,
        a: (&str, &[u8]),
        b: (&str, &[u8]),
        mode: Option<usize>,
    ) -> Result<(), String> {
        self.open_pair(a, b)?;
        if let Some(mode) = mode {
            let _ = self
                .session
                .compare_pictures_input(pictures::Input::Mode(mode));
        }
        self.wait_until(|session| {
            pictures::view(session.compare_pictures()).stage == Stage::Picture
        })
    }

    fn open_pair(&mut self, a: (&str, &[u8]), b: (&str, &[u8])) -> Result<(), String> {
        let a_path = self.file(a.0, a.1)?;
        let b_path = self.file(b.0, b.1)?;
        self.pick_side(Side::A, a_path);
        self.pick_side(Side::B, b_path);
        self.wait_until(|session| {
            !session.comparing() && matches!(session.compare().status(), Status::Ready(_))
        })?;
        let _ = self
            .session
            .compare_pictures_input(pictures::Input::Resized {
                width: 1200,
                height: 360,
                gap: 4,
            });
        Ok(())
    }

    /// Stop at the first displayed pair of this generation, before the end event.
    pub fn wait_for_seek(&mut self, row: u64) -> Result<(), String> {
        let generation = self.session.compare_pictures().requests();
        self.wait_until(|session| {
            let view = pictures::view(session.compare_pictures());
            view.presented.is_some_and(|(g, _)| g == generation) || !view.playing
        })?;
        let view = pictures::view(self.session.compare_pictures());
        if !view.playing
            || !matches!(view.presented, Some((g, position))
            if g == generation && position.a == Some(row) && position.b == Some(row))
        {
            return Err(format!(
                "Expected the requested pair at row {row}. Got {:?}.",
                view.presented
            ));
        }
        Ok(())
    }

    /// Shows the files in a fixed folder. The width of the real path decides
    /// how many lines it takes, and the real folder has a random name.
    fn fix_paths(&self, window: &studio_app::AppWindow) {
        let folder = self.folder.display().to_string();
        let comparison = window.global::<studio_app::Comparison<'_>>();
        for side in [comparison.get_a(), comparison.get_b()] {
            for (row, text) in side.exact.iter().enumerate() {
                if text.contains(&folder) {
                    let shown = text.replace(&folder, "/tmp/studio-compare");
                    side.exact.set_row_data(row, shown.into());
                }
            }
        }
    }

    /// Renders all Compare workspace globals onto `window`.
    pub fn render(&self, window: &studio_app::AppWindow) {
        let view = self.view.clone();
        studio_app::bind_metrics(window, move |input| {
            if matches!(input, metrics::Input::View { .. }) {
                view.replace(Some(input));
            }
        });
        studio_app::render(window, self.session.state(), Instant::now());
        studio_app::render_compare(window, self.session.compare());
        self.fix_paths(window);
        studio_app::render_first_difference(window, &self.session);
        studio_app::render_metrics(window, self.session.compare(), self.session.metrics());
        studio_app::render_compare_pictures(window, self.session.compare_pictures());
        studio_app::render_compare_actions(window, &self.session);
        studio_app::render_jobs(window, &self.session.jobs());
    }
}

/// Fills the table of pairs for the view of the last frame, as the app does.
#[allow(dead_code, reason = "tests include this file and draw no such frame")]
pub fn fill_view(scenario: &mut Scenario, window: &studio_app::AppWindow) {
    if let Some(input) = scenario.view.take() {
        let _ = scenario.session.metrics_input(input);
        scenario.render(window);
    }
}

/// The Compare state of `name`, or `Ok(None)` when `name` is not a Compare
/// scenario.
pub fn scenario(name: &str, long: bool) -> Result<Option<Scenario>, String> {
    if !name.starts_with("compare-") {
        return Ok(None);
    }
    let engine = match name {
        "compare-empty" | "compare-reference-setup" => {
            Err("No engine is required for this compare snapshot scenario.".to_owned())
        }
        "compare-ready"
        | "compare-zoom-pending"
        | "compare-seek"
        | "compare-incompatible"
        | "compare-pq"
        | "compare-hlg" => Ok(find_engine()?),
        other => return Err(format!("unknown compare scenario {other:?}")),
    };
    let folder = create_unique_dir()?;
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut scenario = Scenario {
        session: Box::new(Session::new(AppState::default(), engine, post, None)),
        rx,
        folder,
        view: std::rc::Rc::default(),
    };
    scenario.session.dispatch(
        Intent::WorkspaceRequested(Workspace::Compare),
        Instant::now(),
    );

    match name {
        "compare-empty" => {}
        "compare-reference-setup" => {
            let reference = scenario.file(
                if long {
                    "2026-11-20-reference-capture-uncompressed-yuv420-8bit-long-filename.yuv"
                } else {
                    "reference-8bit.yuv"
                },
                RAW_8BIT_A,
            )?;
            let _ = scenario
                .session
                .compare_input(compare::Input::PickReference, Instant::now());
            let generation = scenario.session.compare_dialog_generation();
            let _ = scenario
                .session
                .compare_picked_for(generation, Some(reference));
            if long {
                let _ = scenario.session.compare_input(
                    compare::Input::ImportReference {
                        raw: true,
                        grain: GrainPolicy::Skip,
                        layout: "{ invalid layout json".into(),
                    },
                    Instant::now(),
                );
            }
        }
        "compare-ready" => run_ready(&mut scenario)?,
        "compare-pq" | "compare-hlg" => run_hdr(&mut scenario, name == "compare-pq")?,
        "compare-zoom-pending" => {
            scenario.load_pair(
                ("baseline-8bit.ivf", IVF_8BIT_A),
                ("candidate-8bit.ivf", IVF_8BIT_B),
                Some(1),
            )?;
            scenario
                .session
                .compare_pictures_input(pictures::Input::Zoom(3));
        }
        "compare-seek" => {
            scenario.load_pair(
                ("baseline-8bit.ivf", IVF_8BIT_A),
                ("candidate-8bit.ivf", IVF_8BIT_B),
                Some(1),
            )?;
            scenario
                .session
                .compare_pictures_input(pictures::Input::PlayPause);
            for row in [1, 0, 3] {
                scenario
                    .session
                    .compare_pictures_input(pictures::Input::Seek(row));
            }
            scenario.wait_for_seek(3)?;
        }
        "compare-incompatible" => run_incompatible(&mut scenario)?,
        other => return Err(format!("unknown compare scenario {other:?}")),
    }

    Ok(Some(scenario))
}

fn run_hdr(scenario: &mut Scenario, pq: bool) -> Result<(), String> {
    let (a, b, point) = if pq {
        (
            include_bytes!("../../../../tests/fixtures/c20-comparison/pq-a.ivf").as_slice(),
            include_bytes!("../../../../tests/fixtures/c20-comparison/pq-b.ivf").as_slice(),
            31,
        )
    } else {
        (
            include_bytes!("../../../../tests/fixtures/c20-comparison/hlg-a.ivf").as_slice(),
            include_bytes!("../../../../tests/fixtures/c20-comparison/hlg-b.ivf").as_slice(),
            367,
        )
    };
    scenario.open_pair(("reference.ivf", a), ("candidate.ivf", b))?;
    let session = &mut scenario.session;
    session.compare_pictures_input(pictures::Input::Mode(1));
    session.compare_pictures_input(pictures::Input::Surface(1));
    if !pq {
        session.compare_pictures_input(pictures::Input::Mode(3));
        session.compare_pictures_input(pictures::Input::Signed(true));
    }
    session.compare_pictures_input(pictures::Input::Sample(Some(point), Some(point)));
    scenario.wait_until(|session| {
        let view = pictures::view(session.compare_pictures());
        view.current && !view.sample_copy.is_empty()
    })
}

fn run_ready(scenario: &mut Scenario) -> Result<(), String> {
    scenario.load_pair(
        ("baseline-8bit.ivf", IVF_8BIT_A),
        ("candidate-8bit.ivf", IVF_8BIT_B),
        Some(1),
    )?;
    let _ = scenario.session.find_first_difference();
    scenario.wait_until(|session| session.first_difference().is_some())?;
    let _ = scenario.session.metrics_input(metrics::Input::Measure);
    // Wait for metrics completion AND the mismatch row's decoded picture +
    // exact sample readout (first mismatch is on output 2, Y(17, 9)).
    scenario.wait_until(|session| {
        if !session.metrics().can_export() {
            return false;
        }
        let view = pictures::view(session.compare_pictures());
        view.stage == Stage::Picture && view.row == 2 && !view.sample_copy.is_empty()
    })?;
    let saved = scenario
        .session
        .metrics()
        .saved()
        .ok_or("compare-ready did not record completed metrics")?;
    if saved.measured != 4 || saved.end != MetricEnd::Complete {
        return Err(format!(
            "compare-ready expected 4 complete measured pairs, got {} ({:?})",
            saved.measured, saved.end
        ));
    }
    let scores = saved.scores();
    let peak = (1_u32 << saved.request.format.bit_depth) - 1;
    let valid_mse = scores.all.mse().is_some_and(|m| m > 0.0 && m.is_finite());
    let valid_psnr =
        matches!(scores.all.psnr(peak), Psnr::Decibels(db) if db.is_finite() && db > 0.0);
    if saved.sse[0] == 0 || !valid_mse || !valid_psnr {
        return Err(format!(
            "compare-ready measured unexpected metrics: sse={:?}, mse={:?}, psnr={:?}",
            saved.sse,
            scores.all.mse(),
            scores.all.psnr(peak)
        ));
    }
    Ok(())
}

fn run_incompatible(scenario: &mut Scenario) -> Result<(), String> {
    scenario.load_pair(
        ("stream-8bit.ivf", IVF_8BIT_A),
        ("stream-10bit.ivf", IVF_10BIT_B),
        None,
    )?;
    let incompatible = matches!(
        scenario.session.compare().status(),
        Status::Ready(compared)
            if matches!(
                compared.compatibility(),
                Compatibility::Refused { reasons }
                    if reasons.contains(&DomainMismatch::Differs(DomainProperty::BitDepth))
            )
    );
    if !incompatible {
        return Err("compare-incompatible did not report a bit-depth mismatch".into());
    }
    Ok(())
}
