// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Encoder Decisions inspector without a window: three lists of an
//! attached decision trace (frame codings, superblock searches of the
//! selected coding, block events of the selected superblock) and the
//! selection in each.
//!
//! [`Decisions`] is a state machine like [`crate::analysis::Analysis`]. User
//! [`Input`] and engine pages change it and return the reads for the inspect
//! process that attached the trace. Nothing here starts a process.
//!
//! Evidence rules:
//! - The lists show what the process checked when it attached the trace.
//!   A new check, or a check that fails, ends the inspector
//!   ([`Decisions::detach`]). An answer to an earlier read is dropped.
//! - Each list reads pages of at most [`MAX_TRACE_ROWS`] rows for the rows in
//!   view and the selection. It has the total that the engine counted. A filter selects rows of the event
//!   list. It does not change a row, a recorded outcome or a total of
//!   another list.
//! - A decoded block leads to a coding only through the byte range of the
//!   coding in the output, and to a node only through its exact identity.
//!   The output of the inspector and the open Analyze document must have
//!   the same SHA-256.

use std::collections::{BTreeMap, HashMap};

use studio_domain::analysis::SourceDigest;
use studio_domain::blocks::BlockId;
use studio_domain::protocol::{Command, Event};
use studio_domain::trace::TraceSummary;
use studio_domain::trace::query::{
    MAX_TRACE_ROWS, TraceCoding, TraceEventFilter, TraceEventRow, TraceLocation, TracePage,
    TraceQuery, TraceSuperblockRow,
};

use crate::queue::ItemId;

/// The rows that a list keeps before and after the rows in view.
const KEPT_ROWS: u64 = 4 * MAX_TRACE_ROWS as u64;

pub mod pair;
mod pair_text;
#[cfg(test)]
mod tests;
pub mod text;

/// Writes `explanation` to a new file at `path`, off the Slint thread.
/// Returns what the inspector says, and whether it is a problem. An existing
/// file is never replaced. With `staging`, the journal records its
/// temporary file first.
#[must_use]
pub fn export(
    path: &std::path::Path,
    explanation: &str,
    staging: Option<&crate::journal::Staging>,
) -> (String, bool) {
    match crate::publish::new_file(path, explanation.as_bytes(), staging) {
        Ok(saved) => (saved.say("Studio saved the explanation."), false),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (
            "A file already uses this name. Choose a new name.".into(),
            true,
        ),
        Err(error) => (format!("Cannot create the file. {error}"), true),
    }
}

/// One of the three lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    /// Frame codings in coding order.
    Codings,
    /// Superblock searches of the selected coding.
    Superblocks,
    /// Block events of the selected superblock.
    Events,
}

impl List {
    const ALL: [Self; 3] = [Self::Codings, Self::Superblocks, Self::Events];

    /// The list of a window index: 0, 1 or 2.
    #[must_use]
    pub const fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::Codings),
            1 => Some(Self::Superblocks),
            2 => Some(Self::Events),
            _ => None,
        }
    }
}

/// Something the user did in the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Select a counterpart in the other trace.
    StepMatch(i64),
    /// Change which side supplies the lists.
    SwapSide,
    /// Follow the recorded coding into Analyze.
    AnalyzeSide(studio_domain::trace::pair::Side),
    /// Select a completed encode from Jobs. The second choice starts verification.
    JobTrace(crate::queue::ItemId, bool),
    /// Open Compare with the verified streams.
    ComparePair,
    /// Open the inspector of the attached trace at its first coding.
    Open,
    /// Open the inspector for the currently shown Analyze document, attaching
    /// its recorded trace first when needed.
    OpenFromAnalyze,
    /// Close the inspector. The trace stays attached.
    Close,
    /// Show the decisions of the block that is selected in Analyze.
    ExplainBlock,
    /// Select the row at this position of a list.
    Select(List, i64),
    /// Move the selection of a list by this many rows.
    Move(List, i64),
    /// A list shows this many whole rows, from this position on.
    View(List, View),
    /// Show or hide one kind of event: `partition_trials`, `mode_trials`
    /// or `committed`.
    Kind(String, bool),
    /// Show only the events of the node of the selected event, or all.
    OnlyNode(bool),
    /// Select the bytes of the selected coding in Analyze.
    ShowBytes,
    /// Bookmark the selection in the investigation.
    Bookmark,
}

