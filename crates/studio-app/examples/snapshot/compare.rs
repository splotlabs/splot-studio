// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compare scenarios: the app's real session and the real inspect engine
//! (`splot-studio-engine`, built in the same profile beside `examples/`)
//! on the committed redistributable fixtures under
//! `tests/fixtures/c01-reference-layout/`, written to a temporary folder.
//!
//! `compare-empty` shows the unpaired Side A / Side B cards.
//! `compare-reference-setup` shows the external reference import setup
//! (with a raw-layout validation error when `long` is passed).
//! `compare-ready` pairs two compatible 8-bit AV2 streams, renders their
//! decoded pictures side by side, completes the first-difference scan, and
//! measures native PSNR/MSE metrics.
//! `compare-incompatible` pairs an 8-bit stream with a 10-bit stream to show
//! the truthful incompatibility verdict and refused metric state.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use studio_app::compare::pictures::{self, Stage};
use studio_app::compare::{self, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::metrics;
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_domain::compare::Side;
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

/// A Compare session over the real inspect engine, and the temporary folder of
/// its copied fixtures.
pub struct Scenario {
    pub session: Session,
    rx: Receiver<(Route, Delivery)>,
    folder: PathBuf,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Scenario {
    fn file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let path = self.folder.join(name);
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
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
        if let Some(mode) = mode {
            let _ = self
                .session
                .compare_pictures_input(pictures::Input::Mode(mode));
        }
        self.wait_until(|session| {
            pictures::view(session.compare_pictures()).stage == Stage::Picture
        })
    }

    /// Renders all Compare workspace globals onto `window`.
    pub fn render(&self, window: &studio_app::AppWindow) {
        studio_app::render(window, self.session.state(), Instant::now());
        studio_app::render_compare(window, self.session.compare());
        studio_app::render_first_difference(window, &self.session);
        studio_app::render_metrics(window, self.session.compare(), self.session.metrics());
        studio_app::render_compare_pictures(window, self.session.compare_pictures());
        studio_app::render_compare_actions(window, &self.session);
        studio_app::render_jobs(window, &self.session.jobs());
    }
}

/// The Compare state of `name`, or `Ok(None)` when `name` is not a Compare
/// scenario.
pub fn scenario(name: &str, long: bool) -> Result<Option<Scenario>, String> {
    if !name.starts_with("compare-") {
        return Ok(None);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let engine = exe
        .parent()
        .and_then(|examples| examples.parent())
        .map(|profile| profile.join(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX)))
        .filter(|path| path.is_file())
        .ok_or("build the engine first: cargo build -p studio-engine")?;
    let folder =
        std::env::temp_dir().join(format!("studio-compare-snapshot-{}", std::process::id()));
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut scenario = Scenario {
        session: Session::new(AppState::default(), Ok(engine), post, None),
        rx,
        folder,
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
        "compare-ready" => {
            scenario.load_pair(
                ("baseline-8bit.ivf", IVF_8BIT_A),
                ("candidate-8bit.ivf", IVF_8BIT_B),
                Some(1),
            )?;
            let _ = scenario.session.find_first_difference();
            scenario.wait_until(|session| session.first_difference().is_some())?;
            let _ = scenario.session.metrics_input(metrics::Input::Measure);
            scenario.wait_until(|session| session.metrics().can_export())?;
        }
        "compare-incompatible" => {
            scenario.load_pair(
                ("stream-8bit.ivf", IVF_8BIT_A),
                ("stream-10bit.ivf", IVF_10BIT_B),
                None,
            )?;
        }
        other => return Err(format!("unknown compare scenario {other:?}")),
    }

    Ok(Some(scenario))
}
