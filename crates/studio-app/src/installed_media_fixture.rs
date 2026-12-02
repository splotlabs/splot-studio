// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Real media work for the isolated installed-update fixture.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use studio_domain::analysis::ScanOutcome;
use studio_domain::protocol::{BuildIdentity, Envelope, Event};

use crate::Opening;
use crate::analysis::{Input, Phase};
use crate::engine::{self, Delivery};
use crate::journal::{self, Writer};
use crate::queue::ItemState;
use crate::session::{Route, Session};
use crate::state::{AppState, Intent};
use crate::update_service::Service;
use crate::workspace::Workspace;

const ACTIVE_MEDIA: &str = "active-media";
const SELECTED_ROW: u64 = 1;

fn write_source(dir: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    let source = dir.join("source.y4m");
    let mut media = b"YUV4MPEG2 W64 H48 F25:1 Ip A1:1 C420jpeg\n".to_vec();
    for luma in [64, 128] {
        media.extend_from_slice(b"FRAME\n");
        media.extend_from_slice(&[luma; 64 * 48]);
        media.extend_from_slice(&[128; 2 * 32 * 24]);
    }
    fs::write(&source, &media).map_err(|error| error.to_string())?;
    Ok((source, media))
}

/// Drives the bundled engine and production update gates without opening a GUI.
///
/// # Errors
/// Returns an error if media work fails or the update admits handoff during that work.
pub fn verify(dir: &Path, service: &Service) -> Result<(), String> {
    let dir = dir.join(ACTIVE_MEDIA);
    fs::create_dir(&dir).map_err(|error| error.to_string())?;
    let (source, media) = write_source(&dir)?;

    let engine = engine::sibling_path().map_err(|error| error.to_string())?;
    let writer =
        Writer::spawn(dir.join(journal::FILE_NAME), |_| {}).map_err(|error| error.to_string())?;
    let (send, receive) = mpsc::channel();
    let mut session = Session::new(
        AppState::default(),
        Ok(engine),
        Arc::new(move |route, delivery| {
            let _ = send.send((route, delivery));
        }),
        Some(writer),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    let next = || {
        receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| format!("The media job stopped responding. {error}"))
    };
    session.start_hello(
        BuildIdentity {
            name: crate::APP_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        Instant::now(),
    );
    session.dispatch(Intent::FilesOpened(vec![source.clone()]), Instant::now());
    session.dispatch(Intent::PresetEdited(10), Instant::now());
    while session.update_busy() {
        let (route, delivery) = next()?;
        session.deliver(route, delivery, Instant::now());
    }
    if !matches!(session.state().items(), [job] if job.state() == ItemState::Waiting) {
        return Err("The test source must be ready to encode.".into());
    }
    service.set_media_busy(session.update_busy());
    if !service.handoff_ready() {
        return Err("The verified update must be ready before encoding.".into());
    }

    session.dispatch(Intent::ConvertRequested, Instant::now());
    loop {
        let (route, delivery) = next()?;
        let worker_waits_for_journal = matches!(
            (&route, &delivery),
            (
                Route::Job(_),
                Delivery::Event(Envelope {
                    body: Event::Working { .. },
                    ..
                })
            )
        );
        session.deliver(route, delivery, Instant::now());
        if worker_waits_for_journal {
            // The real worker has entered Encode and waits for TempRecorded.
            // Keep its journal delivery queued until after this check.
            let busy = session.update_busy();
            service.set_media_busy(busy);
            if !busy || service.handoff(false) {
                return Err("Studio did not block the update during a real encode.".into());
            }
            break;
        }
        if !session.update_busy() {
            return Err("The encode stopped before it announced its temporary file.".into());
        }
    }

    while session.update_busy() {
        let (route, delivery) = next()?;
        session.deliver(route, delivery, Instant::now());
    }
    let [job] = session.state().items() else {
        return Err("Studio must keep one encode job.".into());
    };
    let output = job.destination().path.clone();
    if job.state() != ItemState::Completed
        || !fs::read(&source).is_ok_and(|contents| contents == media)
    {
        return Err("The encode must complete and preserve the source.".into());
    }
    verify_analysis(&mut session, service, &output, next)?;

    // Exercise the same confirmed snapshot and reap checks as the controller.
    let (send, saved) = mpsc::channel();
    session.confirm_update_save(move |result| {
        let _ = send.send(result);
    });
    saved
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| format!("Wait for the final journal save. {error}"))??;
    engine::wait_for_update(&session.close_idle_workers_for_update())?;
    service.set_media_busy(session.update_busy());
    if !service.handoff_ready() {
        return Err("Studio must permit handoff after the media work and cleanup.".into());
    }
    session.finish_update();
    Ok(())
}

