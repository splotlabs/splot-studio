// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! What Studio works on now, for the one place in the window that says it.

use std::time::{Duration, Instant};

/// Shorter work ends before a person can read about it.
const DELAY: Duration = Duration::from_millis(400);
/// A shorter pause belongs to the work around it.
const LINGER: Duration = Duration::from_millis(300);

/// The part of Studio that works, and what its Stop control stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The picture on the stage, its pixel or its samples.
    Picture,
    /// The block outlines over the picture.
    Blocks,
    /// A panel of Analyze.
    Panel,
    /// The entry of [`crate::session::Session::jobs`] at this index.
    Job(usize),
    /// Pictures that nobody waits for.
    Background,
}

/// One thing that Studio works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    /// The part that works.
    pub source: Source,
    /// What it does, in a few words.
    pub text: String,
    /// It has a Stop control.
    pub can_stop: bool,
}

/// Shows work that takes time. Short work does not flash, and the steps of one
/// task read as one line.
#[derive(Debug, Default)]
pub(crate) struct Indicator {
    /// Since when Studio works, with pauses shorter than [`LINGER`].
    busy: Option<Instant>,
    /// Since when it does nothing.
    idle: Option<Instant>,
    /// The part that works now, and since when.
    current: Option<(Source, Instant)>,
    shown: Option<Work>,
}

impl Indicator {
    pub(crate) const fn shown(&self) -> Option<&Work> {
        self.shown.as_ref()
    }

    /// Takes the present work. Returns when to call this again without news.
    pub(crate) fn update(&mut self, work: Option<Work>, now: Instant) -> Option<Duration> {
        let Some(work) = work else {
            self.busy?;
            let idle = *self.idle.get_or_insert(now);
            let rest = LINGER.saturating_sub(now.duration_since(idle));
            if rest.is_zero() {
                *self = Self::default();
                return None;
            }
            return Some(rest);
        };
        self.idle = None;
        let busy = *self.busy.get_or_insert(now);
        let since = match self.current {
            Some((source, since)) if source == work.source => since,
            _ => now,
        };
        self.current = Some((work.source, since));
        let due = match &self.shown {
            Some(shown) if shown.source == work.source => {
                self.shown = Some(work);
                return None;
            }
            // The words change only for work that lasts.
            Some(_) => since,
            None => busy,
        };
        let rest = DELAY.saturating_sub(now.duration_since(due));
        if rest.is_zero() {
            self.shown = Some(work);
            return None;
        }
        Some(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_work_never_flashes_and_long_work_reads_as_one_line() {
        let start = Instant::now();
        let work = |source, text: &str| {
            Some(Work {
                source,
                text: text.to_owned(),
                can_stop: true,
            })
        };
        let picture = || work(Source::Picture, "Decoding picture");
        let blocks = || work(Source::Blocks, "Reading blocks");
        // The time in ms, the work, the text on screen and the next look in ms.
        let run = |steps: &[(u64, Option<Work>, &str, Option<u64>)]| {
            let mut indicator = Indicator::default();
            for (at, work, shown, again) in steps {
                let next = indicator.update(work.clone(), start + Duration::from_millis(*at));
                let text = indicator.shown().map_or("", |work| work.text.as_str());
                assert_eq!(
                    (text, next),
                    (*shown, again.map(Duration::from_millis)),
                    "{at}"
                );
            }
        };
        run(&[
            (0, None, "", None),
            (0, picture(), "", Some(400)),
            (100, None, "", Some(300)),
            (400, None, "", None),
            (500, picture(), "", Some(400)),
        ]);
        run(&[
            (0, picture(), "", Some(400)),
            (120, blocks(), "", Some(280)),
            (250, None, "", Some(300)),
            // The next step came soon, so this is still the same wait.
            (300, picture(), "", Some(100)),
            (400, picture(), "Decoding picture", None),
            (450, work(Source::Picture, "9 / 26"), "9 / 26", None),
            (500, blocks(), "9 / 26", Some(400)),
            (900, blocks(), "Reading blocks", None),
            (950, None, "Reading blocks", Some(300)),
            (1250, None, "", None),
        ]);
    }
}
