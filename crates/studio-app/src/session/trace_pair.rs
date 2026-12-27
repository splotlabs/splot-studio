// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Attach both runs in one inspect worker. The session keeps the paths
//! and digests needed to recheck a position on return from Analyze.

use super::{Changed, Delivery, Intent, Outcome, Role, Route, Session, Workspace, ending_text};
use crate::analysis::OutputTarget;
use crate::compare::SavedComparison;
use crate::decisions::{Input, pair::Cursor, text::Fact};
use crate::investigation::SavedPair;
use crate::queue::ItemId;
use crate::state::trace_digest;
use std::time::Instant;
use studio_domain::compare::{ComparisonSetup, Reference, StreamInput, compare_configuration};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::{Command, Event};
use studio_domain::trace::pair::{PairId, PairRequest, PairSummary, Side};
use studio_domain::trace::{TraceAssociation, sidecar_path};

pub(super) struct Link {
    saved: SavedPair,
    checking: bool,
    return_document: Option<u64>,
}

fn association(stream: &StreamInput) -> Result<TraceAssociation, String> {
    let encode = stream
        .encode
        .as_ref()
        .ok_or("This output has no encode record.")?;
    if stream.selection != LayerDecodeSelection::Default || encode.file.is_none() {
        return Err("Select the original verified output at its default operating point.".into());
    }
    let path = stream.path.to_path_buf().map_err(|why| why.to_string())?;
    Ok(TraceAssociation {
        sidecar: WirePath::from_path(&sidecar_path(&path)),
        output: stream.path.clone(),
        source: encode.source.path.clone(),
        video_stream: encode.source.video_stream,
        fingerprint: encode.source.fingerprint,
        settings: encode.requested.clone(),
        options: encode
            .codec
            .clone()
            .ok_or("The codec revision is unknown.")?,
    })
}

impl SavedPair {
    fn request(&self) -> Result<Command, String> {
        self.validate().map_err(|why| {
            format!("Studio cannot open the trace pair. The record contains {why}.")
        })?;
        Ok(Command::TracePair {
            pair: Box::new(PairRequest {
                id: self.id,
                a: association(&self.streams[0])?,
                b: association(&self.streams[1])?,
            }),
        })
    }

    fn verify(
        &self,
        summary: &PairSummary,
        lab: &crate::experiment::Lab,
    ) -> Result<Vec<Fact>, String> {
        if self.id != summary.id {
            return Err("The trace identities changed.".into());
        }
        let mut facts = Vec::new();
        for (i, s) in self.streams.iter().enumerate() {
            let job = s.encode.as_ref().ok_or("Missing encode record.")?;
            let file = job.file.as_ref().ok_or("Missing published output.")?;
            let digest = &summary.outputs[i];
            if digest.sha256 != file.digest.sha256
                || digest.bytes != file.digest.bytes
                || digest.bytes != job.bytes
                || job.frames != summary.output_frames
            {
                return Err("The verified output differs from the saved job.".into());
            }
            let base = job.requested.base;
            facts.push((
                if i == 0 { "Job A" } else { "Job B" },
                format!(
                    "CRF {} · preset {} · {}",
                    base.crf.get(),
                    base.preset.get(),
                    base.output.label()
                ),
            ));
        }
        for (i, s) in self.streams.iter().enumerate() {
            let score = measurement(lab, s, summary)
                .unwrap_or_else(|| "No verified experiment measurement.".into());
            facts.push((if i == 0 { "Trial A" } else { "Trial B" }, score));
        }
        if let [Some(a), Some(b)] = self.streams.each_ref().map(|s| s.encode.as_deref()) {
            let settings = compare_configuration(a, b);
            for row in crate::present::compare::setting_rows(&settings) {
                let text = format!("{} · A {} · B {}", row.key, row.a, row.b);
                facts.push(("Request", crate::investigation::clean(&text, 512, false)));
            }
        }
        Ok(facts)
    }
}

fn redraw() -> Outcome {
    Outcome {
        decisions: true,
        ..Outcome::nothing()
    }
}

impl Session {
    fn trial_trace(&self) -> Option<(ItemId, [u8; 32])> {
        let item = self.state.publisher(self.trial_output().ok()?)?;
        Some((item, trace_digest(self.state.item(item)?)?))
    }

    pub(crate) fn trace_a(&self) -> Option<(ItemId, [u8; 32])> {
        let (id, digest) = self.trace_anchor?;
        (trace_digest(self.state.item(id)?)? == digest).then_some((id, digest))
    }

