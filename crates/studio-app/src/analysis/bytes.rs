// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The byte window of the shown document: the cursor, go to offset, and
//! the one bounded read that fills the window.

use studio_domain::analysis::{LocateTarget, MAX_BYTE_RANGE};
use studio_domain::protocol::Command;

use super::document::Bytes;
use super::{Analysis, Asked, Effect, LINE_BYTES, Purpose, Step, parse_offset};

/// The bytes of one read.
const READ_BYTES: u64 = MAX_BYTE_RANGE as u64;

/// Slint rounds a row number above 2^24, so the view of a large file counts
/// only three parts of this many lines: the one with the first line in view,
/// and its neighbours.
const PART_LINES: u64 = 1 << 22;

impl Bytes {
    /// Puts the cursor on `cursor`. A view of `lines` that does not show it
    /// then starts at its line.
    pub(super) const fn show(&mut self, cursor: u64, lines: u64) {
        self.cursor = cursor;
        if cursor < self.offset || cursor >= self.offset.saturating_add(lines * LINE_BYTES) {
            self.offset = cursor - cursor % LINE_BYTES;
        }
    }

    /// The lines of a file of `len` bytes that the view counts. They change
    /// only when the first line in view enters another part.
    pub(crate) fn counted_lines(&self, len: u64) -> std::ops::Range<u64> {
        let part = self.offset.min(len) / LINE_BYTES / PART_LINES;
        let start = part.saturating_sub(1) * PART_LINES;
        start..len.div_ceil(LINE_BYTES).min(start + 3 * PART_LINES)
    }

    /// The byte at `offset`, once read.
    #[must_use]
    pub fn get(&self, offset: u64) -> Option<u8> {
        let (start, data) = &self.data;
        let at = usize::try_from(offset.checked_sub(*start)?).ok()?;
        data.get(at).copied()
    }
}

impl Analysis {
    /// The whole lines that the byte view shows. One until the view reports.
    pub(crate) const fn byte_lines(&self) -> u64 {
        if self.byte_lines == 0 {
            1
        } else {
            self.byte_lines
        }
    }

    /// The byte view scrolled or changed its height. `first` counts from the
    /// first of the lines that the view has.
    pub(super) fn view_bytes(&mut self, first: i32, lines: i32, out: &mut Vec<Effect>) {
        // One read holds the lines in view and a cut line at each edge.
        self.byte_lines = u64::try_from(lines)
            .unwrap_or(1)
            .clamp(1, READ_BYTES / LINE_BYTES - 2);
        if let Some(at) = self.open_index() {
            let doc = &mut self.documents[at];
            let start = doc.bytes.counted_lines(doc.len().unwrap_or(0)).start;
            doc.bytes.offset = (start + u64::try_from(first).unwrap_or(0)) * LINE_BYTES;
            self.fetch_bytes(at, out);
        }
    }

    /// The scrollbar of a view that has a part of the lines moved to `share`
    /// of the whole file.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "a scrollbar has far fewer positions than a file has lines"
    )]
    pub(super) fn scroll_bytes(&mut self, share: f32, out: &mut Vec<Effect>) {
        let shown = self.byte_lines();
        let Some(at) = self.open_index() else {
            return;
        };
        let doc = &mut self.documents[at];
        let last = doc
            .len()
            .unwrap_or(0)
            .div_ceil(LINE_BYTES)
            .saturating_sub(shown);
        let line = (f64::from(share) * last as f64) as u64;
        doc.bytes.offset = line.min(last) * LINE_BYTES;
        self.fetch_bytes(at, out);
    }

    /// Moves the byte cursor; the window follows it a line at a time.
    pub(super) fn move_cursor(&mut self, at: usize, step: Step, out: &mut Vec<Effect>) {
        let lines = self.byte_lines();
        let page = lines * LINE_BYTES;
        let doc = &mut self.documents[at];
        let Some(len) = doc.len().filter(|l| *l > 0) else {
            return;
        };
        let cursor = doc.bytes.cursor;
        let back = |n: u64| cursor.saturating_sub(n);
        let on = |n: u64| cursor.saturating_add(n).min(len - 1);
        let cursor = match step {
            Step::Left => back(1),
            Step::Right => on(1),
            Step::Up => back(LINE_BYTES),
            Step::Down => on(LINE_BYTES),
            Step::PageUp => back(page),
            Step::PageDown => on(page),
            Step::Home => 0,
            Step::End => len - 1,
        };
        if cursor >= doc.bytes.offset.saturating_add(page) {
            doc.bytes.offset = (cursor - cursor % LINE_BYTES + LINE_BYTES).saturating_sub(page);
        }
        doc.bytes.show(cursor, lines);
        self.fetch_bytes(at, out);
    }

    /// Selects the element at a typed offset, or says why it cannot.
    pub(super) fn go_to(&mut self, at: usize, text: &str, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let Some(len) = doc.len() else {
            return;
        };
        if let Some(offset) = parse_offset(text).filter(|o| *o < len) {
            self.select_byte_at(at, offset, out);
        } else {
            let trimmed = text.trim();
            let shown = if trimmed.chars().count() > 32 {
                let prefix: String = trimmed.chars().take(32).collect();
                format!("{prefix}\u{2026}")
            } else {
                trimmed.to_owned()
            };
            doc.notice = Some(format!(
                "\u{201c}{shown}\u{201d} is not a byte of this file. Type 0 to {} or 0x0 to 0x{:X}.",
                len.saturating_sub(1),
                len.saturating_sub(1)
            ));
        }
    }

    pub(super) fn focus_byte(&mut self, at: usize, offset: u64) {
        let lines = self.byte_lines();
        self.documents[at].bytes.show(offset, lines);
    }

    pub(super) fn select_byte_at(&mut self, at: usize, offset: u64, out: &mut Vec<Effect>) {
        self.focus_byte(at, offset);
        self.locate(
            at,
            LocateTarget::Offset { offset },
            Purpose::Select { from_list: false },
            out,
        );
        self.fetch_bytes(at, out);
    }

    /// Reads the bytes in view, and as many around them as one read holds,
    /// if they are shown and not read. One read runs at a time.
    pub(super) fn fetch_bytes(&mut self, at: usize, out: &mut Vec<Effect>) {
        let visible = self.bytes_visible(at);
        let drawn = (self.byte_lines() + 2) * LINE_BYTES;
        let doc = &self.documents[at];
        let bytes = &doc.bytes;
        let Some(len) = doc.len().filter(|len| bytes.offset < *len) else {
            return;
        };
        let last = len.min(bytes.offset.saturating_add(drawn)) - 1;
        if !(bytes.shown || visible)
            || bytes.asked
            || (bytes.get(bytes.offset).is_some() && bytes.get(last).is_some())
        {
            return;
        }
        let around = (READ_BYTES - drawn) / 2;
        let offset = bytes.offset.saturating_sub(around - around % LINE_BYTES);
        let count = u32::try_from((len - offset).min(READ_BYTES)).unwrap_or(1);
        let document = doc.id;
        self.documents[at].bytes.asked = true;
        self.send(
            document,
            Asked::Bytes { offset, len: count },
            out,
            move |document| Command::AnalysisBytes {
                document,
                offset,
                len: count,
            },
        );
    }
}