/// A read for the inspect process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    /// The request ID.
    pub request_id: u64,
    /// The read.
    pub command: Command,
}

/// The rows of a list that the window shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct View {
    /// The position of the first row in view.
    pub first: u64,
    /// The whole rows that fit. Zero until the window says.
    pub rows: u64,
}

impl View {
    /// The positions that the window draws of `total`: the rows in view, and
    /// a cut row at each edge.
    #[must_use]
    pub const fn drawn(self, total: u64) -> std::ops::Range<u64> {
        let drawn = if self.rows == 0 { 0 } else { self.rows + 2 };
        let end = self.first.saturating_add(drawn);
        self.first..if end < total { end } else { total }
    }
}

/// The rows of a list that were read, and the selection in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing<T> {
    /// The coding or superblock that the list belongs to.
    pub of: Option<u64>,
    /// The rows of the list, counted by the engine. `None` before the first page.
    pub total: Option<u64>,
    /// The rows around the view and the selection, by position.
    pub rows: BTreeMap<u64, T>,
    /// The position of the selected row.
    pub selected: Option<u64>,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            of: None,
            total: None,
            rows: BTreeMap::new(),
            selected: None,
        }
    }
}

impl<T> Listing<T> {
    /// The selected row, once read.
    #[must_use]
    pub fn current(&self) -> Option<&T> {
        self.rows.get(&self.selected?)
    }

    /// The rows of the page that holds the selection, with their positions.
    pub fn page(&self) -> impl Iterator<Item = (&u64, &T)> {
        let first = page_of(self.selected.unwrap_or(0));
        self.rows.range(first..first + u64::from(MAX_TRACE_ROWS))
    }

    /// Takes a page that was read. Lets go of rows far from `view` and from
    /// the selection.
    fn take(&mut self, first: u64, total: u64, rows: Vec<T>, view: View) {
        self.total = Some(total);
        self.rows.extend((first..).zip(rows));
        let near =
            view.first.saturating_sub(KEPT_ROWS)..view.first.saturating_add(view.rows + KEPT_ROWS);
        let selected = self.selected.map(page_of);
        self.rows.retain(|position, _| {
            near.contains(position) || selected.is_none_or(|page| page == page_of(*position))
        });
    }

    /// The page of the first row in `view` that was not read.
    fn missing(&self, view: View) -> Option<u64> {
        view.drawn(self.total?)
            .find(|position| !self.rows.contains_key(position))
            .map(page_of)
    }
}

/// The first position of the page that holds `position`.
const fn page_of(position: u64) -> u64 {
    position - position % MAX_TRACE_ROWS as u64
}

/// A place in the trace, as a bookmark keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// The coding, by its index in the frame table.
    pub coding: u64,
    /// The superblock, by its index in the superblock table.
    pub superblock: Option<u64>,
    /// The event, by its index in the event records, with its node.
    pub event: Option<(u64, BlockId)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Codings,
    Superblocks(u64),
    Events(u64),
    /// Rows that a list scrolled to. They change no selection.
    View(List),
    Locate,
}

impl Asked {
    /// The list that the answer has rows of.
    const fn list(self) -> Option<List> {
        match self {
            Self::Codings => Some(List::Codings),
            Self::Superblocks(_) => Some(List::Superblocks),
            Self::Events(_) => Some(List::Events),
            Self::View(list) => Some(list),
            Self::Locate => None,
        }
    }
}

/// The attached trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    /// The converted file whose trace it is.
    pub item: ItemId,
    /// What the engine read from the trace file when it attached it.
    pub summary: Box<TraceSummary>,
}

impl Attached {
    /// Whether `digest` is the digest of the output that the trace names.
    #[must_use]
    pub fn is_output(&self, digest: &SourceDigest) -> bool {
        self.summary.output.sha256 == digest.sha256 && self.summary.output.bytes == digest.bytes
    }
}

