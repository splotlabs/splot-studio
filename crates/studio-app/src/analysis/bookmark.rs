// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The place of a selection, as a bookmark keeps it, and the way back to
//! it. Also the output picture that Compare asks Analyze to select.
//!
//! A place names a byte of a file by content, not by path: the SHA-256 of
//! the whole file and the first byte of the selected element. A byte offset
//! does not depend on the parser, so a place stays valid across codec
//! revisions. A block or transform selection is not kept. Its place is the
//! element and the output picture that hold it.

use std::path::Path;

use studio_domain::analysis::{DocumentSummary, Row, ScanOutcome, SourceDigest};
use studio_domain::job::SourceFingerprint;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, PictureSurface};
use studio_domain::timeline::TimelineTarget;

use super::document::{same_file, whole_digest};
use super::{Analysis, Asked, Document, Effect, Input, Origin, Phase, extent};
use crate::present::number;

/// The place of the selection of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// SHA-256 of the whole file.
    pub digest: SourceDigest,
    /// The selected element.
    pub row: Row,
    /// The first byte of the selected element.
    pub offset: u64,
    /// The output picture of the timeline selection, when there is one.
    pub output: Option<u64>,
}

impl Document {
    /// SHA-256 of the whole file, once a read reached its end.
    #[must_use]
    pub fn digest(&self) -> Option<&SourceDigest> {
        self.summary().and_then(whole_digest)
    }

    /// The place of the selection. `None` before a read reached the end of
    /// the file, and without a selection.
    #[must_use]
    pub fn place(&self) -> Option<Place> {
        let row = self.selected.as_ref()?.row.clone();
        Some(Place {
            digest: self.digest()?.clone(),
            offset: extent(&row.element).0,
            row,
            output: self
                .timeline
                .selection_for(self.layer_decode_selection())
                .and_then(|selection| selection.output_ordinal),
        })
    }
}

impl Analysis {
    /// Reveal the exact emission index after checking its full finding hash.
    pub(crate) fn go_to_finding(&mut self, index: usize) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(at) = self.open_index() {
            self.dirty = true;
            self.cancel_pending_selection(at);
            self.apply_evidence_tab(at, 2, true, &mut out);
            let evidence = &mut self.documents[at].evidence;
            evidence.finding_query.clear();
            evidence.rule_query.clear();
            evidence.layer = 0;
            evidence.severity = 0;
            evidence.first = index;
            self.pick_evidence(at, index, &mut out);
        }
        out
    }

    /// A check of the held file can turn into a fresh progressive read.
    pub(crate) fn pending_source_check(&self) -> Option<(u64, u64)> {
        let doc = self.shown()?;
        doc.relinking.as_ref()?;
        self.pending
            .iter()
            .find_map(|(&request, &(document, asked))| {
                (document == doc.id() && matches!(asked, Asked::VerifySource | Asked::Open))
                    .then_some((document, request))
            })
    }

    /// Retire only the request that the originating view cancelled.
    pub(crate) fn cancel_visit(&mut self, document: u64, request: u64) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(at) = self.index_of(document) else {
            return out;
        };
        let doc = &mut self.documents[at];
        match self.pending.get(&request) {
            Some(&(id, Asked::VerifySource)) if id == document => doc.relinking = None,
            Some(&(id, Asked::Open)) if id == document && doc.relinking.is_some() => {
                // Keep the expected digest if the read finishes before cancellation.
                self.cancel(at, &mut out);
                return out;
            }
            Some(&(id, Asked::Locate { .. }))
                if id == document && doc.locating == Some(request) =>
            {
                doc.locating = None;
            }
            _ => return out,
        }
        self.stop_request(request);
        self.dirty = true;
        out
    }

    /// Goes to the place a bookmark names in the shown document: selects
    /// the element at `offset`. With a complete timeline it selects output
    /// picture `output` instead, which selects the element too. Without one
    /// it says that the picture is not shown.
    pub(crate) fn go_to_place(&mut self, offset: u64, output: Option<u64>) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(at) = self.open_index() else {
            return out;
        };
        self.dirty = true;
        let doc = &mut self.documents[at];
        doc.notice = None;
        if doc.len().is_none_or(|len| offset >= len) {
            doc.notice = Some("The bookmark names a byte that this file does not have.".into());
            return out;
        }
        let indexed = doc
            .timeline
            .has_verified_index(doc.layer_decode_selection());
        self.cancel_pending_selection(at);
        match output {
            Some(index) if indexed => {
                let target = TimelineTarget::Output { index };
                self.timeline_input(at, &Input::TimelineSelect(target), &mut out);
            }
            _ => {
                self.select_byte_at(at, offset, &mut out);
                if let Some(index) = output {
                    self.documents[at].notice = Some(format!(
                        "The bookmark names output {}. Studio selected its element. \
                         Read all frames in Statistics to show the picture.",
                        number(index)
                    ));
                }
            }
        }
        out
    }
}

