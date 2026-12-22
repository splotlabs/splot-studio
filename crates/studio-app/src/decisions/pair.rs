// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The same decision lists drive single inspection and A/B inspection.
//! A saved cursor is a request to read the records again.

use super::{
    Asked, Command, Decisions, Effect, Event, Place, TraceCoding, TraceEventFilter, TracePage,
    TraceQuery,
};
use serde::{Deserialize, Serialize};
use studio_domain::trace::pair::{MAX_MATCHES, MatchPage, PairQuery, PairSummary, Read, Side};

/// A position in a pair of capture digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    /// The trace whose lists are visible.
    pub side: Side,
    /// Original table and event indices.
    pub place: Place,
    /// Visibility of trials and final nodes.
    pub filter: TraceEventFilter,
    /// The selected match in the other capture.
    pub rank: u64,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            side: Side::A,
            place: Place {
                coding: 0,
                superblock: None,
                event: None,
            },
            filter: TraceEventFilter::default(),
            rank: 0,
        }
    }
}

impl Cursor {
    pub(crate) fn valid(self) -> bool {
        let limit = u64::from(studio_domain::trace::MAX_TRACE_EVENTS);
        self.rank < limit
            && self.place.coding < limit
            && self.place.superblock.is_none_or(|sb| sb < limit)
            && self.place.event.is_none_or(|(index, block)| {
                self.place.superblock.is_some() && index < limit && block.coded.is_valid()
            })
            && self.filter.block.is_none_or(|block| block.coded.is_valid())
    }
}

/// One bounded history for a particular display frame.
#[derive(Debug)]
pub struct Attempts {
    /// All attempts in this trace for this frame.
    pub total: u64,
    /// The first page in coding order.
    pub rows: Vec<TraceCoding>,
}

/// Evidence from one verified pair. New navigation discards the old results.
#[derive(Debug)]
pub struct Browser {
    /// The identity checked by the worker.
    pub summary: Box<PairSummary>,
    /// Original selection and filter.
    pub cursor: Cursor,
    /// The selected comparison, if its read completed.
    pub page: Option<Box<MatchPage>>,
    /// First attempts in A, B order.
    pub history: [Option<Attempts>; 2],
    pub(crate) configuration: Vec<super::text::Fact>,
    pending: Vec<(u64, PairQuery)>,
}

impl Browser {
    pub(super) fn browse(&self, query: TraceQuery, target: Option<Place>) -> Command {
        let read = match (query, target.and_then(|p| p.event)) {
            (
                TraceQuery::Events {
                    superblock, filter, ..
                },
                Some((event, _)),
            ) => Read::Around {
                superblock,
                filter,
                event,
            },
            _ => Read::Browse { query },
        };
        Command::TracePairRead {
            query: PairQuery {
                id: self.summary.id,
                side: self.cursor.side,
                read,
            },
        }
    }

    fn request(&mut self, sequence: &mut u64, side: Side, read: Read) -> Effect {
        *sequence += 1;
        let query = PairQuery {
            id: self.summary.id,
            side,
            read,
        };
        self.pending.push((*sequence, query));
        Effect {
            request_id: *sequence,
            command: Command::TracePairRead { query },
        }
    }

    pub(super) fn reading(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Both histories belong to the same selection.
    pub fn ready(&self) -> bool {
        self.page.is_some() && self.history.iter().all(Option::is_some)
    }

    /// The rows for the inspector and report.
    #[must_use]
    pub fn facts(&self) -> Vec<super::text::Fact> {
        super::pair_text::differences(self)
    }
}

impl Decisions {
    /// A pair uses the same inspector as a single trace.
    #[must_use]
    pub fn pair(&self) -> Option<&Browser> {
        self.paired.as_deref()
    }

    /// Start navigation only after the inspection process checks the pair.
    pub fn open_pair(&mut self, summary: Box<PairSummary>, cursor: Cursor) -> Vec<Effect> {
        self.detach();
        if !cursor.valid() {
            self.open = true;
            self.refused("The saved position is outside the trace limits.".into());
            return Vec::new();
        }
        self.filter = cursor.filter;
        self.paired = Some(Box::new(Browser {
            summary,
            cursor,
            page: None,
            history: [None, None],
            configuration: Vec::new(),
            pending: Vec::new(),
        }));
        self.go(Some(cursor.place))
    }

    /// Keep a position in the other trace's list without matching on trial IDs.
    pub fn step_match(&mut self, step: i64) -> Vec<Effect> {
        let Some(pair) = &mut self.paired else {
            return Vec::new();
        };
        let Some(page) = &pair.page else {
            return Vec::new();
        };
        pair.cursor.rank = pair
            .cursor
            .rank
            .saturating_add_signed(step)
            .min(page.total.saturating_sub(1));
        self.compare_selection(Vec::new())
    }