    pub(crate) fn trial_trace_actions(&self) -> (bool, bool, bool) {
        let selected = self.trial_trace();
        let anchor = self.trace_a();
        (
            selected.is_some(),
            selected.is_some() && selected == anchor,
            selected.zip(anchor).is_some_and(|((_, b), (_, a))| a != b),
        )
    }

    pub(super) fn pick_trial_trace(&mut self, second: bool) -> Outcome {
        let Some((id, _)) = self.trial_trace() else {
            self.lab
                .say("Select a trial with recorded decisions.", true);
            return Outcome::nothing();
        };
        if !second {
            self.lab.say(
                "Select another trial. Then select Compare Decisions with A.",
                false,
            );
        }
        self.pick_trace(id, second)
    }

    pub(super) fn pick_trace(&mut self, id: ItemId, second: bool) -> Outcome {
        let Some(b) = self.state.item(id).and_then(trace_digest) else {
            return Outcome::nothing();
        };
        if !second {
            self.trace_anchor = Some((id, b));
            return Outcome {
                experiment: true,
                ..redraw()
            };
        }
        let Some((first, a)) = self.trace_a().filter(|(_, digest)| *digest != b) else {
            let outcome = self.begin_pair_check();
            self.pair_failed("Select a job with different decisions for B.".into());
            return outcome;
        };
        let [Some(left), Some(right)] = [first, id].map(|i| self.state.comparable_item(i)) else {
            return Outcome::nothing();
        };
        self.lab.notice = None;
        self.lab.shown = false;
        self.inspect_pair(PairId { a, b }, [left, right], Cursor::default())
    }

    pub(super) fn remove_pair(&mut self) -> Outcome {
        self.investigation.remove_pair();
        self.detach_pair();
        redraw()
    }

    pub(super) fn detach_pair(&mut self) {
        if self.trace_pair.take().is_some() || self.decisions.pair().is_some() {
            self.trace_worker = None;
            self.decisions.detach();
        }
    }

    pub(super) fn reopen_pair(&mut self) -> Outcome {
        let Some(pair) = self.investigation.record().trace_pair.as_deref().cloned() else {
            return Outcome::nothing();
        };
        self.inspect_pair(pair.id, pair.streams, pair.cursor)
    }

