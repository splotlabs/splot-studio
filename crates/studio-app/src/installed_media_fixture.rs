// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Real media work for the isolated installed-update fixture.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use studio_domain::protocol::{BuildIdentity, Envelope, Event};

use crate::engine::{self, Delivery};
use crate::journal::{self, Writer};
use crate::queue::ItemState;
use crate::session::{Route, Session};
use crate::state::{AppState, Intent};
use crate::update_service::Service;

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
/// Returns an error if the job fails or the update admits handoff during the job.
pub fn verify(dir: &Path, service: &Service) -> Result<(), String> {
    let dir = dir.join("active-media");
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
    if job.state() != ItemState::Completed
        || !fs::metadata(&job.destination().path).is_ok_and(|info| info.len() > 0)
        || !fs::read(&source).is_ok_and(|contents| contents == media)
    {
        return Err("The encode must complete and preserve the source.".into());
    }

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
        return Err("Studio must permit handoff after the encode and cleanup.".into());
    }
    session.finish_update();
    Ok(())
}
