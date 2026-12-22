// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Explicit and bounded entropy replay for the selected decoder region.

use std::collections::HashMap;
use std::sync::Arc;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoverage, BlockEvidenceKind, BlockFrame, BlockQuery, EntropyBoundary, EntropyCoding,
    EntropyEvidence, EntropyScope, EntropySymbol, MAX_ENTROPY_BYTES, MAX_ENTROPY_EVENTS,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::{Command, Event};

use super::{Analysis, Asked, Effect, block_overlay::Key, fail_or_notice};

mod capture;
pub use capture::EntropyCapture;
pub(crate) use capture::{OVERHEAD, cost_text};
mod file;
use file::Pending;
pub use file::{EntropyFile, EntropyReply};

pub(crate) const TAB: i32 = 7;

pub(crate) const fn coding_name(kind: EntropyCoding) -> &'static str {
    match kind {
        EntropyCoding::Cdf => "CDF-coded",
        EntropyCoding::Bypass => "Bypass",
        EntropyCoding::Unary => "Unary",
    }
}

/// Operation text of one symbol. The table shows it and the search matches it.
pub(crate) fn operation(symbol: &EntropySymbol) -> &str {
    symbol
        .syntax
        .as_deref()
        .unwrap_or_else(|| coding_name(symbol.coding))
}

/// An action in the entropy inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntropyInput {
    /// Capture the selected block or transform from its first symbol.
    Read,
    /// Capture the shown scope from the end of the shown symbols.
    ReadNext,
    /// Capture the selected transform's parent block.
    ReadBlock,
    /// Read the exact transform that owns the selected symbol.
    ReadTransform,
    /// Stop the active replay and retain any partial results.
    Stop,
    /// Save this page as a path-free entropy trace.
    SaveTrace,
    /// Compare a trace file with this page.
    CompareTrace,
    /// Stop checking the selected trace and its source.
    CancelTrace,
    /// Return to the first differing operation.
    ShowDifference,
    /// Search the captured symbols.
    Search(String),
    /// Filter by coding operation.
    Kind(i32),
    /// Select a listed symbol.
    Pick(i32),
    /// Move relative to the selected symbol.
    Move(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) document: u64,
    pub(crate) frame: BlockFrame,
    policy: LayerDecodeSelection,
    pub(crate) scope: EntropyScope,
}

#[derive(Debug, Default)]
pub(crate) struct Entropy {
    selection: Option<Selection>,
    pending: Option<u64>,
    boundary: Option<EntropyBoundary>,
    pub(crate) stopping: bool,
    pub(crate) capture: Option<Arc<EntropyCapture>>,
    /// The symbols that match the filters. A new filter makes a new list.
    pub(crate) rows: Arc<[u32]>,
    pub(crate) scope: Option<EntropyScope>,
    pub(crate) notice: Option<String>,
    pub(crate) search: String,
    pub(crate) kind: i32,
    pub(crate) selected: usize,
    /// Counts the changes after which the list must show the selected row.
    pub(crate) reveal: i32,
    file: Option<Pending>,
    pub(crate) file_notice: String,
    pub(crate) comparison: String,
    pub(crate) difference: Option<usize>,
}

impl Entropy {
    pub(crate) const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Lists the symbols that match the filters and selects the first.
    fn filter(&mut self) {
        let query = self.search.trim().to_ascii_lowercase();
        // A name repeats many times. Only a number can match an ordinal or value.
        let mut names = HashMap::new();
        let number = query.bytes().all(|byte| byte.is_ascii_digit());
        let symbols = self.capture.as_deref().map_or(&[][..], |c| c.symbols());
        self.rows = (0_u32..)
            .zip(symbols)
            .filter(|(_, symbol)| {
                let kind = match symbol.coding {
                    EntropyCoding::Cdf => 1,
                    EntropyCoding::Bypass => 2,
                    EntropyCoding::Unary => 3,
                };
                let name = operation(symbol);
                (self.kind == 0 || kind == self.kind)
                    && (query.is_empty()
                        || *names
                            .entry(name)
                            .or_insert_with(|| name.to_ascii_lowercase().contains(&query))
                        || (number
                            && (symbol.ordinal.to_string().contains(&query)
                                || symbol.value.to_string().contains(&query))))
            })
            .map(|(index, _)| index)
            .collect();
        self.select(0);
    }

