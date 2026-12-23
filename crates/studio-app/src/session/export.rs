// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Schedules one export on the shared worker lane.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use studio_domain::export::{ExportFormat, ExportOutcome, ExportRequest, ExportStage};
use studio_domain::extraction::ExtractionPlan;
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::stages::StageRegion;

use super::{Changed, Delivery, Intent, Outcome, Route, Session, UiEffect, Worker, ending_text};
use crate::export_jobs::{ExportFrameSource, ExportJobs, ExportSource, Phase};

#[derive(Clone, Copy)]
enum Save {
    Start,
    Proceed,
}

/// The job keeps its lane until the worker exits, the journal answers and
/// the cleanup of what it left answers.
pub(super) struct Active {
    id: u64,
    save: Option<Save>,
    worker: Option<Worker>,
}

/// The disk work of the exports, each on its own thread: a slow or network
/// disk must not stop the window. Only the answer to the newest request of
/// each kind counts.
#[derive(Default)]
pub(super) struct DiskWork {
    /// The requests whose output folders are checked, by check number.
    check: Option<(u64, Vec<ExportRequest>)>,
    /// The cleanups that run.
    cleanups: Vec<Cleanup>,
    made: u64,
}

struct Cleanup {
    number: u64,
    job: u64,
    /// Remove the row when no temporary file stays.
    remove: bool,
}

impl Session {
    /// Freeze the sources, output and worker identity before the picker opens.
    ///
    /// # Errors
    /// Returns an error when no source is available for this operation.
    pub fn export_draft(
        &self,
        purpose: studio_ui::ExportPurpose,
    ) -> Result<crate::export_setup::Draft, String> {
        let profile =
            self.engine_version
                .as_ref()
                .zip(self.codec_revision())
                .map(|(engine, codec)| studio_domain::export::ProfileBuild {
                    engine_version: engine.clone(),
                    codec_revision: codec.to_owned(),
                });
        crate::export_setup::Draft::new(
            purpose,
            self.export_sources(),
            self.analysis.shown().map(crate::analysis::Document::id),
            self.export_frame_source().as_ref(),
            profile,
        )
    }

    /// All open documents that have a complete source digest, in tab order.
    #[must_use]
    pub fn export_sources(&self) -> Vec<ExportSource> {
        self.analysis
            .documents()
            .iter()
            .filter_map(ExportSource::from_document)
            .collect()
    }

    /// Captures the current Analyze output and its source as one snapshot.
    #[must_use]
    pub fn export_frame_source(&self) -> Option<ExportFrameSource> {
        let source = ExportSource::from_document(self.analysis.shown()?)?;
        self.preview.export_frame_source(source)
    }

    /// The currently verified source document and range for media consent.
    #[must_use]
    pub fn extraction(&self) -> Option<(u64, &ExtractionPlan)> {
        let doc = self.analysis.shown()?;
        Some((doc.id(), doc.extraction()?.0))
    }

    /// Check the confirmed preview again after the destination picker closes.
    pub fn export_extract(
        &mut self,
        document: u64,
        plan: &ExtractionPlan,
        path: &std::path::Path,
    ) -> Outcome {
        let current = self.analysis.shown().and_then(ExportSource::from_document);
        let Some(source) = current
            .filter(|_| self.extraction() == Some((document, plan)) && !self.export_active())
        else {
            self.export_notice =
                Some("The selection or active job changed. Preview the extraction again.".into());
            return export_changed();
        };
        let mut mapping = path.as_os_str().to_owned();
        mapping.push(".mapping.json");
        match ExportRequest::extract(
            source.source,
            Box::new(plan.clone()),
            WirePath::from_path(path),
            WirePath::from_path(mapping.as_ref()),
        ) {
            Ok(request) => self.export_start(vec![request]),
            Err(error) => {
                self.export_notice = Some(error.to_string());
                export_changed()
            }
        }
    }

