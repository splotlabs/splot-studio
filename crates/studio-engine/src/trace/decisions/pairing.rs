// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Match a local record against one committed coding in the other trace.
//! The trace bounds the scan. The result retains only one page of hits.

use std::collections::BTreeMap;

use studio_domain::blocks::BlockRect;
use studio_domain::trace::difference::{Allocation, Difference};
use studio_domain::trace::pair::{
    Alignment, Correspondence, MAX_MATCHES, Match, MatchPage, PairQuery, Read, counterpart,
};
use studio_domain::trace::query::{TraceCoding, TraceEventRow, TracePage};
use studio_domain::trace::record::{FrameEntry, TraceEvent, TraceFrameOutcome, TraceSuperblock};
use studio_domain::trace::{TraceManifest, TraceRefusal, TraceRequest};

use super::{Decisions, outside};

fn requested(scope: TraceRequest, event: TraceEvent) -> bool {
    match event {
        TraceEvent::Frame(_) => true,
        TraceEvent::Superblock(_) => {
            scope.kinds.partition_trials || scope.kinds.mode_trials || scope.kinds.committed_blocks
        }
        TraceEvent::Partition(_) => scope.kinds.partition_trials,
        TraceEvent::Mode(_) => scope.kinds.mode_trials,
        TraceEvent::Committed(_) => scope.kinds.committed_blocks,
    }
}