/// The inspector state.
#[derive(Debug, Default)]
pub struct Decisions {
    attached: Option<Attached>,
    paired: Option<Box<pair::Browser>>,
    open: bool,
    /// Frame codings.
    pub codings: Listing<TraceCoding>,
    /// Superblocks of the selected coding.
    pub superblocks: Listing<TraceSuperblockRow>,
    /// Admitted events of the selected superblock.
    pub events: Listing<TraceEventRow>,
    /// What the window shows of each list.
    views: [View; 3],
    filter: TraceEventFilter,
    /// What the trace has for the decoded block that the user came from.
    located: Option<TraceLocation>,
    /// A decoded block (or inspector open) waiting for the trace check to attach,
    /// with the digest of the document that showed it.
    waiting: Option<(Option<(u64, BlockId)>, SourceDigest)>,
    /// Where to go when the pages arrive.
    target: Option<Place>,
    notice: Option<(String, bool)>,
    pending: HashMap<u64, Asked>,
    next_request: u64,
}

impl Decisions {
    pub(crate) fn set_pair_configuration(&mut self, configuration: Vec<text::Fact>) {
        if let Some(pair) = &mut self.paired {
            pair.configuration = configuration;
        }
    }

    pub(crate) fn checking_pair(&mut self) {
        self.detach();
        self.open = true;
        self.next_request = self.next_request.max(1);
        self.say("Studio checks both traces, outputs and sources…", false);
    }

    /// The attached trace, when there is one.
    #[must_use]
    pub const fn attached(&self) -> Option<&Attached> {
        self.attached.as_ref()
    }

    /// Whether the window shows the inspector.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the inspector waits for the check of a trace.
    #[must_use]
    pub const fn waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// The event filter.
    #[must_use]
    pub const fn filter(&self) -> &TraceEventFilter {
        &self.filter
    }

    /// What the trace has for the decoded block that the user came from.
    #[must_use]
    pub const fn located(&self) -> Option<&TraceLocation> {
        self.located.as_ref()
    }

    /// What the last action said, and whether it is a problem.
    #[must_use]
    pub fn notice(&self) -> Option<(&str, bool)> {
        self.notice
            .as_ref()
            .map(|(text, bad)| (text.as_str(), *bad))
    }

    pub(crate) fn say(&mut self, text: impl Into<String>, problem: bool) {
        self.notice = Some((text.into(), problem));
    }

    /// Whether a read waits for its answer.
    #[must_use]
    pub fn busy(&self) -> bool {
        !self.pending.is_empty() || self.paired.as_ref().is_some_and(|p| p.reading())
    }

    /// The selected coding, superblock and event.
    #[must_use]
    pub fn place(&self) -> Option<Place> {
        let coding = self.codings.current()?;
        let superblock = self
            .superblocks
            .current()
            .filter(|_| self.superblocks.of == Some(coding.index))
            .map(|sb| sb.index);
        Some(Place {
            coding: coding.index,
            superblock,
            event: self
                .events
                .current()
                .filter(|_| superblock.is_some() && self.events.of == superblock)
                .and_then(|row| Some((row.index, row.event.block()?))),
        })
    }

    /// A process attached the trace of `item`. The lists start again. A
    /// decoded block that waited for the check is explained now.
    pub fn attach(&mut self, item: ItemId, summary: Box<TraceSummary>) -> Vec<Effect> {
        let waiting = self.waiting.take();
        *self = Self {
            attached: Some(Attached { item, summary }),
            next_request: self.next_request,
            views: self.views,
            open: waiting.is_some() && self.open,
            ..Self::default()
        };
        match waiting {
            // The output may have changed after Analyze read it.
            Some((_, digest)) if !self.attached.as_ref().is_some_and(|a| a.is_output(&digest)) => {
                self.say(
                    "The trace attached, but its output is not the file that Analyze read. Read \
                     the output in Analyze again, then select the block.",
                    true,
                );
                Vec::new()
            }
            Some((Some((offset, block)), _)) => self.explain(offset, block),
            Some((None, _)) if self.open => self.input(Input::Open),
            Some((None, _)) | None => Vec::new(),
        }
    }