    /// Save only the case the user saw before the file picker opened.
    pub fn export_reproducer(
        &mut self,
        request: studio_domain::reduction::ReductionRequest,
        preview: studio_domain::reduction::ReductionPreview,
        path: &std::path::Path,
    ) -> Outcome {
        if self.export_active() || self.reduction_preview() != Some((&request, &preview)) {
            self.export_notice =
                Some("The case or active job changed. Preview the case again.".into());
            return export_changed();
        }
        let mut mapping = path.as_os_str().to_owned();
        mapping.push(".mapping.json");
        self.export_start(vec![ExportRequest {
            source: request.source.clone(),
            range: studio_domain::export::ExportRange::All,
            selection: studio_domain::layers::LayerDecodeSelection::Default,
            grain: studio_domain::preview::GrainPolicy::Skip,
            layer: None,
            frame_rate: None,
            expected: None,
            format: ExportFormat::Reproducer {
                request: Box::new(request),
                preview: Box::new(preview),
                media: WirePath::from_path(path),
                mapping: WirePath::from_path(mapping.as_ref()),
            },
        }])
    }

    /// Rechecks the selected operand when the native save dialog returns.
    pub fn export_stage(
        &mut self,
        right: bool,
        capture: StageRegion,
        path: &std::path::Path,
    ) -> Outcome {
        let current = self
            .analysis
            .shown()
            .filter(|doc| doc.stage_export(right).as_ref() == Some(&capture))
            .and_then(ExportSource::from_document);
        let Some(source) = current.filter(|_| !self.export_active()) else {
            self.export_notice = Some(
                "Check the selected stage and active jobs. Then start the export again.".into(),
            );
            return export_changed();
        };
        self.export_start(vec![ExportRequest::stage(
            source.source,
            capture,
            WirePath::from_path(path),
        )])
    }

