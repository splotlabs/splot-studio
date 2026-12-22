// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The investigation of the session: notes, bookmarks, and the save, open
//! and report of an investigation file. The window reads and writes the
//! files on another thread. This module gives it the values to write and
//! takes the values it read. Nothing here changes a queue item or its job.

use std::time::Instant;

mod offline;

use studio_domain::compare::scan::ScanOutcome;

use super::{Intent, Outcome, Session, analysis, int};
use crate::compare::Status;
use crate::experiment::{Experiment, Selection};
use crate::investigation::{
    Bookmark, Input, Investigation, Loaded, MAX_LABEL, OpenFile, Provenance, Record, RelinkError,
    Snapshot, Target, Verified, clean, document_of, report, trace_of,
};
use crate::present::analysis::row_title;
use crate::workspace::Workspace;

/// The first characters of a revision, as the workspaces show it.
fn short(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}

impl Session {
    /// The notes and bookmarks.
    #[must_use]
    pub const fn investigation(&self) -> &Investigation {
        &self.investigation
    }

    /// The Splot revision of the engine, when it has answered. All roles
    /// of one engine executable have the same revision.
    pub(crate) fn codec_revision(&self) -> Option<&str> {
        self.state
            .capabilities()?
            .options
            .as_ref()
            .map(|options| options.codec_revision.as_str())
    }

    pub(crate) fn curve_export(&self) -> Option<crate::experiment::report::Export> {
        self.lab
            .capture(self.engine_version.as_deref()?, self.codec_revision()?)
    }