    /// The trace is no longer attached: a new check started, or the
    /// process ended. Every answer after this is dropped.
    pub fn detach(&mut self) {
        *self = Self {
            next_request: self.next_request,
            views: self.views,
            ..Self::default()
        };
    }

    /// The trace is not attached: the check that a decoded block waited for
    /// refused it, or its process ended. An open inspector stays open to
    /// say why.
    pub fn refused(&mut self, why: String) {
        let open = self.open;
        self.detach();
        self.open = open;
        self.say(why, true);
    }

    /// Waits for the check of a trace, then explains the decoded block
    /// `block` of the frame at `coded_offset`.
    /// `digest` is the digest of the document that shows the block.
    pub fn wait(&mut self, coded_offset: u64, block: BlockId, digest: SourceDigest) {
        self.open = true;
        self.notice = None;
        self.waiting = Some((Some((coded_offset, block)), digest));
    }

    /// Waits for the check of a trace, then opens the inspector for `digest`.
    pub fn wait_open(&mut self, digest: SourceDigest) {
        self.open = true;
        self.notice = None;
        self.waiting = Some((None, digest));
    }

    /// What the window shows of `list`.
    #[must_use]
    pub const fn view(&self, list: List) -> View {
        self.views[list as usize]
    }

    fn ask(&mut self, asked: Asked, query: TraceQuery) -> Effect {
        // Only the newest read of a list counts.
        self.pending.retain(|_, earlier| *earlier != asked);
        self.next_request += 1;
        self.pending.insert(self.next_request, asked);
        let target = self.target.filter(|_| !matches!(asked, Asked::View(_)));
        let command = self.paired.as_ref().map_or_else(
            || Command::TraceRead { query },
            |browser| browser.browse(query, target),
        );
        Effect {
            request_id: self.next_request,
            command,
        }
    }

    fn read_codings(&mut self, first: u64) -> Effect {
        self.ask(
            Asked::Codings,
            TraceQuery::Codings {
                first,
                count: MAX_TRACE_ROWS,
            },
        )
    }

    fn read_superblocks(&mut self, coding: u64, first: u64) -> Effect {
        self.superblocks.of = Some(coding);
        self.ask(
            Asked::Superblocks(coding),
            TraceQuery::Superblocks {
                coding,
                first,
                count: MAX_TRACE_ROWS,
            },
        )
    }

    fn read_events(&mut self, superblock: u64, first: u64) -> Effect {
        self.events.of = Some(superblock);
        self.ask(
            Asked::Events(superblock),
            TraceQuery::Events {
                superblock,
                filter: self.filter,
                first,
                count: MAX_TRACE_ROWS,
            },
        )
    }

    /// The page of the first row in view of `list` that is not read.
    fn missing(&self, list: List) -> Option<u64> {
        let view = self.view(list);
        match list {
            List::Codings => self.codings.missing(view),
            List::Superblocks => self.superblocks.missing(view),
            List::Events => self.events.missing(view),
        }
    }

    /// Reads the first rows in view of `list` that are not read. One read of
    /// a list runs at a time.
    fn fill(&mut self, list: List) -> Option<Effect> {
        let count = MAX_TRACE_ROWS;
        if self
            .pending
            .values()
            .any(|asked| asked.list() == Some(list))
        {
            return None;
        }
        let first = self.missing(list)?;
        let query = match list {
            List::Codings => TraceQuery::Codings { first, count },
            List::Superblocks => TraceQuery::Superblocks {
                coding: self.superblocks.of?,
                first,
                count,
            },
            List::Events => TraceQuery::Events {
                superblock: self.events.of?,
                filter: self.filter,
                first,
                count,
            },
        };
        Some(self.ask(Asked::View(list), query))
    }

    /// Forgets `list` and its reads.
    fn forget(&mut self, list: List) {
        self.pending.retain(|_, asked| asked.list() != Some(list));
        match list {
            List::Codings => self.codings = Listing::default(),
            List::Superblocks => self.superblocks = Listing::default(),
            List::Events => self.events = Listing::default(),
        }
    }

    fn forget_all(&mut self) {
        for list in List::ALL {
            self.forget(list);
        }
    }