    /// Checks the output folders of one export job per source, with the
    /// options from the dialog, on another thread. When the check accepts
    /// them, the jobs are added. Until then [`Self::export_checking`] holds.
    pub fn export_start(&mut self, requests: Vec<ExportRequest>) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        self.export_disk.check = None;
        self.export_notice = match self.export_outputs(&requests) {
            Ok(outputs) => {
                self.export_disk.made += 1;
                let number = self.export_disk.made;
                let spawned = self.on_disk_thread(
                    "export-destinations",
                    Route::ExportDestinations(number),
                    move |disk| {
                        Delivery::ExportDestinations(ExportJobs::check_destinations(&outputs, disk))
                    },
                );
                match spawned {
                    Ok(()) => {
                        self.export_disk.check = Some((number, requests));
                        None
                    }
                    Err(error) => Some(format!(
                        "Studio could not check the output folders. {error}."
                    )),
                }
            }
            Err(why) => Some(why),
        };
        export_changed()
    }

    /// The output paths of `requests`, or why they cannot start.
    fn export_outputs(&self, requests: &[ExportRequest]) -> Result<Vec<PathBuf>, String> {
        let sources = self.export_sources();
        if !requests.iter().all(|request| {
            sources.iter().any(|source| {
                source.source == request.source
                    && match &request.format {
                        ExportFormat::Reproducer {
                            request, preview, ..
                        } => self.reduction_preview() == Some((request.as_ref(), preview.as_ref())),
                        ExportFormat::Stage { capture, .. } => capture.document == source.document,
                        ExportFormat::Extract { plan, .. } => {
                            self.extraction() == Some((source.document, plan.as_ref()))
                        }
                        _ => true,
                    }
            })
        }) {
            Err("An export source changed. Open the source in Analyze again.".to_owned())
        } else if self.journal.is_none() {
            Err(
                "Studio cannot save export jobs in this session. Open a writable Studio session."
                    .to_owned(),
            )
        } else {
            self.exports.outputs(requests)
        }
    }

    /// The answer of output folder check `number`. The jobs start only when
    /// it is the newest check and the requests can still start.
    pub(super) fn export_checked(
        &mut self,
        number: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        let Delivery::ExportDestinations(result) = delivery else {
            return Outcome::nothing();
        };
        if self
            .export_disk
            .check
            .as_ref()
            .is_none_or(|(current, _)| *current != number)
        {
            return Outcome::nothing();
        }
        let Some((_, requests)) = self.export_disk.check.take() else {
            return Outcome::nothing();
        };
        let added = result
            .and_then(|()| self.export_outputs(&requests))
            .and_then(|_| self.exports.add(requests));
        self.export_notice = added.err();
        if self.export_notice.is_none() {
            self.persist();
            self.advance_export(now);
        }
        export_changed()
    }

    /// Whether the output folders of an export are checked now.
    #[must_use]
    pub const fn export_checking(&self) -> bool {
        self.export_disk.check.is_some()
    }

    /// Drops the output folder check that runs. Its answer then changes
    /// nothing.
    pub fn export_check_cancel(&mut self) {
        self.export_disk.check = None;
    }

    /// Whether a file is checked, waiting, running, stopping, or cleaned up.
    #[must_use]
    pub fn export_active(&self) -> bool {
        self.export_checking() || self.export.is_some() || self.exports.active()
    }

    pub(crate) fn export_cancelling(&self) -> bool {
        self.export.as_ref().is_some_and(|active| {
            self.exports
                .rows()
                .iter()
                .any(|job| job.id == active.id && job.phase == Phase::Cancelling)
        })
    }

    /// The latest request error that needs the user's attention.
    #[must_use]
    pub fn export_notice(&self) -> Option<&str> {
        self.export_notice.as_deref()
    }

    /// Cancels the output folder check, the active export and the remaining
    /// files in the batch.
    pub fn export_cancel_remaining(&mut self, now: Instant) -> Outcome {
        self.export_check_cancel();
        let had_queued = self.exports.next_queued().is_some();
        self.exports.cancel_queued();
        if had_queued {
            self.persist();
        }
        let mut outcome = export_changed();
        if let Some(id) = self.export.as_ref().map(|active| active.id) {
            outcome.merge(self.cancel_export_file(id, now));
        }
        outcome
    }

    pub(super) fn cancel_export_file(&mut self, id: u64, now: Instant) -> Outcome {
        let Some(job) = self.exports.job(id) else {
            return Outcome::nothing();
        };
        let mut outcome = export_changed();
        match job.phase {
            Phase::Queued => job.phase = Phase::Finished(ExportOutcome::Cancelled),
            Phase::Running(ExportStage::Publishing) => return Outcome::nothing(),
            Phase::Running(_) => {
                job.phase = Phase::Cancelling;
                if let Some(worker) = self
                    .export
                    .as_mut()
                    .and_then(|active| active.worker.as_mut())
                {
                    if worker.send(id, Command::Cancel).is_err() {
                        worker.close_input();
                    }
                    outcome.ui.push(UiEffect::ExportCancelTimer(id));
                } else {
                    job.phase = Phase::Finished(ExportOutcome::Cancelled);
                }
            }
            _ => return Outcome::nothing(),
        }
        self.persist();
        outcome.merge(self.release_export(now));
        outcome
    }

    /// Kills a worker if the same export is still stopping at its deadline.
    pub fn export_cancel_timed_out(&mut self, id: u64, now: Instant) -> Outcome {
        if self
            .exports
            .job(id)
            .is_some_and(|job| job.phase == Phase::Cancelling)
            && let Some(worker) = self
                .export
                .as_ref()
                .filter(|active| active.id == id)
                .and_then(|active| active.worker.as_ref())
        {
            worker.kill();
        }
        self.release_export(now)
    }

    pub(super) fn remove_export(&mut self, id: u64) -> Outcome {
        if self.export.as_ref().is_some_and(|active| active.id == id)
            || self.exports.job(id).is_none_or(|job| job.phase.active())
        {
            return Outcome::nothing();
        }
        if let Some(cleanup) = self
            .export_disk
            .cleanups
            .iter_mut()
            .find(|cleanup| cleanup.job == id)
        {
            cleanup.remove = true;
            return Outcome::nothing();
        }
        if self
            .exports
            .job(id)
            .is_some_and(|job| job.temporary.is_empty())
        {
            self.removed_export(id);
            self.persist();
            return export_changed();
        }
        self.clean_export(id, true);
        Outcome::nothing()
    }

    /// Takes the row of ended job `id` out of Jobs, unless a temporary file
    /// stays.
    fn removed_export(&mut self, id: u64) {
        if self
            .exports
            .job(id)
            .is_some_and(|job| job.temporary.is_empty())
        {
            self.exports.remove(id);
            self.export_notice = None;
        } else {
            self.export_notice = Some(
                "Studio kept a temporary file for this export. See its details in Jobs.".to_owned(),
            );
        }
    }

    /// Cleans up the temporary files of ended job `id` on another thread.
    /// The answer comes back on [`Route::ExportCleaned`]. With `remove`, the
    /// row then goes.
    fn clean_export(&mut self, id: u64, remove: bool) {
        let Some(job) = self.exports.job(id).map(|job| job.clone()) else {
            return;
        };
        self.export_disk.made += 1;
        let number = self.export_disk.made;
        let cleaned = self.on_disk_thread(
            "export-cleanup",
            Route::ExportCleaned(number),
            move |disk| Delivery::ExportCleaned(job.sweep(disk)),
        );
        match cleaned {
            Ok(()) => self.export_disk.cleanups.push(Cleanup {
                number,
                job: id,
                remove,
            }),
            // The journal keeps the files, and shutdown or the next start
            // removes them.
            Err(error) => eprintln!(
                "{}: could not start the cleanup of an export: {error}",
                crate::APP_NAME
            ),
        }
    }

    /// The cleanup `number` of an ended job answered.
    pub(super) fn export_cleaned(
        &mut self,
        number: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        let Delivery::ExportCleaned(cleanup) = delivery else {
            return Outcome::nothing();
        };
        let cleanups = &mut self.export_disk.cleanups;
        let Some(at) = cleanups.iter().position(|pending| pending.number == number) else {
            return Outcome::nothing();
        };
        let pending = cleanups.remove(at);
        if let Some(job) = self.exports.job(pending.job) {
            job.cleaned(cleanup);
        }
        if pending.remove {
            self.removed_export(pending.job);
        }
        self.persist();
        let mut outcome = export_changed();
        outcome.merge(self.release_export(now));
        outcome
    }

    pub(super) fn advance_export(&mut self, now: Instant) {
        if self.job.is_some()
            || self.encode_save.is_some()
            || self.export.is_some()
            || self.shut_down
        {
            return;
        }
        let Some(id) = self.exports.next_queued() else {
            return;
        };
        if let Some(job) = self.exports.job(id) {
            job.phase = Phase::Running(ExportStage::Checking);
        }
        self.export = Some(Active {
            id,
            save: None,
            worker: None,
        });
        if let Err(message) = self.confirm_export(id, Save::Start) {
            if let Some(job) = self.exports.job(id) {
                job.failure(message);
            }
            self.persist();
            let _ = self.release_export(now);
        }
    }

    fn confirm_export(&mut self, id: u64, save: Save) -> Result<(), String> {
        let writer = self
            .journal
            .as_ref()
            .ok_or_else(|| "Studio cannot save the export queue.".to_owned())?;
        let journal = self.journal_snapshot(self.view());
        if let Some(active) = self.export.as_mut() {
            active.save = Some(save);
        }
        let post = Arc::clone(&self.post);
        writer.submit_confirmed(journal, move |result| {
            post(Route::ExportSaved(id), Delivery::JournalSaved(result));
        });
        Ok(())
    }

    pub(super) fn export_saved(&mut self, id: u64, delivery: Delivery, now: Instant) -> Outcome {
        let Delivery::JournalSaved(result) = delivery else {
            return Outcome::nothing();
        };
        let Some(active) = self.export.as_mut().filter(|active| active.id == id) else {
            return Outcome::nothing();
        };
        let Some(save) = active.save.take() else {
            return Outcome::nothing();
        };
        if self
            .exports
            .job(id)
            .is_none_or(|job| !matches!(job.phase, Phase::Running(_)))
        {
            return self.release_export(now);
        }
        // A clip must never write media without a recovery record.
        // Other formats can continue with the existing Jobs caution.
        if let (Err(why), Some(job)) = (result, self.exports.job(id)) {
            if job.request.format.includes_media_clip() {
                self.fail_export(id, format!(
                    "Studio could not save the export queue. Check the storage and retry the clip export. {why}"
                ));
                let mut outcome = export_changed();
                outcome.merge(self.release_export(now));
                return outcome;
            }
            if matches!(save, Save::Proceed) {
                job.unrecorded = Some(why.clone());
            }
            job.unsaved = Some(why);
        }
        let result = match save {
            Save::Start => self.start_export_worker(id),
            Save::Proceed => self.send_export(id, Command::ExportProceed),
        };
        let mut outcome = export_changed();
        if let Err(message) = result {
            if self
                .export
                .as_ref()
                .is_some_and(|active| active.worker.is_some())
            {
                self.interrupt_export(id, message);
            } else {
                self.fail_export(id, message);
            }
            outcome.merge(self.release_export(now));
        }
        outcome
    }

    fn start_export_worker(&mut self, id: u64) -> Result<(), String> {
        let export = self
            .exports
            .job(id)
            .ok_or_else(|| "The export job is missing.".to_owned())?
            .request
            .clone();
        let worker = self.spawn(Route::Export(id))?;
        let active = self
            .export
            .as_mut()
            .ok_or_else(|| "The export job is missing.".to_owned())?;
        active.worker = Some(worker);
        self.send_export(
            id,
            Command::ExportPrepare {
                export: Box::new(export),
            },
        )
    }

    fn send_export(&mut self, id: u64, command: Command) -> Result<(), String> {
        self.export
            .as_mut()
            .and_then(|active| active.worker.as_mut())
            .ok_or_else(|| "The export worker stopped.".to_owned())?
            .send(id, command)
            .map_err(|error| format!("Cannot send the export request. {error}"))
    }

    fn fail_export(&mut self, id: u64, message: String) {
        if let Some(job) = self.exports.job(id) {
            job.failure(message);
        }
        self.close_export_worker();
        self.persist();
    }

    fn interrupt_export(&mut self, id: u64, message: String) {
        if let Some(job) = self.exports.job(id) {
            job.phase = Phase::Interrupted(message);
        }
        self.close_export_worker();
        self.persist();
    }

    fn close_export_worker(&mut self) {
        if let Some(worker) = self
            .export
            .as_mut()
            .and_then(|active| active.worker.as_mut())
        {
            worker.close_input();
        }
    }

    pub(super) fn deliver_export(&mut self, id: u64, delivery: Delivery, now: Instant) -> Outcome {
        if self
            .export
            .as_ref()
            .is_none_or(|active| active.id != id || active.worker.is_none())
        {
            return Outcome::nothing();
        }
        match delivery {
            Delivery::Event(event) if event.request_id == id => self.export_event(id, event.body),
            Delivery::Ended(ending) => {
                if let Some(active) = self.export.as_mut() {
                    active.worker = None;
                }
                let mut left_files = false;
                if let Some(job) = self.exports.job(id) {
                    if job.phase.active() {
                        job.phase = Phase::Interrupted(format!(
                            "The export worker stopped. {} Check the output paths for incomplete files.",
                            ending_text(&ending)
                        ));
                    }
                    left_files = !job.temporary.is_empty();
                }
                if left_files {
                    self.clean_export(id, false);
                }
                self.persist();
                let mut outcome = export_changed();
                outcome.merge(self.release_export(now));
                outcome
            }
            _ => Outcome::nothing(),
        }
    }

    fn export_event(&mut self, id: u64, event: Event) -> Outcome {
        let temps_saved = self
            .export
            .as_ref()
            .is_some_and(|active| active.save.is_none());
        let Some(job) = self.exports.job(id).filter(|job| job.phase.active()) else {
            return Outcome::nothing();
        };
        match event {
            Event::ExportTempCreated { file } => {
                if let Err(message) = job.register(file) {
                    self.fail_export(id, message);
                } else {
                    self.persist();
                }
            }
            Event::ExportPrepared { files } => {
                if matches!(job.phase, Phase::Cancelling) {
                    return Outcome::nothing();
                }
                let prepared = job.prepared(&files);
                if prepared.is_ok() {
                    job.publication_possible = true;
                }
                if let Err(message) = prepared.and_then(|()| self.confirm_export(id, Save::Proceed))
                {
                    self.fail_export(id, message);
                }
            }
            Event::ExportStage { stage } => {
                if !job.set_stage(stage) {
                    self.fail_export(
                        id,
                        "The worker reported an unexpected export stage.".to_owned(),
                    );
                }
            }
            Event::ExportProgress { progress } => {
                job.progress = Some(progress);
                return Outcome {
                    changed: Changed::Counters,
                    ..Outcome::nothing()
                };
            }
            Event::ExportPublishReady { frames } => {
                match job.authorize_publication(frames, temps_saved) {
                    Ok(true) => {
                        if let Err(message) = self.send_export(id, Command::ExportPublish) {
                            self.interrupt_export(id, message);
                        }
                    }
                    Ok(false) => return Outcome::nothing(),
                    Err(message) => self.fail_export(id, message.to_owned()),
                }
            }
            Event::ExportPublished { file } => {
                if job.published(file) {
                    self.persist();
                } else {
                    self.fail_export(id, "The worker reported an unexpected output.".to_owned());
                }
            }
            Event::ExportFinished { outcome } => {
                job.finish(outcome);
                self.close_export_worker();
                self.persist();
            }
            Event::Error {
                code: ErrorCode::WrongState,
                ..
            } if job.phase == Phase::Cancelling => {
                return Outcome::nothing();
            }
            Event::Error { message, .. } => self.fail_export(
                id,
                format!("The export worker refused the request. {message}"),
            ),
            _ => return Outcome::nothing(),
        }
        export_changed()
    }

    fn release_export(&mut self, now: Instant) -> Outcome {
        if self.export.as_ref().is_some_and(|active| {
            active.worker.is_none()
                && active.save.is_none()
                && !self
                    .export_disk
                    .cleanups
                    .iter()
                    .any(|cleanup| cleanup.job == active.id)
        }) {
            self.export = None;
            self.dispatch(Intent::WorkerIdle, now)
        } else {
            Outcome::nothing()
        }
    }

    pub(super) fn interrupt_exports(&mut self) {
        self.exports
            .interrupt("Studio closed before this export finished. Its outputs may be incomplete.");
    }

    pub(super) fn take_export_worker(&mut self) -> Option<Worker> {
        self.export.take()?.worker
    }
}