    /// Why the selection cannot be bookmarked now, or `None` when it can.
    #[must_use]
    pub fn bookmark_refusal(&self) -> Option<&'static str> {
        if self.state.workspace() == Workspace::Compare && self.canvas_active() {
            return self
                .canvas_result()
                .is_none()
                .then_some("Verify both canvases before you add a bookmark.");
        }
        if self.state.workspace() == Workspace::Compare {
            return self
                .first_difference()
                .is_none_or(|result| !matches!(result.outcome, ScanOutcome::FirstMismatch { .. }))
                .then_some("Find a difference in Compare before you add a bookmark.");
        }
        match self.analysis.shown() {
            Some(doc) if doc.place().is_some() => None,
            Some(doc) if doc.digest().is_some() => Some("Select an element in Analyze first."),
            Some(_) => Some("Studio must read the stream to its end before it can bookmark it."),
            None => Some("Open a stream in Analyze and select an element first."),
        }
    }

    /// The user did something to the investigation.
    pub fn investigation_input(&mut self, input: Input, now: Instant) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        match input {
            Input::PreviewReport(open) => {
                self.investigation.preview = None;
                if open {
                    match self.offline_report() {
                        Ok(report) => self.investigation.preview = Some(Box::new(report)),
                        Err(error) => self.investigation.say(error.to_string(), true),
                    }
                }
                return outcome;
            }
            Input::OpenPair => return self.reopen_pair(),
            Input::RemovePair => outcome = self.remove_pair(),
            Input::Notes(text) => self.investigation.set_notes(&text),
            Input::Note(index, text) => self.investigation.set_note(index, &text),
            Input::Remove(index) => self.investigation.remove(index),
            Input::StepResult(forward) => {
                if let Some(result) = self.investigation.result_mut() {
                    result.step(forward);
                }
                return outcome;
            }
            Input::Add => self.bookmark_selection(),
            Input::Go(index) => {
                let Some(mark) = self.investigation.record().bookmarks.get(index) else {
                    return outcome;
                };
                if let Target::Canvases { pair, .. } = &mark.target {
                    return self.reopen_canvases(*pair.clone(), now);
                }
                if let Target::Mismatch { result, .. } = &mark.target {
                    if self.first_difference() == Some(result.as_ref()) {
                        let result = result.clone();
                        outcome.merge(
                            self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now),
                        );
                        outcome.merge(self.jump_to_mismatch(&result));
                    } else {
                        self.investigation.say(
                            "Studio cannot verify this bookmark. Open its comparison and run Find First Difference.",
                            true,
                        );
                    }
                    self.persist();
                    return outcome;
                }
                if let Some(place) = mark.target.decision() {
                    let name = mark.target.labels().0.to_owned();
                    if trace_of(&self.decisions, &mark.target) {
                        outcome.merge(self.decisions_go_to(place));
                    } else {
                        self.investigation.say(
                            format!(
                                "Studio cannot verify the trace of this bookmark. Use Verify \
                                 Trace on the converted file {name}. Studio then compares the \
                                 SHA-256 of its output with the bookmark."
                            ),
                            true,
                        );
                    }
                    self.persist();
                    return outcome;
                }
                outcome.merge(self.go_to_stream(index, now));
            }
        }
        // Notes are the work of a person: the journal takes each edit.
        self.persist();
        outcome
    }

    /// Goes to the stream bookmark at `index`. A decoder block is selected
    /// again only with the codec revision that gave its identity. Otherwise
    /// the frame that holds it is selected, and the panel says why.
    fn go_to_stream(&mut self, index: usize, now: Instant) -> Outcome {
        let Some(mark) = self.investigation.record().bookmarks.get(index) else {
            return Outcome::nothing();
        };
        let Target::Stream {
            name,
            offset,
            output,
            block,
            operation,
            ..
        } = &mark.target
        else {
            return Outcome::nothing();
        };
        let Some(at) = document_of(&self.analysis, &mark.target) else {
            let text = format!(
                "Studio cannot verify the file of this bookmark. Open the stream {name} in \
                 Analyze and let Studio read it to its end. Studio then compares its SHA-256 \
                 with the bookmark."
            );
            self.investigation.say(text, true);
            return Outcome::nothing();
        };
        let (offset, output, block) = (*offset, *output, block.clone());
        let current = self.codec_revision().map(str::to_owned);
        if let Some(op) = operation {
            if op.compatible(current.as_deref()) {
                let replay = op.replay();
                return self.show_in_analyze(at, now, |analysis| analysis.go_to_operation(replay));
            }
            let outcome = self.show_place(at, offset, None, now);
            self.investigation.say("Studio selected the coded byte. The saved operation requires the same Studio version, build marker, protocol and codec.",true);
            return outcome;
        }
        match block {
            Some(block) if current.as_deref() == Some(&block.codec_revision) => {
                self.show_in_analyze(at, now, |analysis| analysis.go_to_block(&block))
            }
            Some(block) => {
                let frame = block.frame.coded_offset;
                let outcome = self.show_place(at, frame, Some(block.output), now);
                self.investigation.say(
                    format!(
                        "Studio selected the frame that holds the bookmarked {}. The block \
                         identity comes from codec {}. This engine has codec {}. A block \
                         identity applies only to the codec that gave it. Select the block again.",
                        block.describe(),
                        short(&block.codec_revision),
                        current.as_deref().map_or("not known", short),
                    ),
                    true,
                );
                outcome
            }
            None => self.show_place(at, offset, output, now),
        }
    }

    /// Bookmarks the selection of the shown document, with its decoder
    /// block when one is selected.
    fn bookmark_selection(&mut self) {
        if self.state.workspace() == Workspace::Compare {
            if let Some((pair, _)) = self.canvas_result() {
                self.investigation.add(Bookmark {
                    note: String::new(),
                    target: Target::Canvases {
                        name: pair.label(),
                        pair: Box::new(pair.clone()),
                    },
                });
            } else if !self.canvas_active() {
                self.bookmark_mismatch();
            }
            return;
        }
        let place = self
            .analysis
            .shown()
            .and_then(|doc| Some((doc.path(), doc.place()?)));
        match (place, self.bookmark_refusal()) {
            (Some((path, place)), _) => {
                let name = path.file_name().map_or_else(String::new, |name| {
                    clean(&name.to_string_lossy(), MAX_LABEL, false)
                });
                // A block identity is kept only with the decoder revision that gave it.
                let operation = self
                    .analysis
                    .shown()
                    .and_then(analysis::Document::saved_operation);
                let block = self
                    .codec_revision()
                    .filter(|_| operation.is_none())
                    .and_then(|revision| self.analysis.saved_block(revision));
                let mut element = operation
                    .as_ref()
                    .map_or_else(|| row_title(&place.row), |op| op.label());
                if let Some(block) = &block {
                    element = format!("{element} \u{b7} {}", block.describe());
                }
                self.investigation.add(Bookmark {
                    note: String::new(),
                    target: Target::Stream {
                        name,
                        digest: place.digest,
                        offset: operation
                            .as_ref()
                            .map_or(place.offset, |op| op.frame.coded_offset),
                        operation,
                        element: clean(&element, MAX_LABEL, false),
                        output: place.output,
                        block,
                    },
                });
            }
            (None, refusal) => self.investigation.say(refusal.unwrap_or_default(), true),
        }
    }

    fn bookmark_mismatch(&mut self) {
        let bookmark = self.first_difference().and_then(|result| {
            if !matches!(result.outcome, ScanOutcome::FirstMismatch { .. }) {
                return None;
            }
            let Status::Ready(pair) = self.compare.status() else {
                return None;
            };
            let path = pair.setup.b.path.to_path_buf().ok()?;
            let name = clean(&path.file_name()?.to_string_lossy(), MAX_LABEL, false);
            Some(Bookmark {
                note: String::new(),
                target: Target::Mismatch {
                    name,
                    result: Box::new(result.clone()),
                },
            })
        });
        if let Some(bookmark) = bookmark {
            self.investigation.add(bookmark);
        } else if let Some(refusal) = self.bookmark_refusal() {
            self.investigation.say(refusal, true);
        }
    }

    /// Shows document `at` in Analyze and selects the element at byte
    /// `offset`, or output picture `output` of a complete timeline.
    pub(super) fn show_place(
        &mut self,
        at: usize,
        offset: u64,
        output: Option<u64>,
        now: Instant,
    ) -> Outcome {
        self.show_in_analyze(at, now, |analysis| analysis.go_to_place(offset, output))
    }

    /// Shows document `at` in Analyze and goes to a place in it with `go`.
    pub(super) fn show_in_analyze(
        &mut self,
        at: usize,
        now: Instant,
        go: impl FnOnce(&mut crate::analysis::Analysis) -> Vec<analysis::Effect>,
    ) -> Outcome {
        let mut outcome = self.analysis_input(analysis::Input::Show(int(at)));
        let effects = go(&mut self.analysis);
        self.send_inspect(effects);
        outcome.compare |= self.sync_canvases();
        // A selected output picture is shown, as for a timeline selection.
        self.sync_analysis_preview();
        self.sync_block_overlay();
        outcome.analysis |= self.analysis.take_dirty();
        outcome.preview = self.preview.take_dirty();
        outcome.merge(self.dispatch(
            Intent::WorkspaceRequested(crate::workspace::Workspace::Analyze),
            now,
        ));
        outcome
    }

    /// What a save writes: the view as the journal records it.
    #[must_use]
    pub fn investigation_snapshot(&self) -> Snapshot {
        let view = self.view();
        Snapshot {
            semantic: self.saved_semantic(view.comparison.as_ref()),
            view,
            codec_revision: self.codec_revision().map(str::to_owned),
            first_difference: self.first_difference().cloned().map(Box::new),
        }
    }

    /// A save ended. `saved` is the record and the experiment that the file
    /// holds.
    pub fn investigation_saved(
        &mut self,
        saved: Result<(Record, Option<Experiment>, Option<Selection>), String>,
    ) {
        match saved {
            Ok((record, experiment, curves)) => {
                self.investigation.saved(&record);
                self.lab.filed = experiment;
                self.lab.filed_curves = curves;
            }
            Err(error) => self.investigation.say(error, true),
        }
    }

    /// Whether an Open of an investigation file can replace notes,
    /// bookmarks or an ended experiment that no file holds. Open asks first.
    #[must_use]
    pub fn open_replaces_unsaved(&self) -> bool {
        self.investigation.unsaved() || self.lab.unsaved()
    }

    /// Something about a file task to say in the panel.
    pub fn investigation_said(&mut self, text: String, problem: bool) {
        self.investigation.say(text, problem);
    }

    /// The report of the investigation as this session knows it.
    #[must_use]
    pub fn investigation_report(&self) -> String {
        let mut text = report(
            self.investigation.record(),
            &self.analysis,
            &self.decisions,
            &self.compare,
            &self.metrics,
            &Verified {
                files_changed: self.shown_pair_changed(),
                difference: self.first_difference(),
                canvases: self.canvas_result(),
            },
            &Provenance {
                app_version: env!("CARGO_PKG_VERSION"),
                codec_revision: self.codec_revision(),
            },
        );
        crate::render::semantic::append(&mut text, self);
        if let Some(report) = self
            .decisions
            .pair()
            .and_then(crate::decisions::pair::Browser::report)
        {
            text.push('\n');
            text.push_str(&report);
        }
        text
    }

    /// Freeze the current report and the evidence selected in Compare or Analyze.
    ///
    /// # Errors
    /// Returns an error if the evidence exceeds the portable format limits.
    pub fn offline_report(
        &self,
    ) -> Result<crate::investigation::offline::Report, crate::investigation::FileError> {
        use studio_domain::compare::Side;
        let mut text = self.investigation_report();
        let mut locator = None;
        if self.state.workspace() == Workspace::Compare
            && let Some((selection, evidence)) = self.semantic_evidence()
        {
            let (side, index) = if selection.position.a.is_some() {
                (Side::A, 0)
            } else {
                (Side::B, 1)
            };
            if let Some(offset) = evidence.byte(side, selection.row as usize) {
                use std::fmt::Write as _;
                let _ = writeln!(text, "Report link · Side {side} · File byte {offset}");
                locator = Some(crate::investigation::offline::Locator {
                    source: evidence.headers.sources[index].digest.clone(),
                    codec: evidence.headers.codec_revision.clone(),
                    offset: Some(offset),
                    finding: None,
                    sample: None,
                    scope: None,
                    operation: None,
                });
            }
        }
        crate::investigation::offline::Report::capture(
            text,
            self.investigation.record(),
            &self.analysis,
            &self.preview,
            self.codec_revision(),
            locator,
        )
    }

    /// The saved result uses the current engine build and codec revision.
    #[must_use]
    pub fn investigation_build_matches(&self) -> bool {
        self.investigation.result().is_some_and(|result| {
            result.matches_build(
                self.engine_version.as_deref(),
                self.codec_revision(),
                crate::BUILD_COMMIT,
            )
        })
    }

    /// Take a user-selected file, without opening any media for a CLI result.
    pub fn investigation_file_opened(&mut self, opened: OpenFile, now: Instant) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        match opened {
            OpenFile::Offline(opened) => {
                self.investigation.import_offline(opened);
                Outcome::nothing()
            }
            OpenFile::Investigation(loaded) => self.investigation_opened(*loaded, now),
            OpenFile::Result(imported) => {
                self.investigation.import(imported);
                Outcome::nothing()
            }
        }
    }

    /// The complete source identity for one explicit relink.
    #[must_use]
    pub fn investigation_reference(
        &self,
        index: usize,
    ) -> Option<studio_domain::analysis::SourceDigest> {
        self.investigation.result()?.reference(index).cloned()
    }

    /// Show the result of reading an explicit relink candidate.
    pub fn investigation_relinked(&mut self, index: usize, verification: Result<(), RelinkError>) {
        if !self.shut_down
            && let Some(result) = self.investigation.result_mut()
        {
            result.relinked(index, verification);
        }
    }

    /// Takes an opened investigation in place of the documents, the
    /// comparison, the notes and the bookmarks. The queue and its jobs stay
    /// as they are. No file is read until its workspace shows it, and its
    /// identity is checked by that read.
    pub fn investigation_opened(&mut self, loaded: Loaded, now: Instant) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        self.clear_canvases();
        let Loaded {
            mut view,
            codec_revision,
            first_difference,
            semantic,
            refused,
            refused_reference,
            relocated,
        } = loaded;
        let mut status = vec!["Studio opened the investigation.".to_owned()];
        // An element index is a fact of one parser revision. A bookmark
        // names a byte offset, which is not.
        let current = self.codec_revision();
        if codec_revision.is_none() || codec_revision.as_deref() != current {
            for doc in &mut view.documents {
                if let Some(restore) = &mut doc.restore {
                    restore.selected = None;
                }
            }
            status.push(format!(
                "The file was saved with codec {}. This engine has codec {}. Studio does not \
                 restore the selected elements. Results of the saved codec do not apply.",
                codec_revision.as_deref().map_or("not known", short),
                current.map_or("not known", short),
            ));
        }
        if relocated > 0 {
            status.push(format!(
                "Studio found {relocated} of the files in the folder of the investigation \
                 file. It checks each file before it shows the file."
            ));
        }
        if refused > 0 {
            status.push(format!(
                "Studio left out {refused} file references. Their paths are not plain local \
                 paths of this system, or they do not name a regular file."
            ));
        }
        let workspace = view.workspace;
        let record: Record = std::mem::take(&mut view.investigation);
        let comparison = view.comparison.take();
        let metrics = view.metrics.take();
        let replacing = self
            .lab
            .experiment()
            .is_none_or(crate::experiment::Experiment::ended);
        status.extend(self.experiment_opened(view.experiment.take(), view.curves.take()));
        if refused_reference {
            let warning = "Studio left out the saved BD-rate reference. Check the selected presets before using the result.";
            status.push(warning.into());
            if replacing {
                self.lab.say(warning, true);
            }
        }

        self.trace_anchor = None;
        self.detach_pair();
        // Dialogs that were asked for the replaced documents have no target.
        self.locating = None;
        self.compare_dialog = None;
        let effects = self.analysis.replace(view);
        self.send_inspect(effects);
        self.restore_semantic(semantic, comparison.as_ref());
        self.compare_pictures.restore(comparison.as_ref());
        let effects = self.compare.replace(comparison);
        self.restore_first_difference(first_difference.map(|result| *result));
        self.run_compare(effects);
        let effects = self.metrics.replace(metrics);
        self.run_metrics(effects);
        self.investigation.opened(record, status.join(" "));

        let mut outcome = self.dispatch(Intent::WorkspaceRequested(workspace), now);
        // The pair is read again. The restored view and position apply to it.
        outcome.merge(self.sync_compare_pictures());
        self.read_if_shown();
        self.persist();
        self.sync_analysis_preview();
        self.sync_block_overlay();
        outcome.analysis |= self.analysis.take_dirty();
        outcome.compare |= self.compare.take_dirty();
        outcome.compare |= self.metrics.take_dirty();
        outcome.experiment = true;
        outcome.decisions = true;
        outcome.preview = self.preview.take_dirty();
        outcome
    }
}