    fn select(&mut self, row: usize) {
        self.selected = row;
        self.reveal = self.reveal.wrapping_add(1);
    }

    pub(crate) fn selected_symbol(&self) -> Option<&EntropySymbol> {
        let index = *self.rows.get(self.selected)? as usize;
        self.capture.as_deref()?.symbols().get(index)
    }

    /// Replaces the capture. The list goes back to its first row.
    fn replace(&mut self, next: Self) {
        let reveal = self.reveal;
        *self = next;
        self.reveal = reveal;
        self.select(0);
    }

    /// Returns the start of the part after the shown symbols, if the scope continues.
    pub(crate) fn next_start(&self) -> Option<u64> {
        let capture = self.capture.as_deref()?;
        let page = capture.page()?;
        let next = page.symbols.last()?.end_ordinal()?;
        (capture.evidence().coverage != BlockCoverage::Complete && next < page.end_ordinal)
            .then_some(next)
    }

    pub(super) fn fail(&mut self, request: u64, message: String) {
        if self.pending == Some(request) {
            self.pending = None;
            self.stopping = false;
            self.notice = Some(message);
        }
    }
}

impl Analysis {
    pub(crate) fn entropy_selection(&self) -> Option<Selection> {
        let doc = self.shown()?;
        if doc.evidence.tab != TAB || doc.layers.shown || doc.selection_pending() {
            return None;
        }
        if self.overlay.picture?.document != doc.id() {
            return None;
        }
        let selected = self.overlay.selected?;
        self.overlay.selected_record()?;
        let scope = match selected.key {
            Key::Coding(block) => EntropyScope::Block(block),
            Key::Transform(transform) => EntropyScope::Transform(transform),
            Key::Partition(_) => return None,
        };
        Some(Selection {
            document: doc.id(),
            frame: selected.frame,
            policy: selected.policy,
            scope,
        })
    }

    pub(crate) fn entropy_for(&self, selection: Selection) -> Option<&Entropy> {
        (self.entropy.selection == Some(selection)).then_some(&self.entropy)
    }

    pub(crate) fn sync_entropy(&mut self, out: &mut Vec<Effect>) {
        if self.entropy.selection == self.entropy_selection() {
            return;
        }
        self.stop_entropy(out);
        if let Some(request) = self.entropy.pending {
            self.stop_request(request);
        }
        self.entropy.replace(Entropy::default());
    }

    /// Reads the selected block or transform once. Without a selection it
    /// reads the block in the middle of the view.
    pub(super) fn load_entropy(&mut self, out: &mut Vec<Effect>) {
        if self.entropy_selection().is_none() {
            self.select_middle_block();
        }
        if self
            .entropy_selection()
            .is_some_and(|selection| self.entropy_for(selection).is_none())
        {
            self.entropy_input(EntropyInput::Read, out);
        }
    }

    fn stop_entropy(&mut self, out: &mut Vec<Effect>) {
        if let (Some(selection), Some(blocks)) = (self.entropy.selection, self.entropy.pending)
            && !self.entropy.stopping
        {
            self.entropy.stopping = true;
            self.send(selection.document, Asked::Cancel, out, |document| {
                Command::AnalysisCancelBlocks { document, blocks }
            });
        }
    }

