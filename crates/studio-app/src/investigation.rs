// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Investigations: the notes and bookmarks of a piece of work, the file
//! that saves them with the view of the workspaces, and the report.
//!
//! An [`Investigation`] holds the human record ([`Record`]). The journal
//! keeps it with the view, so it survives a restart. The user saves it to
//! an investigation file ([`save`]) and opens one ([`load`]) explicitly.
//! The file holds references and identities only. It holds no media.
//!
//! Evidence rules:
//! - A bookmark names its file by content: the SHA-256 of the whole file
//!   and a byte offset ([`Target`]). A path or a file name is never proof.
//!   A bookmark is usable only while an open document has that digest
//!   ([`document_of`]).
//! - A view of a document applies again only to the same file. See
//!   [`crate::analysis::Restore::applies_to`]. The inspect process hashes
//!   the file. The window thread compares two digests.
//! - A stream bookmark can keep the selected decoder block or transform
//!   ([`SavedBlock`]). Its identity is a fact of one decoder revision. Go
//!   to selects it again only on the file of the same digest with the same
//!   codec revision. Otherwise it selects the frame that holds the block
//!   and says why.
//! - Notes and bookmark notes are kept when a file is missing or changed.
//!
//! To add a kind of evidence reference, add a variant to [`Target`] with
//! the identity of its evidence, and a new [`VERSION`]. A build that does
//! not know the variant refuses the file by its version.

use serde::{Deserialize, Serialize};
use studio_domain::analysis::SourceDigest;
use studio_domain::blocks::BlockId;
use studio_domain::compare::scan::{ScanOutcome, ScanResult};
use studio_domain::trace::TraceRequest;

use crate::analysis::{Analysis, SavedBlock};

pub(crate) mod canvas;
pub use canvas::{CanvasLocation, CanvasPair};
pub(crate) mod file;
pub mod offline;
mod report;
mod task_result;
#[cfg(test)]
mod tests;

pub use file::{
    FILE_NAME, FileError, Loaded, MAX_FILE_BYTES, OLDEST_VERSION, Snapshot, VERSION, load, save,
};
pub use report::{Provenance, Verified, report};
pub(crate) use task_result::read_open_with_cancel;
pub use task_result::{Imported, OpenFile, RelinkError, read_open, verify_source};

/// The most characters the notes keep.
pub const MAX_NOTES: usize = 32_768;

/// The most bookmarks an investigation keeps.
pub const MAX_BOOKMARKS: usize = 256;

/// The most characters the note of one bookmark keeps.
pub const MAX_BOOKMARK_NOTE: usize = 512;

/// The most characters a file name or an element description keeps.
pub const MAX_LABEL: usize = 255;

/// What a bookmark points at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// An element of an AV2 stream.
    Stream {
        /// The file name when the bookmark was made. For display only.
        name: String,
        /// SHA-256 of the whole file. This is the identity of the file.
        digest: SourceDigest,
        /// The first byte of the element.
        offset: u64,
        /// What the element was when the bookmark was made.
        element: String,
        /// The output picture, when the timeline selection named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<u64>,
        /// The selected decoder block, when there was one. Format 5 and later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<SavedBlock>,
        /// A sample operation to capture again. Format 14 and later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<Box<crate::analysis::SavedOperation>>,
    },
    /// A place in the decision trace of an encode. Format 4 and later.
    Decision {
        /// The output file name when the bookmark was made. For display only.
        name: String,
        /// SHA-256 of the whole output. A trace is used only when it names
        /// an output with this digest.
        digest: SourceDigest,
        /// The capture request of the trace. With the output digest it names
        /// the capture: the indexes below are places in that capture only.
        request: TraceRequest,
        /// The coding, by its index in the frame table of the trace.
        coding: u64,
        /// The superblock search, by its index in the superblock table.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        superblock: Option<u64>,
        /// The event, by its index in the event records of the trace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event: Option<u64>,
        /// The node of the event.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<BlockId>,
        /// What was selected when the bookmark was made.
        element: String,
    },
    /// One native canvas comparison. No values are trusted on import.
    Canvases {
        /// Comparison to run again.
        pair: Box<CanvasPair>,
        /// Display label only.
        name: String,
    },
    /// A native sample in a verified first-difference result.
    Mismatch {
        /// The decoded stream name. For display only.
        name: String,
        /// The result and the exact comparison policy that produced it.
        result: Box<ScanResult>,
    },
}

impl Target {
    /// The file name and the description. For display only.
    #[must_use]
    pub fn labels(&self) -> (&str, Option<&str>) {
        match self {
            Self::Stream { name, element, .. } | Self::Decision { name, element, .. } => {
                (name, Some(element))
            }
            Self::Canvases { name, .. } | Self::Mismatch { name, .. } => (name, None),
        }
    }

    pub(crate) const fn labels_mut(&mut self) -> (&mut String, Option<&mut String>) {
        match self {
            Self::Stream { name, element, .. } | Self::Decision { name, element, .. } => {
                (name, Some(element))
            }
            Self::Canvases { name, .. } | Self::Mismatch { name, .. } => (name, None),
        }
    }

