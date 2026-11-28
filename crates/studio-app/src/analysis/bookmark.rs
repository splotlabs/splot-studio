// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The place of a selection, as a bookmark keeps it, and the way back to it.
//!
//! A place names a byte of a file by content, not by path: the SHA-256 of
//! the whole file and the first byte of the selected element. A byte offset
//! does not depend on the parser, so a place stays valid across codec
//! revisions. A block or transform selection is not kept. Its place is the
//! element and the output picture that hold it.

use studio_domain::analysis::{Row, SourceDigest};
use studio_domain::timeline::TimelineTarget;

use super::document::whole_digest;
use super::{Analysis, Document, Effect, Input, extent};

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
        match output {
            Some(index) if indexed => {
                let target = TimelineTarget::Output { index };
                self.timeline_input(at, &Input::TimelineSelect(target), &mut out);
            }
            _ => {
                self.cancel_timeline_location(at);
                self.select_byte_at(at, offset, &mut out);
                if let Some(index) = output {
                    self.documents[at].notice = Some(format!(
                        "The bookmark names output {index}. Studio selected its element. \
                         Build the timeline to show the picture."
                    ));
                }
            }
        }
        out
    }
}