fn verify_analysis(
    session: &mut Session,
    service: &Service,
    output: &Path,
    next: impl Fn() -> Result<(Route, Delivery), String>,
) -> Result<(), String> {
    service.set_media_busy(session.update_busy());
    if !service.handoff_ready() {
        return Err("The verified update must be ready before analyzing.".into());
    }
    let encoded = fs::read(output).map_err(|error| error.to_string())?;

    session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    session.analysis_input(Input::Open(vec![output.to_path_buf()]));
    loop {
        let (route, delivery) = next()?;
        let scan_in_progress = matches!(
            (&route, &delivery),
            (
                Route::Inspect(_),
                Delivery::Event(Envelope {
                    body: Event::AnalysisOpenProgress { .. },
                    ..
                })
            )
        );
        session.deliver(route, delivery, Instant::now());
        if scan_in_progress {
            let busy = session.update_busy();
            service.set_media_busy(busy);
            if !session.analysis().waiting() || !busy || service.handoff(false) {
                return Err("Studio did not block the update during a real Analyze scan.".into());
            }
            break;
        }
        if !session.analysis().waiting() {
            return Err("The engine did not report progress during the Analyze scan.".into());
        }
    }
    while session.update_busy() {
        let (route, delivery) = next()?;
        session.deliver(route, delivery, Instant::now());
    }
    if !session.analysis().shown().is_some_and(|doc| {
        doc.path() == output
            && matches!(doc.phase(), Phase::Open(summary) if summary.outcome == ScanOutcome::Complete && summary.packets == 2)
    }) || !fs::read(output).is_ok_and(|contents| contents == encoded)
    {
        return Err("Analyze must complete the scan and preserve the encoded file.".into());
    }
    session.analysis_input(Input::RowClicked(1));
    while session.update_busy() {
        let (route, delivery) = next()?;
        session.deliver(route, delivery, Instant::now());
    }
    if !session.analysis().shown().is_some_and(|doc| {
        doc.restore()
            .is_some_and(|view| view.selected == Some(SELECTED_ROW) && view.digest.is_some())
    }) {
        return Err("Studio did not record the selected Analyze row or the file digest.".into());
    }

    Ok(())
}

/// Checks the active-media session from the restarted build.
///
/// # Errors
/// Returns an error if startup cannot restore the completed job and Analyze view.
pub fn verify_recovery(data: &Path) -> Result<(), String> {
    let dir = data.join(ACTIVE_MEDIA);
    if !dir.exists() {
        return Ok(());
    }
    let Opening::Owner(prepared) = crate::prepare(Ok(dir)) else {
        return Err("The restarted app could not open the saved media session.".into());
    };
    let startup = &prepared.startup;
    let recovered = startup
        .recovered
        .as_ref()
        .filter(|_| startup.problem.is_none())
        .ok_or("The restarted app could not restore the saved media session.")?;
    let [job] = recovered.items.as_slice() else {
        return Err("The restarted app did not restore one completed encode.".into());
    };
    let [document] = recovered.view.documents.as_slice() else {
        return Err("The restarted app did not restore one Analyze document.".into());
    };
    if job.state() != ItemState::Completed
        || recovered.view.workspace != Workspace::Analyze
        || recovered.view.shown != 0
        || document.path != job.destination().path
        || !document
            .restore
            .as_ref()
            .is_some_and(|view| view.selected == Some(SELECTED_ROW) && view.digest.is_some())
    {
        return Err("The restarted app restored a different Analyze view.".into());
    }
    Ok(())
}