    /// The SHA-256 of a target that names one file.
    #[must_use]
    pub const fn digest(&self) -> Option<&SourceDigest> {
        match self {
            Self::Stream { digest, .. } | Self::Decision { digest, .. } => Some(digest),
            Self::Canvases { .. } | Self::Mismatch { .. } => None,
        }
    }

    /// The place in the trace of a decision target.
    #[must_use]
    pub fn decision(&self) -> Option<crate::decisions::Place> {
        match *self {
            Self::Stream { .. } | Self::Canvases { .. } | Self::Mismatch { .. } => None,
            Self::Decision {
                coding,
                superblock,
                event,
                block,
                ..
            } => Some(crate::decisions::Place {
                coding,
                superblock,
                event: event.zip(block),
            }),
        }
    }
}

pub(crate) fn mismatch_location(result: &ScanResult) -> String {
    let ScanOutcome::FirstMismatch { sample } = result.outcome else {
        return String::new();
    };
    let point = sample.point;
    format!(
        "Output {} \u{b7} {:?} ({}, {})",
        crate::present::number(sample.output_b),
        point.plane,
        point.x,
        point.y
    )
}

/// A place the user marked, with the note the user wrote for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bookmark {
    /// The text of the user.
    pub note: String,
    /// The place.
    pub target: Target,
}

/// The human record of an investigation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Last verified pair. Opening it always requires a new check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_pair: Option<Box<SavedPair>>,
    /// Free notes.
    pub notes: String,
    /// The bookmarks, in the order the user made them.
    pub bookmarks: Vec<Bookmark>,
}

/// A request to verify two captures. No observations are imported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPair {
    /// Original sidecar digests in A, B order.
    pub id: studio_domain::trace::pair::PairId,
    /// Published files and their requested settings.
    pub streams: [studio_domain::compare::StreamInput; 2],
    /// Local event identity and position among matching trials.
    pub cursor: crate::decisions::pair::Cursor,
}

impl Record {
    /// Whether the investigation has no user content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.bookmarks.is_empty() && self.trace_pair.is_none()
    }

    pub(crate) fn has_canvases(&self) -> bool {
        self.bookmarks
            .iter()
            .any(|b| matches!(b.target, Target::Canvases { .. }))
    }

    pub(crate) fn has_operation(&self) -> bool {
        self.bookmarks.iter().any(|m| {
            matches!(
                m.target,
                Target::Stream {
                    operation: Some(_),
                    ..
                }
            )
        })
    }

    pub(crate) fn has_mismatch_bookmark(&self) -> bool {
        self.bookmarks
            .iter()
            .any(|bookmark| matches!(bookmark.target, Target::Mismatch { .. }))
    }
}

/// Text from a person or a file, made safe to show and to report: no
/// control character and no character that changes the text direction, and
/// at most `max` characters. With `lines`, line breaks and tabs stay.
#[must_use]
pub fn clean(text: &str, max: usize, lines: bool) -> String {
    text.chars()
        .filter(|c| {
            (lines && matches!(c, '\n' | '\t'))
                || !(c.is_control()
                    || matches!(
                        c,
                        '\u{61C}'
                            | '\u{200E}'
                            | '\u{200F}'
                            | '\u{2028}'..='\u{202E}'
                            | '\u{2066}'..='\u{2069}'
                    ))
        })
        .take(max)
        .collect()
}

/// The index of the open document whose file is the file of the stream
/// target `target`. `None` when no document has been read to its end with
/// that content, and for a decision target.
#[must_use]
pub fn document_of(analysis: &Analysis, target: &Target) -> Option<usize> {
    let Target::Stream { digest, .. } = target else {
        return None;
    };
    analysis
        .documents()
        .iter()
        .position(|doc| doc.digest() == Some(digest))
}

/// Whether the attached trace of `decisions` is the capture of the decision
/// target `target`: the same output and the same capture request.
#[must_use]
pub fn trace_of(decisions: &crate::decisions::Decisions, target: &Target) -> bool {
    let Target::Decision {
        digest, request, ..
    } = target
    else {
        return false;
    };
    decisions
        .attached()
        .is_some_and(|attached| attached.is_output(digest) && attached.summary.request == *request)
}

/// Something the user did to the investigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Recheck the saved pair before showing any decisions.
    OpenPair,
    /// Remove the link without changing the files.
    RemovePair,
    /// Start a new offline preview or discard the current one.
    PreviewReport(bool),
    /// The notes, as edited.
    Notes(String),
    /// Bookmark the selection in Analyze or the verified mismatch in Compare.
    Add,
    /// Remove the bookmark at this index.
    Remove(usize),
    /// The note of the bookmark at this index, as edited.
    Note(usize, String),
    /// Go to the bookmark at this index.
    Go(usize),
    /// Select the next or previous record in a CLI result.
    StepResult(bool),
}

