// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;
use std::sync::Mutex;
use studio_app::recovery::{Disk, FileState, Kind, RealDisk};
use studio_domain::export::{ExportFormat, ExportRange, ExportRequest, ExportSampleFormat};
use studio_domain::job::{ChromaLayout, WirePath};
use studio_domain::preview::GrainPolicy;

pub(super) fn shared_worker_and_restore(rig: &mut Rig) -> Result<(), Box<dyn std::error::Error>> {
    use studio_app::jobs::Work;

    let scratch = Scratch::new("export-jobs");
    let input = scratch.media("export-source.y4m");
    let pending = scratch.media("waiting-encode.y4m");
    write_y4m(&input, 32, 32, 3);
    write_y4m(&pending, 64, 48, 4);
    let source_path = open_export_fixture(rig, &scratch, input);
    let source = rig
        .session()
        .export_sources()
        .pop()
        .ok_or("no complete source digest")?;
    assert_eq!(source.source.path.to_path_buf()?, source_path);
    let request = |path: &Path| ExportRequest {
        source: source.source.clone(),
        range: ExportRange::Inclusive { first: 1, last: 2 },
        layer: None,
        grain: GrainPolicy::Skip,
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        frame_rate: None,
        expected: Some(ExportSampleFormat {
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
        }),
        format: ExportFormat::Hashes {
            path: WirePath::from_path(path),
        },
    };
    rig.dispatch(Intent::FilesOpened(vec![pending]));
    rig.settle("the second encode was probed", |s| {
        s.state().startable_count() == 1
    });
    rig.dispatch(Intent::ConvertRequested);
    let first = scratch.media("first.hashes.json");
    rig.session().export_start(vec![request(&first)]);
    rig.settle("the export output check", |s| !s.export_checking());
    assert!(rig.session().export_notice().is_none());
    let last = |s: &Session| {
        s.jobs()
            .into_iter()
            .rfind(|j| matches!(j.work, Work::Export(_)))
            .map(|j| j.state)
    };
    assert_eq!(last(rig.session()), Some(State::Queued));
    rig.settle("Encode released the worker and the export finished", |s| {
        !s.export_active()
    });
    assert_eq!(last(rig.session()), Some(State::Completed));
    let original = fs::read(&first)?;
    assert_ne!(original, [] as [u8; 0]);

    let retry = scratch.media("retry-source.y4m");
    write_y4m(&retry, 32, 32, 2);
    rig.dispatch(Intent::FilesOpened(vec![retry]));
    rig.settle("the third encode was probed", |s| {
        s.state().startable_count() == 1
    });
    let second = scratch.media("second.hashes.json");
    rig.session().export_start(vec![request(&second)]);
    rig.settle("the export output check", |s| !s.export_checking());
    rig.dispatch(Intent::ConvertRequested);
    assert_eq!(rig.session().state().items()[2].state(), ItemState::Waiting);
    assert_eq!(last(rig.session()), Some(State::Running));
    rig.settle("Export released the worker and Encode finished", |s| {
        !s.export_active() && s.state().items()[2].state() == ItemState::Completed
    });
    assert_eq!(last(rig.session()), Some(State::Completed));
    assert_eq!(fs::read(&second)?, original);

    rig.session().export_start(vec![request(&first)]);
    rig.settle("the existing output was refused", |s| !s.export_active());
    assert_eq!(last(rig.session()), Some(State::Failed));
    assert_eq!(fs::read(&first)?, original);

    #[cfg(unix)]
    {
        let destination = scratch.media("interrupted.hashes.json");
        kill_before_proceed(rig, request(&destination), &destination, &source_path)?;
    }
    let destination = scratch.media("held.hashes.json");
    held_disk(rig, &request(&destination), &destination)?;

    rig.start(&scratch);
    let states: Vec<_> = rig
        .session()
        .jobs()
        .into_iter()
        .filter(|job| matches!(job.work, Work::Export(_)))
        .map(|job| job.state)
        .collect();
    assert_eq!(
        states.get(..3),
        Some([State::Completed, State::Completed, State::Failed].as_slice())
    );
    #[cfg(unix)]
    assert_eq!(states.get(3), Some(&State::Interrupted));
    assert_eq!(fs::read(&first)?, original);
    rig.stop();
    Ok(())
}