fn export_changed() -> Outcome {
    Outcome {
        changed: Changed::Phase,
        ..Outcome::nothing()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use studio_domain::analysis::{Framing, SourceDigest};
    use studio_domain::export::{
        ExportArtifactKind, ExportFormat, ExportRange, ExportRequest, ExportSampleFormat,
        ExportSource, ExportTemp,
    };
    use studio_domain::job::{ChromaLayout, SourceFingerprint, WirePath};
    use studio_domain::preview::GrainPolicy;

    use crate::activity::Changed;
    use crate::engine::Delivery;
    use crate::export_jobs::{ExportJobs, Phase};
    use crate::recovery::{Disk, Kind, RealDisk};
    use crate::session::{Route, Session};
    use crate::state::{AppState, Intent};
    use crate::testing::Scratch;
    use crate::workspace::Workspace;

    /// The real disk, except that a question about a temporary file waits
    /// until the test lets it go on, as a network path that does not answer.
    /// A cleanup on the window thread would go on after the timeout, too
    /// late.
    struct HeldPartials(Mutex<Receiver<()>>);

    impl Disk for HeldPartials {
        fn kind(&self, path: &Path) -> Kind {
            if path.extension().is_some_and(|e| e == "partial") {
                let _ = self
                    .0
                    .lock()
                    .map(|release| release.recv_timeout(Duration::from_secs(10)));
            }
            RealDisk.kind(path)
        }
    }

    /// An ended export to `destination` that recorded `partial` without its
    /// identity, so that the cleanup keeps it.
    fn interrupted(destination: &Path, partial: &Path) -> Result<ExportJobs, String> {
        let request = ExportRequest {
            source: ExportSource {
                path: WirePath::from_path(&destination.with_file_name("source.ivf")),
                fingerprint: SourceFingerprint {
                    len: 32,
                    modified: None,
                },
                digest: SourceDigest {
                    sha256: "a".repeat(64),
                    bytes: 32,
                },
                framing: Framing::Ivf,
            },
            range: ExportRange::All,
            layer: None,
            grain: GrainPolicy::Skip,
            selection: studio_domain::layers::LayerDecodeSelection::Default,
            frame_rate: None,
            expected: Some(ExportSampleFormat {
                bit_depth: 8,
                chroma: ChromaLayout::Yuv420,
            }),
            format: ExportFormat::Y4m {
                path: WirePath::from_path(destination),
            },
        };
        let mut jobs = ExportJobs::default();
        jobs.add(vec![request])?;
        let job = jobs.job(1).ok_or("the export was not queued")?;
        job.phase = Phase::Interrupted("The export worker stopped.".to_owned());
        job.temporary.push(ExportTemp {
            kind: ExportArtifactKind::Video,
            partial: WirePath::from_path(partial),
            destination: WirePath::from_path(destination),
            identity: None,
            parent_identity: None,
        });
        Ok(jobs)
    }

    #[test]
    fn intents_keep_working_while_an_export_cleanup_waits_and_a_late_answer_changes_nothing()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("export-cleanup-held");
        let destination = scratch.path("out.y4m");
        let partial = scratch.path(".out.y4m.abc123.partial");
        fs::write(&partial, b"incomplete export")?;
        let (release, held) = mpsc::channel();
        let (sent, answers) = mpsc::channel();
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(move |route, delivery| {
                let _ = sent.send((route, delivery));
            }),
            None,
        )
        .with_disk(Arc::new(HeldPartials(Mutex::new(held))));
        session.exports = interrupted(&destination, &partial)?;

        // Remove asks the disk on another thread. The row stays until the
        // answer, and a second Remove starts no second cleanup.
        assert_eq!(session.remove_export(1).changed, Changed::Nothing);
        assert_eq!(session.remove_export(1).changed, Changed::Nothing);
        assert_eq!(session.export_disk.cleanups.len(), 1);
        for intent in [
            Intent::PresetEdited(3),
            Intent::WorkspaceRequested(Workspace::Analyze),
            Intent::WorkspaceRequested(Workspace::Encode),
        ] {
            let _ = session.dispatch(intent, Instant::now());
        }
        assert_eq!(session.state().settings().preset.get(), 3);
        assert_eq!(session.exports.rows()[0].temporary.len(), 1);
        assert_eq!(session.exports.rows()[0].cleanup, [] as [String; 0]);
        assert_eq!(session.export_notice(), None);

        release.send(())?;
        let (route, delivery) = answers.recv_timeout(Duration::from_secs(30))?;
        assert!(matches!(route, Route::ExportCleaned(_)), "{route:?}");
        let outcome = session.deliver(route, delivery, Instant::now());
        assert_eq!(outcome.changed, Changed::Phase);
        // Without its identity, Studio keeps the file, and so the row.
        let job = &session.exports.rows()[0];
        assert_eq!(job.temporary.len(), 1);
        assert!(
            job.cleanup
                .iter()
                .any(|line| line.contains("could not confirm the identity"))
        );
        assert_eq!(
            session.export_notice(),
            Some("Studio kept a temporary file for this export. See its details in Jobs.")
        );
        assert!(partial.is_file());

        // An answer that no longer counts changes nothing.
        let before = session.exports.clone();
        let late = Delivery::ExportCleaned(session.exports.rows()[0].sweep(&RealDisk));
        let outcome = session.deliver(route, late, Instant::now());
        assert_eq!(outcome.changed, Changed::Nothing);
        assert_eq!(session.exports, before);
        Ok(())
    }
}