/// An output picture that Compare asked Analyze to select, with the file
/// as Compare read it. Output ordinals have a meaning only for that file
/// and its decoder operating point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTarget {
    /// The output ordinal.
    pub output: u64,
    /// The decoder operating point of the ordinal.
    pub selection: LayerDecodeSelection,
    /// The file as Compare read it.
    pub fingerprint: SourceFingerprint,
    /// SHA-256 of the whole file, when Compare hashed it.
    pub digest: Option<SourceDigest>,
    /// Studio started the timeline build for this target.
    pub(super) building: bool,
    pub(crate) refresh_path: bool,
    syntax_byte: Option<u64>,
    sample_view: Option<(GrainPolicy, PictureSurface)>,
}

impl OutputTarget {
    /// Whether `summary` is a read of the bytes that Compare read: the same
    /// digest, or the same size and time when one side has no digest.
    fn read_in(&self, summary: &DocumentSummary) -> bool {
        match (&self.digest, whole_digest(summary)) {
            (Some(then), Some(now)) => then == now,
            _ if self.sample_view.is_some() || self.syntax_byte.is_some() => false,
            _ => same_file(self.fingerprint, summary.fingerprint),
        }
    }

    /// Output `output` of the file that Compare read with this fingerprint
    /// and digest, at this decoder operating point.
    #[must_use]
    pub const fn new(
        output: u64,
        selection: LayerDecodeSelection,
        fingerprint: SourceFingerprint,
        digest: Option<SourceDigest>,
    ) -> Self {
        Self {
            output,
            selection,
            fingerprint,
            digest,
            building: false,
            refresh_path: false,
            syntax_byte: None,
            sample_view: None,
        }
    }

    pub(crate) fn set_syntax_byte(&mut self, offset: u64) {
        self.syntax_byte = Some(offset);
    }

    pub(crate) fn set_sample_view(&mut self, grain: GrainPolicy, surface: PictureSurface) {
        self.sample_view = Some((grain, surface));
    }
}

impl Analysis {
    /// Shows the document of `path`, or opens it when no document reads
    /// that file. Then selects output picture `target.output` once the read
    /// ends: Studio builds the timeline of the document when it has none.
    /// A read or a timeline that already exists is used again.
    ///
    /// A document that was read from other bytes than Compare read is read
    /// again first: its read can be older than a change of the file. The
    /// engine checks the file again when it locates the output.
    pub(crate) fn open_output(
        &mut self,
        path: &Path,
        origin: Origin,
        target: OutputTarget,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        self.dirty = true;
        self.cancel_timeline_location(self.shown);
        // The previous digest belongs to the held document. Resolve the requested
        // path again for a semantic link, including a retargeted alias.
        let refresh = target.refresh_path && self.document_of(path).is_some();
        self.open(path.to_path_buf(), origin.clone(), &mut out);
        // `open` refuses a document over the limit and says so.
        if let Some(at) = self.document_of(path) {
            let doc = &mut self.documents[at];
            let older = matches!(&doc.phase, Phase::Open(summary)
                if !target.read_in(summary)
                    && (summary.outcome != ScanOutcome::Scanning
                        || !same_file(target.fingerprint, summary.fingerprint)));
            // A fingerprint cannot prove that a pending report belongs to
            // this link. Resolve the path again, even if the metadata matches.
            let replace_report = doc
                .pending_batch
                .as_ref()
                .is_some_and(|report| target.digest.as_ref() != Some(&report.digest));
            let replace_check = doc.relinking.is_some()
                && target.digest.is_some()
                && doc.relinking != target.digest;
            if replace_check || replace_report {
                doc.origin = origin;
                if target.digest.is_some() {
                    doc.relinking.clone_from(&target.digest);
                } else {
                    // A plain link cannot remove a required trial digest.
                    doc.restore = None;
                }
            }
            doc.output_target = Some(target);
            if older || refresh || replace_check || replace_report {
                doc.notice = None;
                let verified_target = doc
                    .output_target
                    .as_ref()
                    .is_some_and(|t| t.digest.is_some());
                self.read_again(at, &mut out);
                // A digest-bound link keeps the previous view until the new read succeeds.
                if older && !verified_target {
                    self.documents[at].restore = None;
                }
            }
            self.advance_output(at, &mut out);
        }
        out
    }