pub(super) fn stage_region(rig: &mut Rig) -> Result<(), Box<dyn std::error::Error>> {
    use studio_app::analysis::StageInput;
    use studio_app::jobs::Work;

    let scratch = Scratch::new("stage-export");
    let input = scratch.media("chroma.ivf");
    let out = scratch.media("residual.stage");
    let bytes = include_bytes!(
        "../../../studio-engine/tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
    );
    fs::write(&input, bytes)?;
    rig.start(&scratch);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    for action in [
        Input::Open(vec![input.clone()]),
        Input::GoTo("7835".into()),
        Input::EvidenceView(6),
        Input::Stage(StageInput::Plane(1)),
        Input::Stage(StageInput::Pixel("0".into(), "0".into())),
        Input::Stage(StageInput::Advanced(true)),
        Input::Stage(StageInput::Step(1)),
        Input::Stage(StageInput::WholePlane),
        Input::Stage(StageInput::Gain(2)),
        Input::Stage(StageInput::Zoom(2)),
    ] {
        rig.input(action);
        rig.settle("the U stage", |s| !reading(s));
    }
    let doc = rig.session().analysis().shown().ok_or("Missing source")?;
    let residual = doc.stage_export().ok_or("Missing residual")?;
    assert_eq!((residual.region.width, residual.region.height), (67, 69));
    let reference = studio_domain::stages::StageRegion {
        stage: studio_domain::stages::DecodeStage::Reference,
        ..residual.clone()
    };
    // The selection changed while the native file chooser was open.
    rig.session().export_stage(reference, &out);
    assert!(rig.session().export_notice().is_some() && !out.exists());
    rig.session().export_stage(residual, &out);
    rig.settle("stage publication", |s| !s.export_active());
    assert_eq!(rig.session().export_notice(), None);
    let data = fs::read(&out)?;
    let header = data
        .iter()
        .position(|&b| b == b'\n')
        .ok_or("Missing layout")?
        + 1;
    // U(32,32) starts tile five after four status bytes and one tile row plus 32 columns.
    let at = header + 5 + 4 * (67 * 32 + 32 * 32);
    assert_eq!(i32::from_le_bytes(data[at..at + 4].try_into()?), -184);
    assert_eq!(fs::read(input)?, bytes);
    rig.stop();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(scratch.journal())?)?;
    assert_eq!(saved["version"], 26);
    let journal::Loaded::Found(mut queue) = journal::load(&scratch.journal()) else {
        return Err("Missing stage journal".into());
    };
    queue.exports = studio_app::export_jobs::ExportJobs::default();
    let ordinary: serde_json::Value = serde_json::from_slice(&journal::encode(&queue)?)?;
    assert_eq!(ordinary["version"], 22);
    rig.start(&scratch);
    let jobs = rig.session().jobs();
    let job = jobs
        .iter()
        .find(|j| matches!(j.work, Work::Export(_)))
        .ok_or("Missing restored stage job")?;
    assert_eq!(job.state, State::Completed);
    let line = studio_app::present::jobs::line(job);
    assert_eq!(line.kind, "Export stage");
    assert!(line.detail.contains("67 × 69 native samples"));
    rig.stop();
    Ok(())
}

fn open_export_fixture(rig: &mut Rig, scratch: &Scratch, input: PathBuf) -> PathBuf {
    rig.start(scratch);
    rig.dispatch(Intent::FilesOpened(vec![input]));
    rig.settle("the export fixture was probed", |s| {
        s.state().startable_count() == 1
    });
    rig.dispatch(Intent::ConvertRequested);
    rig.settle("the export fixture was encoded", |s| {
        s.state().items()[0].state() == ItemState::Completed
    });
    let source_path = rig.session().state().items()[0].destination().path.clone();
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    rig.input(Input::Open(vec![source_path.clone()]));
    rig.settle("the export source was read", |s| !reading(s));
    source_path
}

#[cfg(unix)]
fn kill_before_proceed(
    rig: &mut Rig,
    request: ExportRequest,
    destination: &Path,
    source_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    rig.session().export_start(vec![request]);
    let (temporary, can_remove) = loop {
        let (route, delivery) = rig.rx.recv_timeout(ANSWER_TIMEOUT)?;
        let partial = match &delivery {
            Delivery::Event(event) => match &event.body {
                studio_domain::protocol::Event::ExportPrepared { files } => {
                    let file = files.first().ok_or("no temporary file")?;
                    let known = file.identity.as_ref().and_then(|id| id.created).is_some()
                        && file
                            .parent_identity
                            .as_ref()
                            .and_then(|id| id.created)
                            .is_some();
                    Some((file.partial.to_path_buf()?, known))
                }
                _ => None,
            },
            _ => None,
        };
        rig.session().deliver(route, delivery, Instant::now());
        if let Some(partial) = partial {
            break partial;
        }
    };
    // The worker is waiting for the journal reply. The test has not
    // delivered that reply, so the destination cannot have changed.
    assert!(temporary.is_file());
    let children = engine_children("worker").ok_or("could not list workers")?;
    let [pid] = children.as_slice() else {
        return Err("expected one export worker".into());
    };
    assert!(
        std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()?
            .success()
    );
    rig.settle("the export worker exited", |s| !s.export_active());
    assert_eq!(
        rig.session().jobs().last().map(|job| job.state),
        Some(State::Interrupted)
    );
    assert_eq!(temporary.exists(), !can_remove);
    assert!(!destination.exists());
    assert!(fs::read(source_path)?.starts_with(b"DKIF"));
    Ok(())
}

