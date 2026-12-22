// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The opt-in block query for the current coded frame.

use std::sync::Arc;
use studio_domain::analysis::AnalysisFailure;

use studio_domain::blocks::{
    BlockEvidence, BlockEvidenceKind, BlockQuery, BlockRecord, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
};
use studio_domain::protocol::Command;

use super::block_map::FrameMap;
use super::{Analysis, Asked, Document, Effect};

pub(crate) const TAB: i32 = 5;
/// Records in one page of the table. Each row has a height of its own, so the
/// table lays out one page and not the frame.
const PAGE_ROWS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Blocks {
    pending: Option<u64>,
    stopping: bool,
    map: Option<Arc<FrameMap>>,
    /// The first record of the page.
    first: usize,
    notice: Option<String>,
}

impl Blocks {
    pub(crate) const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) const fn stopping(&self) -> bool {
        self.stopping
    }

    /// Nothing was asked for since the frame changed.
    pub(super) const fn wanted(&self) -> bool {
        self.pending.is_none() && self.map.is_none() && self.notice.is_none()
    }

    pub(crate) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The records of the page and the index of the first one.
    pub(crate) fn rows(&self) -> (usize, Vec<&BlockRecord>) {
        let rows = self.map.as_ref().map_or_else(Vec::new, |map| {
            let table = map.table().iter().skip(self.first).take(PAGE_ROWS);
            table.map(|&at| &map.records()[at as usize]).collect()
        });
        (self.first, rows)
    }

    pub(super) fn page(&mut self, pages: i32) {
        let count = self.map.as_ref().map_or(0, |map| map.table().len());
        self.first = (self.first / PAGE_ROWS)
            .saturating_add_signed(pages as isize)
            .min(count.saturating_sub(1) / PAGE_ROWS)
            * PAGE_ROWS;
    }

    pub(super) fn accept(&mut self, request: u64, map: Arc<FrameMap>) {
        if self.pending == Some(request) {
            self.pending = None;
            self.stopping = false;
            self.map = Some(map);
        }
    }

    pub(super) fn fail(&mut self, request: u64, code: Option<AnalysisFailure>, message: &str) {
        if self.pending == Some(request) {
            self.pending = None;
            self.stopping = false;
            self.notice = Some(match code {
                Some(AnalysisFailure::Cancelled) => "Block inspection stopped.".to_owned(),
                Some(AnalysisFailure::Unsupported) => {
                    format!("Block evidence is unavailable. {message}")
                }
                _ => format!("Studio could not inspect the blocks. {message}"),
            });
        }
    }
}

impl Document {
    pub(super) fn accept_block_map(&mut self, id: u64, query: BlockQuery, map: Arc<FrameMap>) {
        if map.matches(query) {
            self.blocks.accept(id, map);
        } else {
            self.fail_block_query(id, query, None, "The engine sent invalid decoder evidence.");
        }
    }

    pub(super) fn accept_block_query(
        &mut self,
        id: u64,
        query: BlockQuery,
        evidence: Box<BlockEvidence>,
    ) {
        if evidence.matches(query) {
            self.stages.accept(id, evidence);
        } else {
            self.fail_block_query(id, query, None, "The engine sent invalid decoder evidence.");
        }
    }

    pub(super) fn fail_block_query(
        &mut self,
        id: u64,
        query: BlockQuery,
        code: Option<AnalysisFailure>,
        message: &str,
    ) {
        if matches!(
            query.kind,
            BlockEvidenceKind::Stages(_) | BlockEvidenceKind::Explain(..)
        ) {
            self.stages.fail(id, code, message);
        } else {
            self.blocks.fail(id, code, message);
        }
    }

    pub(crate) fn block_evidence(&self) -> Option<&Arc<BlockEvidence>> {
        let offset = self.coded_offset()?;
        let evidence = self.blocks.map.as_ref()?.evidence();
        Some(evidence).filter(|evidence| {
            evidence.query.coded_offset == offset
                && evidence.query.selection == self.layer_decode_selection()
        })
    }

    pub(crate) fn block_query_ready(&self) -> bool {
        !self.selection_pending()
            && self.coded_offset().is_some_and(|offset| {
                self.summary()
                    .and_then(|summary| summary.digest.as_deref())
                    .is_some_and(|digest| offset < digest.bytes)
            })
    }
}

impl Analysis {
    pub(super) fn request_blocks(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        if doc.evidence.tab != TAB
            || doc.layers.shown
            || !doc.block_query_ready()
            || doc.blocks.busy()
        {
            return;
        }
        let Some(coded_offset) = doc.coded_offset() else {
            return;
        };
        let query = BlockQuery {
            coded_offset,
            selection: doc.layer_decode_selection(),
            kind: BlockEvidenceKind::Structure,
            region: None,
            detail: None,
            max_events: MAX_BLOCK_RECORDS,
            max_bytes: MAX_BLOCK_BYTES,
        };
        let request = self.send(doc.id, Asked::Blocks(query), out, |document| {
            Command::AnalysisBlocks { document, query }
        });
        self.documents[at].blocks = Blocks {
            pending: Some(request),
            ..Blocks::default()
        };
    }

    pub(super) fn stop_blocks(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if let Some(blocks) = doc.blocks.pending
            && !doc.blocks.stopping
        {
            doc.blocks.stopping = true;
            let id = doc.id;
            self.send(id, Asked::Cancel, out, |document| {
                Command::AnalysisCancelBlocks { document, blocks }
            });
        }
    }

    pub(super) fn cancel_blocks(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.stop_blocks(at, out);
        if let Some(request) = self.documents[at].blocks.pending {
            self.stop_request(request);
        }
        self.documents[at].blocks = Blocks::default();
    }

    pub(super) fn clear_frame_evidence(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.cancel_stages(at, out);
        self.cancel_references(at, out);
        self.cancel_blocks(at, out);
    }
}