    /// Check the exact job records and return to the requested observations.
    pub fn inspect_pair(
        &mut self,
        id: PairId,
        mut streams: [StreamInput; 2],
        cursor: Cursor,
    ) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        // Only requested settings are checked against the manifest. Do not
        // attribute imported effective policy text to the verified trace.
        for stream in &mut streams {
            if let Some(job) = &mut stream.encode {
                job.effective.clear();
            }
        }
        self.trace_pair = Some(Box::new(Link {
            saved: SavedPair {
                id,
                streams,
                cursor,
            },
            checking: true,
            return_document: None,
        }));
        self.check_pair()
    }

    fn begin_pair_check(&mut self) -> Outcome {
        self.trace_worker = None;
        self.trace.clear_check();
        self.decisions.checking_pair();
        self.trace_pair_started = self.changed_files.start();
        Outcome {
            changed: Changed::Phase,
            ..redraw()
        }
    }

    fn check_pair(&mut self) -> Outcome {
        let outcome = self.begin_pair_check();
        let Some(link) = &mut self.trace_pair else {
            return redraw();
        };
        link.checking = true;
        link.return_document = None;
        let spawn = self.trace_workers_started;
        self.trace_workers_started += 1;
        let started = link.saved.request().and_then(|command| {
            let mut worker = self.spawn_as(Role::Inspect, Route::Trace(spawn))?;
            worker.send(1, command).map_err(|why| why.to_string())?;
            Ok(worker)
        });
        match started {
            Ok(worker) => self.trace_worker = Some((spawn, worker)),
            Err(why) => self.pair_failed(why),
        }
        outcome
    }

    fn pair_failed(&mut self, why: String) {
        self.trace_worker = None;
        self.trace_pair = None;
        self.decisions.refused(why);
    }

    /// Drop machine evidence on a change report. Keep the saved link
    /// and the route from the followed document for a fresh check.
    pub(super) fn invalidate_changed_pair(&mut self) -> bool {
        let Some(browser) = self.decisions.pair() else {
            return false;
        };
        let link = self.trace_pair.as_deref();
        let saved = link
            .map(|l| &l.saved)
            .or(self.investigation.record().trace_pair.as_deref());
        let Some(saved) = saved else { return false };
        let failed = link.and_then(|l| l.return_document).is_some_and(|id| {
            self.analysis.documents().iter().any(|doc| {
                doc.id() == id
                    && matches!(
                        doc.phase(),
                        crate::analysis::Phase::Changed { .. }
                            | crate::analysis::Phase::Missing
                            | crate::analysis::Phase::Failed { .. }
                    )
            })
        });
        let changed = |path, file, digest| {
            self.changed_files
                .trace_changed(path, file, digest, self.trace_pair_started)
        };
        if !failed
            && !saved
                .streams
                .iter()
                .zip(&browser.summary.outputs)
                .zip(&browser.summary.files)
                .any(|((s, digest), files)| {
                    changed(&s.path, &files.output, digest)
                        || s.encode.as_ref().is_some_and(|e| {
                            changed(&e.source.path, &files.source, &browser.summary.source)
                        })
                })
        {
            return false;
        }
        self.trace_worker = None;
        self.decisions
            .refused("Studio cannot verify the files. Check the pair again.".into());
        true
    }

    pub(super) fn deliver_pair(&mut self, delivery: Delivery) -> Outcome {
        let Some(link) = &mut self.trace_pair else {
            return Outcome::nothing();
        };
        match delivery {
            Delivery::Ended(ending) => self.pair_failed(ending_text(&ending)),
            Delivery::Event(envelope) if link.checking && envelope.request_id == 1 => {
                match envelope.body {
                    Event::TracePaired { summary } => {
                        match link.saved.verify(&summary, &self.lab) {
                            Ok(facts) => {
                                link.checking = false;
                                for (stream, files) in link.saved.streams.iter().zip(&summary.files)
                                {
                                    let since = self.trace_pair_started;
                                    self.changed_files.resolved(
                                        &stream.path,
                                        Some(&files.output),
                                        since,
                                    );
                                    if let Some(job) = &stream.encode {
                                        self.changed_files.resolved(
                                            &job.source.path,
                                            Some(&files.source),
                                            since,
                                        );
                                    }
                                }
                                let effects = self.decisions.open_pair(summary, link.saved.cursor);
                                self.decisions.set_pair_configuration(facts);
                                if !self.invalidate_changed_pair() {
                                    self.send_decisions(effects);
                                }
                            }
                            Err(why) => self.pair_failed(why),
                        }
                    }
                    Event::TraceRefused { refusal } => {
                        self.pair_failed(crate::trace::refusal_text(&refusal));
                    }
                    Event::Error { message, .. } => self.pair_failed(message),
                    _ => self.pair_failed("Studio did not receive a verified pair.".into()),
                }
            }
            Delivery::Event(envelope) if !link.checking => {
                let (changed, effects) = self.decisions.event(envelope.request_id, envelope.body);
                if !changed {
                    return Outcome::nothing();
                }
                if let Some(browser) = self.decisions.pair() {
                    if browser.ready() {
                        link.saved.cursor = browser.cursor;
                        self.investigation.keep_pair(&link.saved);
                    }
                    self.send_decisions(effects);
                } else {
                    self.trace_pair = None;
                    self.trace_worker = None;
                }
            }
            _ => return Outcome::nothing(),
        }
        redraw()
    }

    /// The current Analyze document is one of the outputs just followed.
    #[must_use]
    pub fn can_return_to_pair(&self) -> bool {
        self.analysis.shown().is_some_and(|doc| {
            self.trace_pair
                .as_ref()
                .is_some_and(|link| link.return_document == Some(doc.id()))
        })
    }

    pub(super) fn pair_action(&mut self, input: &Input, now: Instant) -> Option<Outcome> {
        self.trace_pair.as_ref()?;
        match input {
            Input::OpenFromAnalyze if self.can_return_to_pair() => Some(self.check_pair()),
            Input::Close => {
                self.trace_pair = None;
                self.trace_worker = None;
                if self
                    .decisions
                    .pair()
                    .is_some_and(crate::decisions::pair::Browser::ready)
                {
                    self.decisions.input(Input::Close);
                } else {
                    self.decisions.detach();
                }
                self.persist_view();
                Some(redraw())
            }
            Input::AnalyzeSide(side) => Some(self.follow_pair(*side, now)),
            Input::ComparePair => Some(self.compare_pair(now)),
            _ => None,
        }
    }

    fn follow_pair(&mut self, side: Side, now: Instant) -> Outcome {
        let Some(link) = &mut self.trace_pair else {
            return redraw();
        };
        let Some(browser) = self.decisions.pair().filter(|b| b.ready()) else {
            return redraw();
        };
        let Some(page) = &browser.page else {
            return redraw();
        };
        let coding = if side == browser.cursor.side {
            Some(page.coding)
        } else {
            page.other
        };
        let Some((frame, range)) = coding.and_then(|c| Some((c.frame, c.bytes?))) else {
            return redraw();
        };
        let stream = &link.saved.streams[usize::from(side == Side::B)];
        let Some(file) = stream.encode.as_ref().and_then(|e| e.file.as_ref()) else {
            return redraw();
        };
        let Ok(path) = stream.path.to_path_buf() else {
            return redraw();
        };
        let mut target = OutputTarget::new(
            frame.display_index,
            stream.selection,
            file.fingerprint,
            Some(file.digest.clone()),
        );
        target.set_syntax_byte(range.offset);
        let effects =
            match self
                .analysis
                .open_trial_file(path, Some(file), file.digest.clone(), Some(target))
            {
                Ok(effects) => effects,
                Err(why) => {
                    self.decisions.say(why, true);
                    return redraw();
                }
            };
        link.saved.cursor = browser.cursor;
        link.return_document = self.analysis.shown().map(crate::analysis::Document::id);
        self.decisions.input(Input::Close);
        self.send_inspect(effects);
        let mut result = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
        self.persist_view();
        self.sync_analysis_preview();
        self.sync_block_overlay();
        result.analysis |= self.analysis.take_dirty();
        result.preview = self.preview.take_dirty();
        result.decisions = true;
        result
    }

    fn compare_pair(&mut self, now: Instant) -> Outcome {
        let Some(link) = &self.trace_pair else {
            return redraw();
        };
        if !self
            .decisions
            .pair()
            .is_some_and(crate::decisions::pair::Browser::ready)
        {
            return redraw();
        }
        let [a, b] = link.saved.streams.clone();
        let saved = SavedComparison {
            setup: ComparisonSetup::new(Reference::Stream(a), b),
            identity: None,
            position: None,
            view: crate::compare::pictures::SavedView::default(),
        };
        self.decisions.input(Input::Close);
        self.compare_dialog = None;
        self.compare_pictures.restore(Some(&saved));
        let effects = self.compare.open_published(saved.setup);
        self.run_compare(effects);
        let effects = self.metrics.replace(None);
        self.run_metrics(effects);
        let mut result = self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
        self.read_compare_if_shown();
        self.sync_metrics();
        self.persist_view();
        result.compare |= self.compare.take_dirty() | self.metrics.take_dirty();
        result.merge(self.sync_compare_pictures());
        result.decisions = true;
        result
    }
}