    pub(super) fn compare_selection(&mut self, mut out: Vec<Effect>) -> Vec<Effect> {
        if !self.open {
            return out;
        }
        let place = self.place();
        let Some(pair) = &mut self.paired else {
            return out;
        };
        pair.page = None;
        pair.pending.clear();
        pair.history = [None, None];
        let selecting = self
            .pending
            .values()
            .any(|asked| !matches!(asked, Asked::View(_)));
        if selecting || self.target.and_then(|place| place.event).is_some() {
            return out;
        }
        let (Some(place), Some(coding)) = (place, self.codings.current()) else {
            return out;
        };
        if pair.cursor.place != place {
            pair.cursor.rank = 0;
        }
        pair.cursor.place = place;
        pair.cursor.filter = self.filter;
        let event = place.event.map_or(coding.first_event, |(index, _)| index);
        let read = Read::Match {
            event,
            first: pair.cursor.rank,
            count: 1,
        };
        out.push(pair.request(&mut self.next_request, pair.cursor.side, read));
        out
    }

    pub(super) fn pair_answer(
        &mut self,
        request: u64,
        event: &Event,
    ) -> Option<(bool, Vec<Effect>)> {
        let pair = self.paired.as_mut()?;
        if let Event::TraceRefused { refusal } = event
            && (pair.pending.iter().any(|(id, _)| *id == request)
                || self.pending.contains_key(&request))
        {
            self.refused(crate::trace::refusal_text(refusal));
            return Some((true, Vec::new()));
        }
        let at = pair.pending.iter().position(|(id, _)| *id == request)?;
        let (_, query) = pair.pending.swap_remove(at);
        let mut out = Vec::new();
        match (event, query.read) {
            (Event::TraceMatches { page }, Read::Match { event, first, .. })
                if page.query == query
                    && page.selected.index == event
                    && (first == 0 || first < page.total) =>
            {
                let read = Read::History {
                    display_index: page.coding.frame.display_index,
                    first: 0,
                    count: MAX_MATCHES,
                };
                pair.page = Some(page.clone());
                for side in [Side::A, Side::B] {
                    out.push(pair.request(&mut self.next_request, side, read));
                }
            }
            (Event::TracePage { page }, Read::History { display_index, .. }) => {
                if let TracePage::Codings {
                    first: 0,
                    total,
                    rows,
                } = page.as_ref()
                    && rows.iter().all(|c| c.frame.display_index == display_index)
                {
                    pair.history[usize::from(query.side == Side::B)] = Some(Attempts {
                        total: *total,
                        rows: rows.clone(),
                    });
                } else {
                    self.refused("The attempt history belongs to another frame.".into());
                }
            }
            (Event::Error { message, .. }, _) => self.refused(message.clone()),
            _ => self.refused("Studio cannot verify this selection in the trace pair.".into()),
        }
        Some((true, out))
    }
}

impl Browser {
    /// Capture scope and exact file identities. Omit local paths.
    #[must_use]
    pub fn identity(&self) -> Vec<super::text::Fact> {
        use std::fmt::Write as _;
        let s = &self.summary;
        let mut facts = vec![
            ("Source", s.source.sha256.clone()),
            ("Codec", s.codec_revision.clone()),
        ];
        facts.extend(self.configuration.iter().cloned());
        for (i, (side, digest)) in [("A", s.id.a), ("B", s.id.b)].into_iter().enumerate() {
            let req = s.requests[i];
            let mut hex = String::with_capacity(64);
            for b in digest {
                let _ = write!(hex, "{b:02x}");
            }
            facts.push((
                side,
                format!(
                    "Complete · {} Limit {} events and {} bytes. Partition trials {} · mode trials {} · committed nodes {}",
                    crate::trace::scope(&req),
                    req.max_events, req.max_bytes,
                    req.kinds.partition_trials,
                    req.kinds.mode_trials,
                    req.kinds.committed_blocks
                ),
            ));
            facts.push(("Identity", hex));
            facts.push((
                "Output",
                format!("{} · {} bytes", s.outputs[i].sha256, s.outputs[i].bytes),
            ));
        }
        facts
    }

    /// The same rows as the visible pair, without file paths or media.
    #[must_use]
    pub fn report(&self) -> Option<String> {
        use std::fmt::Write as _;
        if !self.ready() {
            return None;
        }
        let mut out = String::from(
            "Encoder decision A/B\nTwo complete captures · Verified native Y4M source\n",
        );
        for (label, value) in self.facts().into_iter().chain(self.identity()) {
            let _ = writeln!(out, "{label} · {value}");
        }
        Some(out)
    }
}