impl Decisions {
    /// A complete capture must account for each selected display frame.
    /// Only actual records allocate space, even with a huge requested range.
    pub(crate) fn validate_scope(
        &self,
        manifest: &TraceManifest,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), TraceRefusal> {
        let invalid =
            || TraceRefusal::corrupt("The trace records disagree with the capture scope.");
        let scope = manifest.request;
        let depth = manifest
            .pairing
            .as_ref()
            .ok_or_else(invalid)?
            .format
            .bit_depth;
        let end = (scope.first_frame + scope.frame_count).min(manifest.identity.output_frames);
        let mut frames = BTreeMap::new();
        for (index, entry) in self.records.frames.iter().enumerate() {
            if stopped() {
                return Err(TraceRefusal::Unreadable {
                    message: "Studio stopped the trace check.".into(),
                });
            }
            let coding = self.coding(index as u64).map_err(TraceRefusal::corrupt)?;
            let frame = coding.frame;
            let state = frames
                .entry(frame.display_index)
                .or_insert((frame.coding_index, 0, false));
            if !(scope.first_frame..end).contains(&frame.display_index)
                || frame.pts != frame.display_index
                || frame.bit_depth != depth
                || *state != (frame.coding_index, frame.attempt, false)
                || entry.committed != coding.bytes.is_some()
                || (!entry.committed && entry.events != 1)
            {
                return Err(invalid());
            }
            state.1 += 1;
            state.2 = entry.committed;
        }
        if frames.len() as u64 != end.saturating_sub(scope.first_frame)
            || frames.values().any(|state| !state.2)
        {
            return Err(invalid());
        }
        for event in &self.records.events {
            if stopped() {
                return Err(TraceRefusal::Unreadable {
                    message: "Studio stopped the trace check.".into(),
                });
            }
            if !requested(scope, *event)
                || event.block().is_some_and(|block| {
                    !block.coded.is_valid()
                        || scope
                            .region
                            .is_some_and(|r| r.intersection(block.coded).is_none())
                })
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn owner(&self, event: u64) -> Result<TraceCoding, String> {
        let coding = self
            .records
            .frames
            .partition_point(|entry| entry.first_event <= event)
            .checked_sub(1)
            .ok_or_else(outside)?;
        self.coding(coding as u64)
    }

    fn committed(
        &self,
        display: u64,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<(TraceCoding, FrameEntry)>, String> {
        let mut found = None;
        for (i, entry) in self.records.frames.iter().enumerate() {
            if stopped() {
                return Err("Studio stopped the trace query.".into());
            }
            if entry.display_index == display && entry.committed {
                if found.is_some() {
                    return Err(
                        "The trace has more than one committed coding for this frame.".into(),
                    );
                }
                found = Some((self.coding(i as u64)?, *entry));
            }
        }
        Ok(found)
    }

    pub(crate) fn history(
        &self,
        display_index: u64,
        first: u64,
        count: u32,
        stopped: &dyn Fn() -> bool,
    ) -> Result<TracePage, String> {
        if !(1..=MAX_MATCHES).contains(&count) {
            return Err(format!("Request 1 to {MAX_MATCHES} trace attempts."));
        }
        let mut rows = Vec::new();
        let mut total = 0;
        for (index, entry) in self.records.frames.iter().enumerate() {
            if stopped() {
                return Err("Studio stopped the trace query.".into());
            }
            if entry.display_index == display_index {
                if total >= first && total - first < u64::from(count) {
                    rows.push(self.coding(index as u64)?);
                }
                total += 1;
            }
        }
        Ok(TracePage::Codings { first, total, rows })
    }

    fn search(&self, row: &TraceEventRow, coding: u64) -> Result<Option<TraceSuperblock>, String> {
        let Some(block) = row.event.block() else {
            return Ok(None);
        };
        let index = self
            .records
            .superblocks
            .partition_point(|entry| entry.first_event <= row.index)
            .checked_sub(1)
            .ok_or_else(outside)?;
        let sb = self.superblock(index as u64)?;
        if sb.coding != coding || !super::holds(sb.search.block.coded, block.coded) {
            return Err(outside());
        }
        Ok(Some(sb.search))
    }

    pub(crate) fn match_record(
        &self,
        other: &Self,
        query: PairQuery,
        picture: BlockRect,
        stopped: &dyn Fn() -> bool,
    ) -> Result<MatchPage, String> {
        let Read::Match {
            event,
            first,
            count,
        } = query.read
        else {
            return Err(outside());
        };
        if !(1..=MAX_MATCHES).contains(&count) {
            return Err(format!("Request 1 to {MAX_MATCHES} trace matches."));
        }
        let selected = TraceEventRow {
            index: event,
            event: *self.event(event)?,
        };
        let coding = self.owner(event)?;
        let mut page = MatchPage {
            query,
            coding,
            selected,
            allocation: None,
            incompatible_modes: 0,
            psy_rd: [self.psy_rd, other.psy_rd],
            other: None,
            correspondence: Correspondence::NotCaptured,
            total: 0,
            matches: Vec::new(),
        };
        if coding.frame.outcome == TraceFrameOutcome::Recoded {
            page.correspondence = Correspondence::Recoded;
            return Ok(page);
        }
        let Some((target, entry)) = other.committed(coding.frame.display_index, stopped)? else {
            return Ok(page);
        };
        if target.frame.pts != coding.frame.pts || target.frame.bit_depth != coding.frame.bit_depth
        {
            return Err("The source frame identities differ.".into());
        }
        page.other = Some(target);
        page.allocation = Some(Allocation::between(&coding.frame, &target.frame));
        let scope = other.summary.request;
        if !requested(scope, selected.event) {
            return Ok(page);
        }
        // Capture admits any block that overlaps the region. Restrict
        // overlap to samples covered by both captures, even for a split.
        let Some(common) = picture
            .intersection(self.summary.request.region.unwrap_or(picture))
            .and_then(|area| area.intersection(scope.region.unwrap_or(picture)))
        else {
            return Ok(page);
        };
        if selected
            .event
            .block()
            .is_some_and(|b| b.coded.intersection(common).is_none())
        {
            return Ok(page);
        }
        let end = entry
            .first_event
            .checked_add(entry.events)
            .ok_or_else(outside)?;
        let search = self.search(&selected, coding.index)?;
        for index in entry.first_event..end {
            if stopped() {
                return Err("Studio stopped the trace query.".into());
            }
            let candidate = TraceEventRow {
                index,
                event: *other.event(index)?,
            };
            let overlap = match counterpart(&selected.event, &candidate.event, common) {
                Some(Alignment::Frame) => None,
                Some(Alignment::Region(rect)) => Some(rect),
                Some(Alignment::IncompatibleMode) => {
                    page.incompatible_modes += 1;
                    continue;
                }
                None => continue,
            };
            if page.total >= first && page.total - first < u64::from(count) {
                let searches = search
                    .zip(other.search(&candidate, target.index)?)
                    .map(|(x, y)| [x, y]);
                let difference =
                    Difference::between(&selected.event, &candidate.event, searches, page.psy_rd);
                page.matches.push(Match {
                    row: candidate,
                    overlap,
                    difference,
                });
            }
            page.total += 1;
        }
        page.correspondence = if page.total == 0 {
            Correspondence::Unmatched
        } else {
            Correspondence::Matched
        };
        Ok(page)
    }
}