// Attach an existing measurement only to the same frozen job, source and
// published file. Source and output fingerprints alone are insufficient.
fn measurement(
    lab: &crate::experiment::Lab,
    stream: &StreamInput,
    summary: &PairSummary,
) -> Option<String> {
    let job = stream.encode.as_ref()?;
    let file = job.file.as_ref()?;
    let same = |e: &crate::experiment::Experiment| {
        e.trials.iter().enumerate().find_map(|(i, trial)| {
            let result = trial.result()?;
            if result.path != stream.path
                || trial.job.settings != job.requested
                || trial.job.identity != job.codec
                || e.source != job.source
                || result.selection != stream.selection
                || result.encode.as_ref()?.file.as_ref()? != file
            {
                return None;
            }
            let metrics = e.measured(trial).ok()?;
            let identity = &metrics.request.identity;
            let source = identity.a.digest.as_ref()?;
            if summary.source.sha256 != source.sha256
                || summary.source.bytes != source.bytes
                || identity.b.digest.as_ref() != Some(&file.digest)
                || identity.codec_revision != summary.codec_revision
                || metrics.measured != job.frames
            {
                return None;
            }
            let choice = e.metric_choice();
            let value = crate::experiment::quality_value(metrics)?;
            Some(format!(
                "Trial {} · {} {} · {} frames · {} bytes",
                i + 1,
                crate::render::quality_name(choice),
                crate::render::quality_text(value, choice),
                metrics.measured,
                job.bytes
            ))
        })
    };
    lab.experiment().and_then(same).or_else(|| {
        lab.curves
            .saved_reference()
            .and_then(same)
            .map(|s| format!("Reference · {s}"))
    })
}