/// The notes and bookmarks of the session, and what the last action said.
#[derive(Debug, Default)]
pub struct Investigation {
    record: Record,
    /// The record has content that no investigation file holds for certain.
    unsaved: bool,
    status: Option<(String, bool)>,
    /// Counts the successful opens of investigations and CLI results.
    generation: i32,
    result: Option<Box<Imported>>,
    pub(crate) offline: Option<Box<offline::Opened>>,
    pub(crate) preview: Option<Box<offline::Report>>,
}

impl Investigation {
    /// The record the journal kept. Studio cannot tell if a file holds it.
    #[must_use]
    pub fn restored(record: Record) -> Self {
        Self {
            unsaved: !record.is_empty(),
            record,
            ..Self::default()
        }
    }

    /// The CLI evidence in the panel, when a result is open.
    #[must_use]
    pub fn result(&self) -> Option<&Imported> {
        self.result.as_deref()
    }

    pub(crate) fn result_mut(&mut self) -> Option<&mut Imported> {
        self.result.as_deref_mut()
    }

    pub(crate) fn import(&mut self, result: Box<Imported>) {
        self.offline = None;
        self.preview = None;
        self.result = Some(result);
        self.generation = self.generation.wrapping_add(1);
        self.status = None;
    }

    pub(crate) fn import_offline(&mut self, opened: Box<offline::Opened>) {
        self.result = None;
        self.preview = None;
        self.offline = Some(opened);
        self.generation = self.generation.wrapping_add(1);
        self.status = None;
    }

    /// The exact snapshot on display, until export or cancellation.
    #[must_use]
    pub fn report_preview(&self) -> Option<&offline::Report> {
        self.preview.as_deref()
    }

    /// The notes and bookmarks.
    #[must_use]
    pub const fn record(&self) -> &Record {
        &self.record
    }

    /// A number that changes when Studio opens an investigation or CLI result.
    /// The window can reset the scroll position and load the bookmark notes.
    #[must_use]
    pub const fn generation(&self) -> i32 {
        self.generation
    }

    /// Whether opening another investigation would lose notes or bookmarks.
    #[must_use]
    pub const fn unsaved(&self) -> bool {
        self.unsaved
    }

    /// What the last action said, and whether it is a problem.
    #[must_use]
    pub fn status(&self) -> Option<(&str, bool)> {
        self.status
            .as_ref()
            .map(|(text, problem)| (text.as_str(), *problem))
    }

    pub(crate) fn say(&mut self, text: impl Into<String>, problem: bool) {
        self.status = Some((text.into(), problem));
    }

    fn edited(&mut self) {
        self.unsaved = true;
        self.status = None;
    }

    pub(crate) fn keep_pair(&mut self, pair: &SavedPair) {
        if let Some(saved) = &mut self.record.trace_pair
            && saved.id == pair.id
            && saved.streams == pair.streams
        {
            if saved.cursor == pair.cursor {
                return;
            }
            saved.cursor = pair.cursor;
        } else {
            self.record.trace_pair = Some(Box::new(pair.clone()));
        }
        self.edited();
    }

    pub(crate) fn remove_pair(&mut self) {
        if self.record.trace_pair.take().is_some() {
            self.edited();
        }
    }

    pub(crate) fn set_notes(&mut self, text: &str) {
        let notes = clean(text, MAX_NOTES, true);
        if notes != self.record.notes {
            self.record.notes = notes;
            self.edited();
        }
        if text.chars().count() > MAX_NOTES {
            self.say(
                format!("Studio keeps the first {MAX_NOTES} characters of the notes."),
                true,
            );
        }
    }

    pub(crate) fn add(&mut self, bookmark: Bookmark) {
        if self.record.bookmarks.len() >= MAX_BOOKMARKS {
            self.say(
                format!("An investigation keeps {MAX_BOOKMARKS} bookmarks. Remove one first."),
                true,
            );
            return;
        }
        self.record.bookmarks.push(bookmark);
        self.edited();
    }

    pub(crate) fn remove(&mut self, index: usize) {
        if index < self.record.bookmarks.len() {
            self.record.bookmarks.remove(index);
            self.edited();
        }
    }

    pub(crate) fn set_note(&mut self, index: usize, text: &str) {
        let note = clean(text, MAX_BOOKMARK_NOTE, false);
        if let Some(bookmark) = self.record.bookmarks.get_mut(index)
            && bookmark.note != note
        {
            bookmark.note = note;
            self.edited();
        }
    }

    /// An investigation file was opened: its record replaces this one.
    pub(crate) fn opened(&mut self, record: Record, status: String) {
        self.record = record;
        self.offline = None;
        self.preview = None;
        self.result = None;
        self.generation = self.generation.wrapping_add(1);
        self.unsaved = false;
        self.say(status, false);
    }

    /// An investigation file now holds the record.
    pub(crate) fn saved(&mut self, record: &Record) {
        // An edit made while the file was written is not in the file.
        self.unsaved = *record != self.record;
        self.say("Studio saved the investigation.", false);
    }
}