/// The real disk, except that the check of an export folder and each
/// question about a temporary file wait until the test lets them go on, as a
/// network path that does not answer. On the window thread they would go on
/// after the timeout, too late.
struct HeldExport(Mutex<Receiver<()>>);

impl HeldExport {
    fn hold(&self) {
        let _ = self
            .0
            .lock()
            .map(|release| release.recv_timeout(ANSWER_TIMEOUT));
    }
}

impl Disk for HeldExport {
    fn kind(&self, path: &Path) -> Kind {
        if path.extension().is_some_and(|e| e == "partial") {
            self.hold();
        }
        RealDisk.kind(path)
    }

    fn fingerprint(&self, path: &Path) -> FileState {
        RealDisk.fingerprint(path)
    }

    fn canonicalize(&self, path: &Path) -> std::io::Result<PathBuf> {
        self.hold();
        RealDisk.canonicalize(path)
    }
}

/// Delivers what arrives, up to and with the first delivery that `last`
/// names.
fn deliver_until(
    rig: &mut Rig,
    last: impl Fn(&Route, &Delivery) -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        let (route, delivery) = rig.rx.recv_timeout(JOB_TIMEOUT)?;
        let found = last(&route, &delivery);
        rig.session().deliver(route, delivery, Instant::now());
        if found {
            return Ok(());
        }
    }
}

fn export_states(session: &Session) -> Vec<State> {
    session
        .jobs()
        .into_iter()
        .filter(|job| matches!(job.work, Work::Export(_)))
        .map(|job| job.state)
        .collect()
}

/// An export starts only after the check of its output folder answered, and
/// its lane waits for the cleanup of what its worker left. Intents work
/// meanwhile. A check that the user cancelled starts nothing when it
/// answers.
fn held_disk(
    rig: &mut Rig,
    request: &ExportRequest,
    destination: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let (release, held) = mpsc::channel();
    let session = rig.session.take().ok_or("no session")?;
    rig.session = Some(session.with_disk(Arc::new(HeldExport(Mutex::new(held)))));
    let before = export_states(rig.session());

    rig.session().export_start(vec![request.clone()]);
    assert!(rig.session().export_checking());
    rig.session().export_check_cancel();
    release.send(())?;
    deliver_until(rig, |route, _| {
        matches!(route, Route::ExportDestinations(_))
    })?;
    assert!(!rig.session().export_active());
    assert_eq!(rig.session().export_notice(), None);
    assert_eq!(export_states(rig.session()), before);

    // The export waits for the check. The window goes on.
    rig.session().export_start(vec![request.clone()]);
    for intent in [
        Intent::PresetEdited(3),
        Intent::WorkspaceRequested(Workspace::Encode),
        Intent::WorkspaceRequested(Workspace::Analyze),
    ] {
        rig.dispatch(intent);
    }
    assert_eq!(rig.session().state().settings().preset.get(), 3);
    assert!(rig.session().export_checking());
    assert_eq!(export_states(rig.session()), before);
    release.send(())?;
    deliver_until(rig, |route, _| {
        matches!(route, Route::ExportDestinations(_))
    })?;
    assert!(!rig.session().export_checking());
    assert_eq!(rig.session().export_notice(), None);
    assert_eq!(export_states(rig.session()).len(), before.len() + 1);

    // The worker ends. The lane waits for the cleanup. The window goes on.
    deliver_until(rig, |route, delivery| {
        matches!((route, delivery), (Route::Export(_), Delivery::Ended(_)))
    })?;
    assert_eq!(export_states(rig.session()).last(), Some(&State::Completed));
    assert!(rig.session().export_active());
    rig.dispatch(Intent::PresetEdited(10));
    assert_eq!(rig.session().state().settings().preset.get(), 10);
    assert!(rig.session().export_active());
    assert!(destination.is_file());
    release.send(())?;
    rig.settle("the cleanup of the export", |s| !s.export_active());
    assert_eq!(export_states(rig.session()).last(), Some(&State::Completed));
    Ok(())
}
