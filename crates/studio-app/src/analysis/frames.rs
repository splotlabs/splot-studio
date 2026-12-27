// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Every frame of one timeline, in the order that the user chose. The chart
//! and the table then scroll and zoom without a request to the engine.

use std::ops::Index;
use std::sync::Arc;

use studio_domain::timeline::{
    ByteDistribution, TimelineBucket, TimelineEntry, TimelinePage, TimelineTime, TimelineView,
};

/// The frames of one request. The engine reads the disk for each frame, so a
/// larger part would hold up its other answers.
pub(super) const PART: u32 = 4096;
/// The last frames, which a refresh reads again: the output of a coded frame
/// can come after the frames that follow it.
const UNSETTLED: usize = 256;
/// The frames around the selection that `page` holds.
const AROUND: usize = 96;

/// A list of frames in parts of `PART`. A copy shares the parts, so a new part
/// does not copy the frames that the table shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rows(Vec<Arc<Vec<TimelineEntry>>>);

impl Rows {
    /// The number of frames.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0
            .last()
            .map_or(0, |last| (self.0.len() - 1) * PART as usize + last.len())
    }

    /// Whether there are no frames.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The frame of one row.
    #[must_use]
    pub fn get(&self, row: usize) -> Option<&TimelineEntry> {
        self.0.get(row / PART as usize)?.get(row % PART as usize)
    }

    /// The last frame.
    #[must_use]
    pub fn last(&self) -> Option<&TimelineEntry> {
        self.0.last()?.last()
    }

    /// The frames in their order.
    pub fn iter(&self) -> impl Iterator<Item = &TimelineEntry> {
        self.0.iter().flat_map(|part| part.iter())
    }

    fn truncate(&mut self, len: usize) {
        if len >= self.len() {
            return;
        }
        self.0.truncate(len.div_ceil(PART as usize));
        let rest = len % PART as usize;
        if let Some(last) = self.0.last_mut().filter(|_| rest > 0) {
            Arc::make_mut(last).truncate(rest);
        }
    }
}

impl Extend<TimelineEntry> for Rows {
    fn extend<T: IntoIterator<Item = TimelineEntry>>(&mut self, frames: T) {
        for frame in frames {
            match self.0.last_mut() {
                Some(last) if last.len() < PART as usize => Arc::make_mut(last).push(frame),
                _ => self.0.push(Arc::new(vec![frame])),
            }
        }
    }
}

impl Index<usize> for Rows {
    type Output = TimelineEntry;

    fn index(&self, row: usize) -> &TimelineEntry {
        &self.0[row / PART as usize][row % PART as usize]
    }
}

// shortcut: a frame takes about 200 bytes and all stay in memory. Read only
// the frames in view when streams of some million frames are usual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Frames {
    /// The order that the user chose.
    pub(super) order: TimelineView,
    /// The frames on screen, in the order of `page`.
    pub(super) rows: Arc<Rows>,
    /// The frames that replace them when all are here. The chart does not
    /// become empty for the time of a read.
    loading: Option<Rows>,
    /// The facts of the last answer, and the frames around the selection.
    pub(super) page: Option<Box<TimelinePage>>,
    /// Changes with the rows and the facts.
    pub(super) revision: u64,
}

impl Default for Frames {
    fn default() -> Self {
        Self {
            order: TimelineView::Coded,
            rows: Arc::default(),
            loading: None,
            page: None,
            revision: 0,
        }
    }
}

impl Frames {
    /// Reads all frames again and keeps the ones on screen until then.
    pub(super) fn restart(&mut self) {
        self.loading = (!self.rows.is_empty()).then(Rows::default);
    }

    /// Whether the frames from `first` continue the list that a read fills. An
    /// answer from before a restart can leave a gap.
    pub(super) fn continues(&self, first: u64) -> bool {
        first <= self.loading.as_ref().unwrap_or(&self.rows).len() as u64
    }

    /// The first frame that a refresh reads.
    pub(super) fn unsettled(&self) -> u64 {
        self.rows.len().saturating_sub(UNSETTLED) as u64
    }

    /// Whether the frames on screen are in the order that the user chose.
    pub(super) fn settled(&self) -> bool {
        self.loading.is_none()
            && self
                .page
                .as_ref()
                .is_some_and(|page| page.view == self.order)
    }