    /// Opens the inspector at `place`, or at the first coding.
    fn go(&mut self, place: Option<Place>) -> Vec<Effect> {
        self.open = true;
        self.target = place;
        self.forget_all();
        let first = place.map_or(0, |place| page_of(place.coding));
        vec![self.read_codings(first)]
    }

    /// Opens the inspector at a bookmarked place.
    pub fn go_to(&mut self, place: Place) -> Vec<Effect> {
        if self.attached.is_none() {
            return Vec::new();
        }
        self.located = None;
        self.notice = None;
        self.filter = TraceEventFilter {
            block: place.event.map(|(_, block)| block),
            ..TraceEventFilter::default()
        };
        self.go(Some(place))
    }

    /// Asks what the trace has for the decoded block `block` of the frame
    /// at `coded_offset` of the output.
    pub fn explain(&mut self, coded_offset: u64, block: BlockId) -> Vec<Effect> {
        if self.attached.is_none() {
            return Vec::new();
        }
        self.open = true;
        self.notice = None;
        self.located = None;
        self.target = None;
        vec![self.ask(
            Asked::Locate,
            TraceQuery::Locate {
                coded_offset,
                block,
            },
        )]
    }

    /// Applies a user input. [`Input::ExplainBlock`], [`Input::ShowBytes`]
    /// and [`Input::Bookmark`] need the session: they change nothing here.
    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        if let Input::View(list, view) = input {
            self.views[list as usize] = view;
            return self.fill(list).into_iter().collect();
        }
        if self.paired.is_some() {
            self.notice = None;
        }
        match input {
            Input::StepMatch(step) => return self.step_match(step),
            Input::SwapSide => {
                if let Some(pair) = &self.paired {
                    use studio_domain::trace::pair::Side;
                    let side = if pair.cursor.side == Side::A {
                        Side::B
                    } else {
                        Side::A
                    };
                    let configuration = pair.configuration.clone();
                    let effects = self.open_pair(
                        pair.summary.clone(),
                        pair::Cursor {
                            side,
                            ..pair::Cursor::default()
                        },
                    );
                    self.set_pair_configuration(configuration);
                    return effects;
                }
            }
            _ => {}
        }
        let effects = self.navigate(input);
        self.compare_selection(effects)
    }

    fn navigate(&mut self, input: Input) -> Vec<Effect> {
        if input == Input::Close {
            self.open = false;
            return Vec::new();
        }
        if self.attached.is_none() && self.paired.is_none() {
            return Vec::new();
        }
        match input {
            Input::Open => {
                self.located = None;
                self.notice = None;
                self.filter = TraceEventFilter::default();
                self.go(None)
            }
            Input::Select(list, position) => self.select(list, position),
            Input::Move(list, step) => {
                let from = match list {
                    List::Codings => self.codings.selected,
                    List::Superblocks => self.superblocks.selected,
                    List::Events => self.events.selected,
                };
                let to = from.map_or(0, |from| {
                    i64::try_from(from).unwrap_or(i64::MAX).saturating_add(step)
                });
                self.select(list, to)
            }
            Input::Kind(id, on) => {
                match id.as_str() {
                    "partition_trials" => self.filter.partition_trials = on,
                    "mode_trials" => self.filter.mode_trials = on,
                    "committed" => self.filter.committed = on,
                    _ => return Vec::new(),
                }
                self.refilter()
            }
            Input::OnlyNode(on) => {
                let node = self
                    .events
                    .current()
                    .and_then(|row| row.event.block())
                    .or(self.filter.block)
                    .or(self.located.map(|location| location.block));
                self.filter.block = if on { node } else { None };
                self.refilter()
            }
            Input::JobTrace(_, _)
            | Input::View(..)
            | Input::StepMatch(_)
            | Input::SwapSide
            | Input::AnalyzeSide(_)
            | Input::ComparePair
            | Input::Close
            | Input::OpenFromAnalyze
            | Input::ExplainBlock
            | Input::ShowBytes
            | Input::Bookmark => Vec::new(),
        }
    }

    /// Reads the event list again with the new filter, from its first row.
    fn refilter(&mut self) -> Vec<Effect> {
        let Some(superblock) = self.superblocks.current().map(|sb| sb.index) else {
            return Vec::new();
        };
        if self.paired.is_some() {
            self.target = self
                .place()
                .filter(|place| place.event.is_some())
                .or(self.target);
        }
        self.forget(List::Events);
        vec![self.read_events(superblock, 0)]
    }

    fn select(&mut self, list: List, position: i64) -> Vec<Effect> {
        let total = match list {
            List::Codings => self.codings.total,
            List::Superblocks => self.superblocks.total,
            List::Events => self.events.total,
        };
        let Some(end) = total.and_then(|total| total.checked_sub(1)) else {
            return Vec::new();
        };
        let position = u64::try_from(position.max(0)).unwrap_or(0).min(end);
        self.target = None;
        // A key can move back to the rows read before the worker replies.
        self.pending
            .retain(|_, asked| asked.list() != Some(list) || *asked == Asked::View(list));
        let read = match list {
            List::Codings => {
                self.codings.selected = Some(position);
                self.codings.current().is_some()
            }
            List::Superblocks => {
                self.superblocks.selected = Some(position);
                self.superblocks.current().is_some()
            }
            List::Events => {
                self.events.selected = Some(position);
                self.events.current().is_some()
            }
        };
        if read {
            return self.selected_changed(list);
        }
        let first = page_of(position);
        let effect = match list {
            List::Codings => Some(self.read_codings(first)),
            List::Superblocks => self
                .codings
                .current()
                .map(|coding| coding.index)
                .map(|coding| self.read_superblocks(coding, first)),
            List::Events => self
                .superblocks
                .current()
                .map(|superblock| superblock.index)
                .map(|superblock| self.read_events(superblock, first)),
        };
        effect.into_iter().collect()
    }

    /// The selected row of `list` is read: read the list below it.
    fn selected_changed(&mut self, list: List) -> Vec<Effect> {
        match list {
            List::Codings => {
                let Some(coding) = self.codings.current().copied() else {
                    return Vec::new();
                };
                if self.superblocks.of == Some(coding.index) {
                    return Vec::new();
                }
                self.forget(List::Superblocks);
                self.forget(List::Events);
                let first = self
                    .target
                    .and_then(|place| place.superblock)
                    .and_then(|sb| sb.checked_sub(coding.first_superblock))
                    .map_or(0, page_of);
                vec![self.read_superblocks(coding.index, first)]
            }
            List::Superblocks => {
                let Some(superblock) = self.superblocks.current().map(|sb| sb.index) else {
                    return Vec::new();
                };
                if self.events.of == Some(superblock) {
                    return Vec::new();
                }
                self.forget(List::Events);
                vec![self.read_events(superblock, 0)]
            }
            List::Events => Vec::new(),
        }
    }

    /// Takes an answer of the process. Returns whether it changed the state.
    pub fn event(&mut self, request: u64, event: Event) -> (bool, Vec<Effect>) {
        if let Some(result) = self.pair_answer(request, &event) {
            return result;
        }
        let Some(asked) = self.pending.remove(&request) else {
            return (false, Vec::new());
        };
        let page = match event {
            Event::TracePage { page } => *page,
            Event::Error { message, .. } => {
                if self.paired.is_some() {
                    self.refused(message);
                } else {
                    self.say(format!("Studio cannot read the trace. {message}"), true);
                }
                return (true, Vec::new());
            }
            _ => return (false, Vec::new()),
        };
        if let Asked::View(list) = asked {
            return (true, self.take_view(list, page));
        }
        let out = match (asked, page) {
            (
                Asked::Codings,
                TracePage::Codings {
                    first, total, rows, ..
                },
            ) => {
                self.codings
                    .take(first, total, rows, self.views[List::Codings as usize]);
                let wanted = self.target.map(|place| place.coding);
                if let Some(wanted) = wanted {
                    self.codings.selected = Some(wanted);
                    if self.codings.current().is_none() {
                        if self.paired.is_some() {
                            self.refused("The saved coding is outside the trace.".into());
                            return (true, Vec::new());
                        }
                        self.target = None;
                        self.say("The trace has no coding at the bookmarked place.", true);
                    }
                } else if self.codings.selected.is_none() && total > 0 {
                    self.codings.selected = Some(first);
                }
                self.selected_changed(List::Codings)
            }
            (
                Asked::Superblocks(coding),
                TracePage::Superblocks {
                    first, total, rows, ..
                },
            ) if self.superblocks.of == Some(coding) => {
                let start = self.codings.current().map_or(0, |c| c.first_superblock);
                self.superblocks
                    .take(first, total, rows, self.views[List::Superblocks as usize]);
                match self.target.and_then(|place| place.superblock) {
                    Some(wanted) => {
                        self.superblocks.selected = wanted.checked_sub(start);
                        if self.superblocks.current().is_none() {
                            if self.paired.is_some() {
                                self.refused(
                                    "The saved superblock belongs to another coding.".into(),
                                );
                                return (true, Vec::new());
                            }
                            self.target = None;
                            self.superblocks.selected = None;
                            self.say("The trace has no superblock at the bookmarked place.", true);
                        }
                    }
                    None if self.superblocks.selected.is_none() && total > 0 => {
                        self.superblocks.selected = Some(first);
                    }
                    None => {}
                }
                self.selected_changed(List::Superblocks)
            }
            (
                Asked::Events(superblock),
                TracePage::Events {
                    first, total, rows, ..
                },
            ) if self.events.of == Some(superblock) => {
                self.events
                    .take(first, total, rows, self.views[List::Events as usize]);
                self.restore_event(first, total);
                Vec::new()
            }
            (Asked::Locate, TracePage::Located(location)) => self.located_answer(&location),
            _ => Vec::new(),
        };
        let mut out = self.compare_selection(out);
        for list in List::ALL {
            out.extend(self.fill(list));
        }
        (true, out)
    }

    /// Takes rows that `list` scrolled to, and reads the next ones in view.
    fn take_view(&mut self, list: List, page: TracePage) -> Vec<Effect> {
        let view = self.view(list);
        let read = match page {
            TracePage::Codings { first, total, rows } => {
                self.codings.take(first, total, rows, view);
                first
            }
            TracePage::Superblocks {
                first, total, rows, ..
            } => {
                self.superblocks.take(first, total, rows, view);
                first
            }
            TracePage::Events {
                first, total, rows, ..
            } => {
                self.events.take(first, total, rows, view);
                first
            }
            TracePage::Located(_) => return Vec::new(),
        };
        // A page that is short of rows would be read again without end.
        if self.missing(list) == Some(read) {
            self.say("The trace did not give all rows of this list.", true);
            return Vec::new();
        }
        self.fill(list).into_iter().collect()
    }

    fn restore_event(&mut self, first: u64, total: u64) {
        let requested = self.target.take();
        let wanted = requested
            .and_then(|place| place.event)
            .map(|(index, _)| index);
        if let Some(wanted) = wanted {
            let position = self
                .events
                .rows
                .iter()
                .find_map(|(position, row)| (row.index == wanted).then_some(*position));
            self.events.selected = position;
            if self.paired.is_some() && position.is_some() && self.place() != requested {
                self.refused("The saved event belongs to another block.".into());
            } else if position.is_none() && self.paired.is_some() {
                self.say(
                    "The filter hides the selected event. Change the filter or select another row.",
                    false,
                );
                self.target = requested;
            } else if position.is_none() {
                self.say(
                    "The event of this place is not in the first rows of the list. \
                             Move through the list to find it.",
                    true,
                );
            }
        } else if self.events.selected.is_none() && total > 0 {
            self.events.selected = Some(first);
        }
    }

    fn located_answer(&mut self, location: &TraceLocation) -> Vec<Effect> {
        self.located = Some(*location);
        let Some(coding) = location.coding else {
            self.forget_all();
            return vec![self.read_codings(0)];
        };
        // Only a traced superblock can hold events of the node.
        self.filter = TraceEventFilter {
            block: location.superblock.map(|_| location.block),
            ..TraceEventFilter::default()
        };
        // The committed node is selected once, when its list first arrives.
        let place = Place {
            coding: coding.index,
            superblock: location.superblock.map(|sb| sb.index),
            event: location.committed.map(|index| (index, location.block)),
        };
        self.go(Some(place))
    }
}