    /// Takes the next step to the output picture that document `at` waits
    /// for: none while its read runs, the timeline build, then the selection.
    pub(super) fn advance_output(&mut self, at: usize, out: &mut Vec<Effect>) {
        let Some(doc) = self.documents.get_mut(at) else {
            return;
        };
        let Some(target) = doc.output_target.clone() else {
            return;
        };
        let output = target.output;
        let summary = match &doc.phase {
            Phase::Open(summary) => summary,
            Phase::Unread | Phase::Opening | Phase::Cancelling => return,
            // The document says why it has no facts.
            _ => {
                doc.output_target = None;
                return;
            }
        };
        let matches = target.read_in(summary);
        if (target.sample_view.is_some() || target.syntax_byte.is_some())
            && !matches
            && summary.outcome == ScanOutcome::Scanning
        {
            return;
        }
        if matches && let Some(offset) = target.syntax_byte {
            doc.output_target = None;
            if offset >= summary.fingerprint.len {
                doc.notice = Some("The selected byte is outside this file.".into());
                return;
            }
            doc.bytes.shown = true;
            self.cancel_pending_selection(at);
            self.apply_evidence_tab(at, 1, true, out);
            self.select_byte_at(at, offset, out);
            self.dirty = true;
            return;
        }
        if matches && let Some((grain, surface)) = target.sample_view {
            (doc.grain, doc.surface, doc.zoom) = (grain, surface, 0);
            if doc.layers.select(target.selection) {
                self.invalidate_timeline_policy(at, out);
            }
        }
        // The inspector lists declared operating points only, so the user
        // cannot choose this layer there.
        if matches
            && matches!(target.selection, LayerDecodeSelection::EmbeddedLayer { .. })
            && self.documents[at].layers.select(target.selection)
        {
            self.invalidate_timeline_policy(at, out);
        }
        let doc = &mut self.documents[at];
        let picture = number(output);
        let problem = if !matches {
            Some(format!(
                "The file changed after Compare read it. Studio did not select output {picture}."
            ))
        } else if doc.layer_decode_selection() != target.selection {
            Some(format!(
                "This document decodes other layers than Compare. Studio did not select \
                 output {picture}."
            ))
        } else if target.building
            && !doc.timeline.collecting
            && !doc.timeline.has_verified_index(target.selection)
        {
            Some(format!(
                "Studio did not read all frames, so it did not select output {picture}."
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            doc.output_target = None;
            doc.notice = Some(problem);
            self.dirty = true;
            return;
        }
        if doc.timeline.has_verified_index(target.selection) {
            doc.output_target = None;
            let select = Input::TimelineSelect(TimelineTarget::Output { index: output });
            self.timeline_input(at, &select, out);
        } else if !doc.timeline.collecting {
            if let Some(target) = &mut doc.output_target {
                target.building = true;
            }
            self.timeline_input(at, &Input::TimelineBuild, out);
        }
        self.dirty = true;
    }
}