    pub(super) fn entropy_input(&mut self, input: EntropyInput, out: &mut Vec<Effect>) {
        self.sync_entropy(out);
        let Some(selection) = self.entropy_selection() else {
            return;
        };
        let (scope, start) = match input {
            EntropyInput::Read => (selection.scope, 0),
            EntropyInput::ReadNext => {
                let (Some(scope), Some(start)) = (self.entropy.scope, self.entropy.next_start())
                else {
                    return;
                };
                (scope, start)
            }
            EntropyInput::ReadBlock => (EntropyScope::Block(selection.scope.block()), 0),
            EntropyInput::ReadTransform => {
                let Some(id) = self
                    .entropy
                    .selected_symbol()
                    .and_then(|symbol| symbol.transform)
                else {
                    return;
                };
                (EntropyScope::Transform(id), 0)
            }

            EntropyInput::Stop => return self.stop_entropy(out),
            EntropyInput::SaveTrace | EntropyInput::CompareTrace => {
                self.begin_trace(input == EntropyInput::SaveTrace);
                return;
            }
            EntropyInput::CancelTrace => {
                self.entropy.cancel_trace();
                return;
            }
            EntropyInput::ShowDifference => {
                self.entropy.show_difference();
                return;
            }
            EntropyInput::Search(mut query) => {
                if query.len() > 96 {
                    query.truncate(query.floor_char_boundary(96));
                }
                self.entropy.search = query;
                self.entropy.filter();
                return;
            }
            EntropyInput::Kind(kind) => {
                self.entropy.kind = kind.clamp(0, 3);
                self.entropy.filter();
                return;
            }
            EntropyInput::Pick(index) => {
                if let Ok(index) = usize::try_from(index)
                    && index < self.entropy.rows.len()
                {
                    self.entropy.selected = index;
                }
                return;
            }
            EntropyInput::Move(distance) => {
                let row = self
                    .entropy
                    .selected
                    .saturating_add_signed(distance as isize)
                    .min(self.entropy.rows.len().saturating_sub(1));
                self.entropy.select(row);
                return;
            }
        };
        if self.entropy.busy() || self.entropy.file.is_some() {
            return;
        }
        let query = BlockQuery {
            coded_offset: selection.frame.coded_offset,
            selection: selection.policy,
            kind: BlockEvidenceKind::Entropy { scope, start },
            region: None,
            detail: None,
            max_events: MAX_ENTROPY_EVENTS,
            max_bytes: MAX_ENTROPY_BYTES,
        };
        let request = self.send(selection.document, Asked::Entropy(query), out, |document| {
            Command::AnalysisBlocks { document, query }
        });
        let boundary = if start == 0 {
            None
        } else {
            self.entropy
                .capture
                .as_ref()
                .and_then(|previous| previous.page())
                .and_then(EntropyEvidence::boundary)
        };
        self.entropy.replace(Entropy {
            selection: Some(selection),
            pending: Some(request),
            boundary,
            scope: Some(scope),
            ..Entropy::default()
        });
    }

    pub(super) fn entropy_event(
        &mut self,
        at: usize,
        request: u64,
        event: Event,
        out: &mut Vec<Effect>,
    ) {
        match event {
            Event::AnalysisFailed { code, message, .. } => {
                if matches!(
                    code,
                    AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument
                ) {
                    fail_or_notice(&mut self.documents[at], Some(code), &message);
                }
                self.fail_entropy(request, Some(code), &message);
            }
            Event::Error { message, .. } => self.fail_entropy(request, None, &message),
            _ => self.broken(at, "an unexpected entropy capture reply", out),
        }
    }

    pub(super) fn accept_entropy(
        &mut self,
        request: u64,
        query: BlockQuery,
        capture: Arc<EntropyCapture>,
    ) {
        if self.entropy.pending != Some(request)
            || self.entropy.selection != self.entropy_selection()
        {
            return;
        }
        let evidence = capture.evidence();
        if capture.matches(query)
            && self
                .entropy
                .boundary
                .as_ref()
                .is_none_or(|boundary| match capture.page() {
                    Some(page) if !page.symbols.is_empty() => boundary.accepts(page),
                    _ => evidence.coverage != BlockCoverage::Complete,
                })
            && evidence.frame.is_none_or(|frame| {
                self.entropy
                    .selection
                    .is_some_and(|selection| frame == selection.frame)
            })
        {
            self.entropy.pending = None;
            self.entropy.stopping = false;
            self.entropy.capture = Some(capture);
            self.entropy.filter();
        } else {
            self.entropy.fail(
                request,
                "The entropy scope or decoder state changed. Read the selection again.".to_owned(),
            );
        }
    }

    fn fail_entropy(&mut self, request: u64, code: Option<AnalysisFailure>, message: &str) {
        let message = if code == Some(AnalysisFailure::Cancelled) {
            "Entropy capture stopped.".to_owned()
        } else {
            format!("Studio could not read the entropy symbols. {message}")
        };
        self.entropy.fail(request, message);
    }
}