    /// The order and the frames of a failed read stay as they were.
    pub(super) fn fail(&mut self) {
        self.loading = None;
        if let Some(page) = &self.page {
            self.order = page.view;
        }
    }

    /// Takes the frames of one answer. Returns the first frame of the next
    /// request when there are more.
    pub(super) fn store(&mut self, mut page: Box<TimelinePage>) -> Option<u64> {
        let part = std::mem::take(&mut page.buckets);
        let first = usize::try_from(page.first).unwrap_or(usize::MAX);
        let rows = self
            .loading
            .as_mut()
            .unwrap_or_else(|| Arc::make_mut(&mut self.rows));
        rows.truncate(first);
        let full = part.len() >= PART as usize;
        rows.extend(part.into_iter().filter_map(|bucket| bucket.entry));
        let next = Some(rows.len() as u64).filter(|next| full && *next < page.total);
        if next.is_some() && self.loading.is_some() {
            return next;
        }
        if let Some(rows) = self.loading.take() {
            self.rows = Arc::new(rows);
        }
        self.page = Some(page);
        self.revision += 1;
        next
    }

    /// Puts the frames around `selected` in `page`.
    pub(super) fn surround(&mut self, selected: Option<u64>) {
        let Some(page) = &mut self.page else { return };
        let selected = selected.and_then(|frame| usize::try_from(frame).ok());
        let first = selected.map_or(0, |frame| frame / AROUND * AROUND);
        page.first = first as u64;
        page.buckets = (first..first.saturating_add(AROUND))
            .map_while(|row| self.rows.get(row))
            .map(|&entry| TimelineBucket {
                first: entry.ordinal,
                count: 1,
                bytes: Some(ByteDistribution {
                    min: entry.bytes,
                    max: entry.bytes,
                    sum: entry.bytes,
                }),
                entry: Some(entry),
            })
            .collect();
    }
}

/// What the user wrote in the "Go to frame" field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal {
    /// A frame number, from 1.
    Frame(u64),
    Time(TimelineTime),
}

/// Only digits are a frame number. A time has a unit, a colon, a decimal
/// point or a fraction: `1.5 s`, `0:01.5`, `1.5`, `24000/1001`.
pub(super) fn goal(text: &str) -> Option<Goal> {
    let text = text.trim();
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if digits(text) {
        return text.parse().ok().map(Goal::Frame);
    }
    let text = text.strip_suffix(['s', 'S']).unwrap_or(text).trim_end();
    if let Some((num, den)) = text.split_once('/') {
        let (num, den) = (num.trim_end(), den.trim_start());
        return (digits(num) && digits(den))
            .then_some(())
            .and_then(|()| Some((num.parse().ok()?, den.parse().ok().filter(|den| *den != 0)?)))
            .map(|(num, den)| Goal::Time(TimelineTime { num, den }));
    }
    let (whole, tail) = text.split_once('.').unwrap_or((text, ""));
    let den = 10_u64.checked_pow(u32::try_from(tail.len()).ok()?)?;
    let mut seconds = 0_u128;
    let parts: Vec<_> = whole.split(':').collect();
    if parts.len() > 3 || !parts.iter().all(|part| digits(part)) {
        return None;
    }
    for part in parts {
        seconds = seconds.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    let tail = if tail.is_empty() {
        0
    } else {
        digits(tail).then(|| tail.parse::<u128>().ok())??
    };
    let num = seconds.checked_mul(den.into())?.checked_add(tail)?;
    Some(Goal::Time(TimelineTime { num, den }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_a_frame_and_a_time_keeps_its_fraction() {
        let time = |num, den| Some(Goal::Time(TimelineTime { num, den }));
        for (text, expected) in [
            (" 12 ", Some(Goal::Frame(12))),
            ("12.34", time(1234, 100)),
            ("1.5 s", time(15, 10)),
            ("90s", time(90, 1)),
            ("0:01.5", time(15, 10)),
            ("1:02:03", time(3723, 1)),
            ("24000/1001", time(24000, 1001)),
            ("24000 / 1001 s", time(24000, 1001)),
            ("1/0", None),
            ("-1", None),
            ("+1", None),
            ("1:", None),
            ("1.x", None),
            ("1.100000000000000000000", None),
            ("s", None),
            ("", None),
        ] {
            assert_eq!(goal(text), expected, "{text:?}");
        }
    }
}
