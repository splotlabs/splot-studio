// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One comparison row: one output of each side, shown side by side or as
//! exact sample differences.
//!
//! The request names the outputs. This module does not align them. It reads
//! each side through the same open files, decoders and display transform as
//! a single picture. Differences are computed from the decoded planes, and
//! only when both planes have one size and one bit depth. The two decoded
//! outputs of the newest row stay in [`Pair`] for sample queries: at most
//! two decoded frames, released when another kind of request arrives.

use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use studio_domain::compare::{
    ComparePlayRequest, DifferenceHeader, PairContent, PairHeader, PairPlaybackEndReason,
    PairPlaybackState, PairSchedule, PairScheduler, PairedOutput, SampleDomain, SchedulerStep,
    Side, SideFetch, SideRefusal, UnmatchedTailPolicy, WaitingSide,
};
use studio_domain::preview::{
    GrainPolicy, PictureFailure, PictureHeader, PictureOptions, PictureTarget, SamplePlane,
    SamplePoint,
};
use studio_domain::protocol::{Command, Event};

use super::{
    Context, Decoded, Display, Outcome, Previews, Request, Stopped, Target, open_for, out_of_range,
    render,
};
use crate::picture::{self, Frame};

/// The outputs of side A and side B in one row.
pub(super) type Sides = [Option<PairedOutput>; 2];

/// Counters retained for a running paired playback request.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct PlaySummary {
    pub(super) last_row: Option<u64>,
    pub(super) displayed: u64,
    pub(super) dropped: u64,
}

const SIDES: [Side; 2] = [Side::A, Side::B];

struct Held {
    /// The [`super::Entry::opening`] that decoded the frame.
    opening: u64,
    output: PairedOutput,
    grain: GrainPolicy,
    decoded: Decoded,
    reference: Option<SampleDomain>,
}

/// The decoded outputs of the newest row, side A then side B.
#[derive(Default)]
pub(super) struct Pair([Option<Held>; 2]);

impl Pair {
    pub(super) fn forget_matching(&mut self, matches: impl Fn(&PictureTarget) -> bool) {
        for held in &mut self.0 {
            if held
                .as_ref()
                .is_some_and(|held| matches(&held.output.target))
            {
                *held = None;
            }
        }
    }

    fn check_reference_domains(&self) -> Outcome<()> {
        let [Some(a), Some(b)] = &self.0 else {
            return Ok(());
        };
        if let Some(domain) = a.reference {
            let picture = match &b.decoded {
                Decoded::Picture(picture) => picture,
                Decoded::Document(document) => &document.picture,
                Decoded::Planes { .. } => return Err(invalid("Side B must be an AV2 stream.")),
            };
            crate::reference::check_pair(domain, picture).map_err(incomparable)?;
        }
        Ok(())
    }

    fn frame(&self, side: Side) -> Outcome<Frame<'_>> {
        self.0[side as usize]
            .as_ref()
            .and_then(|held| held.decoded.frame())
            .ok_or_else(|| unreadable(side, "The planes of the frame are inconsistent."))
    }
}

fn unreadable(side: Side, message: &str) -> Stopped {
    Stopped::unavailable(
        PictureFailure::Unreadable,
        format!("Side {side}: {message}"),
    )
}

fn invalid(message: &str) -> Stopped {
    Stopped::unavailable(PictureFailure::InvalidRequest, message)
}

/// Refuses a row with the external reference on side B, also a row with one
/// side, and a reference on side A with a side B that is not an AV2 stream.
fn check_reference_side(sides: &Sides) -> Outcome<()> {
    let [a, b] = sides
        .each_ref()
        .map(|output| output.as_ref().map(|output| &output.target));
    match (a, b) {
        (_, Some(PictureTarget::Reference { .. })) => {
            Err(invalid("The external reference must be on side A."))
        }
        (Some(PictureTarget::Reference { .. }), Some(PictureTarget::Source { .. })) => {
            Err(invalid("Side B must be an AV2 stream."))
        }
        _ => Ok(()),
    }
}

fn incomparable(message: &str) -> Stopped {
    Stopped::unavailable(PictureFailure::Unsupported, message)
}

/// The planes to subtract: one size and one bit depth, or a refusal.
fn planes<'a>(
    a: &'a Frame<'a>,
    b: &'a Frame<'a>,
    plane: SamplePlane,
) -> Outcome<(&'a picture::Plane<'a>, &'a picture::Plane<'a>)> {
    if a.bit_depth != b.bit_depth {
        return Err(incomparable(
            "The sides have different bit depths. Studio does not subtract their samples.",
        ));
    }
    let missing = || incomparable("A side has no selected plane.");
    let (a, b) = (
        a.plane(plane).ok_or_else(missing)?,
        b.plane(plane).ok_or_else(missing)?,
    );
    if a.size() != b.size() {
        return Err(incomparable(
            "The planes of the sides have different sizes. Studio does not subtract their samples.",
        ));
    }
    Ok((a, b))
}

/// The request of a comparison command. `None` for another command.
pub(super) fn request(command: Command) -> Option<Request> {
    match command {
        Command::ComparePictures {
            generation,
            a,
            b,
            grain,
            surface,
            content,
            view,
            size,
        } => Some(Request::Pair {
            generation,
            sides: Box::new([a, b]),
            content,
            display: Display {
                planar: false,
                view,
                size,
                options: PictureOptions { surface, grain },
            },
        }),
        Command::CompareCanvases {
            generation,
            sides,
            point,
        } => Some(Request::Canvases {
            generation,
            sides,
            point,
        }),
        Command::ComparePlay { request } => Some(Request::PairPlay { request }),
        Command::CompareSample {
            generation,
            a,
            b,
            grain,
            point,
            difference,
        } => Some(Request::PairSample {
            generation,
            sides: Box::new([a, b]),
            grain,
            point,
            difference,
        }),
        _ => None,
    }
}

/// A test change of a file just before the first open of one side.
#[cfg(test)]
pub(super) type Change = (Side, Box<dyn FnOnce()>);

/// A test hook called before decoding one side's output during paired playback.
#[cfg(test)]
pub(super) type PlaySideHook = Box<dyn FnMut(Side, u64)>;

#[cfg(test)]
std::thread_local! {
    pub(super) static BEFORE_OPEN: std::cell::RefCell<Option<Change>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static BEFORE_PLAY_SIDE: std::cell::RefCell<Option<PlaySideHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Opens the file of `side` and records that this request opened it.
fn open_side<'a>(
    targets: &'a mut Vec<super::Entry>,
    cache: &mut super::cache::Cache<PictureTarget>,
    context: &Context<'_>,
    side: Side,
    output: &PairedOutput,
    opened: &mut [bool; 2],
) -> Outcome<&'a mut super::Entry> {
    #[cfg(test)]
    if let Some(change) = BEFORE_OPEN.with_borrow_mut(|hook| {
        hook.take_if(|(at, _)| *at == side)
            .map(|(_, change)| change)
    }) {
        change();
    }
    let entry = open_for(targets, cache, &output.target, context, true)?;
    opened[side as usize] = true;
    Ok(entry)
}

impl Previews {
    /// Names the side in a failure, so one answer tells which file it is
    /// about. A change also names the file of `side` in the answer.
    fn of_side<T>(&mut self, side: Side, outcome: Outcome<T>) -> Outcome<T> {
        outcome.map_err(|stopped| match stopped {
            Stopped::Unavailable(code, message) => {
                if code == PictureFailure::SourceChanged {
                    self.changed_side = Some(side);
                }
                Stopped::Unavailable(code, format!("Side {side}: {message}"))
            }
            Stopped::Superseded => Stopped::Superseded,
        })
    }

    /// Verifies that every side opened by the request still names the file
    /// that was read. Returns `Err(SourceChanged)` immediately if any opened
    /// file changed; otherwise returns the first unverified result failure, if
    /// any.
    fn verify_opened(&mut self, sides: &Sides, opened: [bool; 2]) -> Outcome<Option<Stopped>> {
        let mut unverified = None;
        for ((side, output), opened) in SIDES.into_iter().zip(sides).zip(opened) {
            let Some(output) = output.as_ref().filter(|_| opened) else {
                continue;
            };
            let Some(entry) = self.targets.iter().find(|entry| entry.key == output.target) else {
                // The other side named the same file, and its check closed
                // the file after this side read it.
                if matches!(
                    output.target,
                    PictureTarget::Result { .. } | PictureTarget::Document { .. }
                ) {
                    unverified.get_or_insert_with(|| {
                        unreadable(side, "The file was not checked after its read.")
                    });
                }
                continue;
            };
            let checked = match &entry.target {
                Target::Result(result) => result.check_row(),
                target => target.check(),
            };
            let result = matches!(entry.target, Target::Result(_));
            match self.of_side(side, checked) {
                Err(changed @ Stopped::Unavailable(PictureFailure::SourceChanged, _)) => {
                    return Err(changed);
                }
                // A source and a reference authenticate the bytes they read.
                // An output and a document do not. A document refuses an
                // unreadable file in each read too: a refused check can come
                // from the status of its handle, so the bytes are not proven.
                Err(stopped) if result => {
                    unverified.get_or_insert(stopped);
                }
                _ => {}
            }
        }
        Ok(unverified)
    }

    /// The single end of a comparison request. A request that a newer one
    /// replaced during a read passes with no answer; the next request checks
    /// its files again. Then a change of a file this request opened wins over
    /// every other answer, then a newer request, then a refusal in the
    /// outcome. Then an output or a document that cannot be inspected ends
    /// the row: its picture is not verified. Only this sends the answer.
    pub(super) fn finish<T>(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        opened: [bool; 2],
        outcome: Outcome<T>,
        send: impl FnOnce(T),
    ) -> Outcome<()> {
        if matches!(outcome, Err(Stopped::Superseded)) {
            return Err(Stopped::Superseded);
        }
        let unverified = self.verify_opened(sides, opened)?;
        context.check()?;
        let answer = outcome?;
        if let Some(stopped) = unverified {
            return Err(stopped);
        }
        self.release_references();
        send(answer);
        Ok(())
    }

    /// Decodes the output of `side` unless the row already holds it. The
    /// file is checked against its identity in both cases.
    fn hold(
        &mut self,
        context: &Context<'_>,
        side: Side,
        output: &PairedOutput,
        grain: GrainPolicy,
        opened: &mut [bool; 2],
    ) -> Outcome<()> {
        let slot = side as usize;
        let entry = open_side(
            &mut self.targets,
            &mut self.cache,
            context,
            side,
            output,
            opened,
        )?;
        if self.pair.0[slot].as_ref().is_some_and(|held| {
            held.opening == entry.opening && held.output == *output && held.grain == grain
        }) {
            entry.target.verify_cached_frame(output.ordinal, context)?;
            return entry.target.check_document();
        }
        // The replaced frame goes before the next one is decoded.
        self.pair.0[slot] = None;
        entry.target.prepare(grain);
        let decoded = entry.target.decode_at(context, output.ordinal, grain)?;
        context.check()?;
        entry.target.check_document()?;
        let reference = match &entry.target {
            Target::Reference(reference) => Some(reference.reader.domain()),
            _ => None,
        };
        self.pair.0[slot] = Some(Held {
            opening: entry.opening,
            reference,
            output: output.clone(),
            grain,
            decoded,
        });
        Ok(())
    }

    /// Holds the output of each side the row names, side A first.
    fn hold_sides(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        grain: GrainPolicy,
        opened: &mut [bool; 2],
    ) -> Outcome<()> {
        for (side, output) in SIDES.into_iter().zip(sides) {
            if let Some(output) = output {
                let held = self.hold(context, side, output, grain, opened);
                self.of_side(side, held)?;
            }
        }
        Ok(())
    }

    /// Drops the decoded frame of each side the row does not name.
    fn release_unnamed(&mut self, sides: &Sides) {
        for (held, side) in self.pair.0.iter_mut().zip(sides) {
            if side.is_none() {
                *held = None;
            }
        }
    }

    /// The picture of one side: from the picture cache, or rendered from
    /// the decoded output.
    fn side_picture(
        &mut self,
        context: &Context<'_>,
        side: Side,
        output: &PairedOutput,
        display: Display,
        opened: &mut [bool; 2],
    ) -> Outcome<(PictureHeader, Vec<u8>)> {
        let entry = open_side(
            &mut self.targets,
            &mut self.cache,
            context,
            side,
            output,
            opened,
        )?;
        if let Some((mut header, pixels)) = self.cache.get(&output.target, output.ordinal, display)
        {
            entry.target.verify_cached_frame(output.ordinal, context)?;
            header.generation = context.generation;
            header.frame_count = entry.target.frame_count();
            entry.target.check_document()?;
            return Ok((header, pixels));
        }
        self.hold(context, side, output, display.options.grain, opened)?;
        let held = self.pair.0[side as usize]
            .as_ref()
            .ok_or_else(|| unreadable(side, "The decoder returned no picture."))?;
        let entry = open_for(
            &mut self.targets,
            &mut self.cache,
            &output.target,
            context,
            true,
        )?;
        let (header, pixels) = render(
            &entry.target,
            output.ordinal,
            &held.decoded,
            display,
            context.generation,
            self.cache.previous(&output.target, output.ordinal, display),
        )?;
        entry.target.check_document()?;
        self.cache
            .put(output.target.clone(), display, &header, &pixels);
        Ok((header, pixels))
    }

    pub(super) fn pair_pictures(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        kind: PairContent,
        display: Display,
    ) -> Outcome<()> {
        let mut opened = [false; 2];
        let outcome = self.pair_pictures_of(context, sides, kind, display, &mut opened);
        self.finish(context, sides, opened, outcome, |(header, pixels)| {
            context.pair(header, pixels, false);
        })
    }

    fn pair_pictures_of(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        kind: PairContent,
        display: Display,
        opened: &mut [bool; 2],
    ) -> Outcome<(PairHeader, Vec<u8>)> {
        display.check_view()?;
        check_reference_side(sides)?;
        self.release_unnamed(sides);
        let mut header = PairHeader {
            generation: context.generation,
            row: None,
            a: None,
            b: None,
            difference: None,
            refused: [None, None],
        };
        let mut pixels = Vec::new();
        match kind {
            PairContent::Sides => {
                if sides.iter().all(Option::is_none) {
                    return Err(invalid("The row names no side."));
                }
                for (side, output) in SIDES.into_iter().zip(sides) {
                    let Some(output) = output else { continue };
                    let picture = self.side_picture(context, side, output, display, opened);
                    match self.of_side(side, picture) {
                        Ok((picture, bytes)) => {
                            pixels.extend_from_slice(&bytes);
                            let picture = Some(Box::new(picture));
                            match side {
                                Side::A => header.a = picture,
                                Side::B => header.b = picture,
                            }
                        }
                        // One side's refusal does not stop the other side. A newer
                        // request and a changed file still end the whole request.
                        Err(Stopped::Unavailable(code, message))
                            if code != PictureFailure::SourceChanged =>
                        {
                            header.refused[side as usize] = Some(SideRefusal { code, message });
                        }
                        Err(stopped) => return Err(stopped),
                    }
                }
                if header.a.is_none() && header.b.is_none() {
                    let refusal = header.refused.into_iter().flatten().next();
                    return Err(refusal.map_or_else(
                        || invalid("The row names no side."),
                        |refusal| Stopped::Unavailable(refusal.code, refusal.message),
                    ));
                }
            }
            PairContent::Difference { display: shown } => {
                let (Some(plane), [Some(_), Some(_)]) = (display.plane(), sides) else {
                    return Err(invalid("A difference needs both sides and a native plane."));
                };
                if !shown.is_valid() {
                    return Err(invalid("The amplification is outside the allowed range."));
                }
                self.hold_sides(context, sides, display.options.grain, opened)?;
                self.pair.check_reference_domains()?;
                let first = self.pair.frame(Side::A)?;
                let second = self.pair.frame(Side::B)?;
                let (minuend, subtrahend) = planes(&first, &second, plane)?;
                let rendered = picture::render_difference(
                    minuend,
                    subtrahend,
                    first.bit_depth,
                    shown,
                    display.view,
                    display.size,
                )
                .ok_or_else(|| incomparable("The planes of the sides have different sizes."))?;
                let (width, height) = minuend.size();
                header.difference = Some(DifferenceHeader {
                    plane,
                    bit_depth: first.bit_depth,
                    display: shown,
                    width: rendered.width,
                    height: rendered.height,
                    frame_width: u32::try_from(width).unwrap_or(u32::MAX),
                    frame_height: u32::try_from(height).unwrap_or(u32::MAX),
                    view: rendered.view,
                });
                pixels = rendered.pixels;
            }
        }
        Ok((header, pixels))
    }

    pub(super) fn pair_sample(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        grain: GrainPolicy,
        point: SamplePoint,
        difference: bool,
    ) -> Outcome<()> {
        let mut opened = [false; 2];
        let outcome = self.pair_sample_of(context, sides, grain, point, difference, &mut opened);
        self.finish(context, sides, opened, outcome, |(a, b, difference)| {
            context.event(Event::CompareSample {
                generation: context.generation,
                point,
                a,
                b,
                difference,
            });
        })
    }

    fn pair_sample_of(
        &mut self,
        context: &Context<'_>,
        sides: &Sides,
        grain: GrainPolicy,
        point: SamplePoint,
        difference: bool,
        opened: &mut [bool; 2],
    ) -> Outcome<(Option<u16>, Option<u16>, Option<i32>)> {
        if sides.iter().all(Option::is_none) {
            return Err(invalid("The row names no side."));
        }
        if difference && sides.iter().any(Option::is_none) {
            return Err(invalid("A difference needs both sides."));
        }
        check_reference_side(sides)?;
        self.release_unnamed(sides);
        self.hold_sides(context, sides, grain, opened)?;
        let value = |side: Side| -> Outcome<Option<u16>> {
            if sides[side as usize].is_none() {
                return Ok(None);
            }
            let frame = self.pair.frame(side)?;
            let plane = frame
                .plane(point.plane)
                .ok_or_else(|| incomparable("A side has no selected plane."))?;
            plane.sample(point.x, point.y).map(Some).ok_or_else(|| {
                Stopped::unavailable(
                    PictureFailure::OutOfRange,
                    format!("Side {side}: The sample coordinate is outside the visible plane."),
                )
            })
        };
        let (a, b) = (value(Side::A)?, value(Side::B)?);
        let difference = if difference {
            self.pair.check_reference_domains()?;
            let first = self.pair.frame(Side::A)?;
            let second = self.pair.frame(Side::B)?;
            let (minuend, subtrahend) = planes(&first, &second, point.plane)?;
            picture::difference(minuend, subtrahend, point.x, point.y)
        } else {
            None
        };
        Ok((a, b, difference))
    }

    /// Plays comparison rows continuously along `request.mapping` using one
    /// [`PairScheduler`] presentation clock, reusing open targets, caches, and
    /// the bounded two-frame [`Pair`] buffer.
    pub(super) fn pair_play(
        &mut self,
        context: &Context<'_>,
        request: &ComparePlayRequest,
        summary: &mut PlaySummary,
    ) -> Outcome<()> {
        let played = self.run_pair_play(context, request, summary);
        self.release_references();
        match played {
            Ok(reason) => {
                if !context.shared.lock().closed {
                    context.event(Event::ComparePlaybackEnded {
                        generation: context.generation,
                        row: summary.last_row,
                        reason,
                        displayed: summary.displayed,
                        dropped: summary.dropped,
                    });
                }
                Ok(())
            }
            Err(Stopped::Superseded) => {
                if !context.shared.lock().closed {
                    context.event(Event::ComparePlaybackEnded {
                        generation: context.generation,
                        row: summary.last_row,
                        reason: PairPlaybackEndReason::Stopped,
                        displayed: summary.displayed,
                        dropped: summary.dropped,
                    });
                }
                Ok(())
            }
            Err(error @ Stopped::Unavailable(..)) => Err(error),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn run_pair_play(
        &mut self,
        context: &Context<'_>,
        request: &ComparePlayRequest,
        summary: &mut PlaySummary,
    ) -> Outcome<PairPlaybackEndReason> {
        let display = Display {
            planar: false,
            view: request.view,
            size: request.size,
            options: PictureOptions {
                surface: request.surface,
                grain: request.grain,
            },
        };
        display.check_view()?;
        let both_check: Sides = [
            Some(PairedOutput {
                target: request.a.clone(),
                ordinal: 0,
            }),
            Some(PairedOutput {
                target: request.b.clone(),
                ordinal: 0,
            }),
        ];
        check_reference_side(&both_check)?;
        if let PairContent::Difference { display: shown } = request.content {
            if display.plane().is_none() {
                return Err(invalid("A difference needs both sides and a native plane."));
            }
            if !shown.is_valid() {
                return Err(invalid("The amplification is outside the allowed range."));
            }
            if request.policy.tail != UnmatchedTailPolicy::StopBeforeUnmatched {
                return Err(invalid(
                    "Difference playback must stop before unmatched rows.",
                ));
            }
        }
        let schedule = PairSchedule::new(
            request.mapping.clone(),
            request.clock_a.clone(),
            request.clock_b.clone(),
            request.basis,
            request.assumed_rate,
            request.policy,
        )
        .map_err(invalid)?;
        if request.from >= schedule.rows() {
            return Err(out_of_range(request.from, Some(schedule.rows())));
        }
        if !schedule.is_playable(request.from) {
            return Err(invalid(
                "One side has no picture in this row. Studio computes no difference for it.",
            ));
        }

        let started = Instant::now();
        let mut scheduler =
            PairScheduler::new(context.generation, schedule, request.from, Duration::ZERO);
        // One scoped deadline watcher wakes once per overdue side decode via
        // Condvar (zero busy polling) so slow decodes emit Buffering live.
        let watcher = DeadlineWatch::default();
        let shared = context.shared;
        let (serial, request_id, generation) =
            (context.serial, context.request_id, context.generation);
        thread::scope(|scope| {
            let guard = scope.spawn(|| watcher.run(shared, serial, request_id, generation));
            let finish = WatcherFinish(&watcher);
            let outcome = self.run_pair_play_loop(
                context,
                request,
                display,
                started,
                &mut scheduler,
                summary,
                &watcher,
            );
            drop(finish);
            let _ = guard.join();
            outcome
        })
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn run_pair_play_loop(
        &mut self,
        context: &Context<'_>,
        request: &ComparePlayRequest,
        display: Display,
        started: Instant,
        scheduler: &mut PairScheduler,
        summary: &mut PlaySummary,
        watcher: &DeadlineWatch,
    ) -> Outcome<PairPlaybackEndReason> {
        // Bounded to one pair so a final skipped row can be verified and
        // flushed if EOF or a runtime side refusal follows immediately.
        let mut last_skipped: Option<SkippedRow> = None;
        let mut last_status: Option<PairPlaybackState> = None;

        loop {
            context.check()?;
            let fetches = scheduler.next_fetches();
            if fetches.is_empty() {
                let reason = scheduler
                    .ended()
                    .unwrap_or(PairPlaybackEndReason::EndOfMapping);
                if let Some(skipped) = last_skipped.take() {
                    self.flush_skipped(context, scheduler, summary, skipped)?;
                }
                return Ok(reason);
            }

            let row = fetches[0].row;
            let Some(position) = scheduler.schedule().mapping().row(row) else {
                return Ok(PairPlaybackEndReason::EndOfMapping);
            };
            let sides: Sides = [
                position.a.map(|ordinal| PairedOutput {
                    target: request.a.clone(),
                    ordinal,
                }),
                position.b.map(|ordinal| PairedOutput {
                    target: request.b.clone(),
                    ordinal,
                }),
            ];
            let row_due = started.checked_add(scheduler.due_for(row)).ok_or_else(|| {
                invalid("The presentation timestamp offset is too large to schedule.")
            })?;

            if let SchedulerStep::Buffering {
                row: buf_row,
                waiting_for,
            } = scheduler.on_timer(started.elapsed())
            {
                let state = PairPlaybackState::Buffering { waiting_for };
                if last_status != Some(state) {
                    context.compare_status(
                        buf_row,
                        state,
                        scheduler.displayed(),
                        scheduler.dropped(),
                    );
                    last_status = Some(state);
                }
            }

            let mut opened = [false; 2];
            let built = self.build_play_row(
                context,
                scheduler,
                started,
                row_due,
                &fetches,
                &sides,
                request.content,
                display,
                &mut opened,
                &mut last_status,
                watcher,
            );
            watcher.clear();

            let (header, pixels, mut step) = match built {
                Ok(RowOutcome::Ready(header, pixels, step)) => (header, pixels, step),
                Ok(RowOutcome::PartialRefused(header, pixels)) => {
                    // Check file identity first; SourceChanged wins over refusal.
                    let unverified = self.verify_opened(&sides, opened)?;
                    context.check()?;
                    if let Some(stopped) = unverified {
                        return Err(stopped);
                    }
                    // Honor the row's scheduled presentation deadline so a
                    // partial row does not cut short the preceding aligned row.
                    if !context.wait_until(row_due) {
                        return Err(Stopped::Superseded);
                    }
                    let unverified = self.verify_opened(&sides, opened)?;
                    context.check()?;
                    if let Some(stopped) = unverified {
                        return Err(stopped);
                    }
                    context.pair(header, pixels, row == request.from);
                    *summary = PlaySummary {
                        last_row: Some(row),
                        displayed: scheduler.displayed().saturating_add(1),
                        dropped: scheduler.dropped(),
                    };
                    return Ok(PairPlaybackEndReason::SideRefused);
                }
                Ok(RowOutcome::AbortedRefused(code, message)) => {
                    let unverified = self.verify_opened(&sides, opened)?;
                    context.check()?;
                    if let Some(stopped) = unverified {
                        return Err(stopped);
                    }
                    if summary.displayed == 0 {
                        return Err(Stopped::Unavailable(code, message));
                    }
                    if let Some(skipped) = last_skipped.take() {
                        self.flush_skipped(context, scheduler, summary, skipped)?;
                    }
                    return Ok(PairPlaybackEndReason::SideRefused);
                }
                Err(Stopped::Superseded) => return Err(Stopped::Superseded),
                Err(error) => {
                    // Ensure SourceChanged on an opened side wins over any other refusal.
                    let _ = self.verify_opened(&sides, opened)?;
                    return Err(error);
                }
            };

            let unverified = self.verify_opened(&sides, opened)?;
            context.check()?;
            if let Some(stopped) = unverified {
                return Err(stopped);
            }

            if let SchedulerStep::WaitUntil { due, .. } = step {
                let deadline = started.checked_add(due).ok_or_else(|| {
                    invalid("The presentation timestamp offset is too large to schedule.")
                })?;
                if !context.wait_until(deadline) {
                    return Err(Stopped::Superseded);
                }
                let unverified = self.verify_opened(&sides, opened)?;
                context.check()?;
                if let Some(stopped) = unverified {
                    return Err(stopped);
                }
                step = scheduler.on_timer(started.elapsed());
            }

            match step {
                SchedulerStep::Present { row, .. } => {
                    last_skipped = None;
                    context.pair(header, pixels, row == request.from);
                    *summary = PlaySummary {
                        last_row: Some(row),
                        displayed: scheduler.displayed(),
                        dropped: scheduler.dropped(),
                    };
                    if last_status != Some(PairPlaybackState::Playing) {
                        context.compare_status(
                            row,
                            PairPlaybackState::Playing,
                            summary.displayed,
                            summary.dropped,
                        );
                        last_status = Some(PairPlaybackState::Playing);
                    }
                }
                SchedulerStep::DropLate { row, .. } => {
                    last_skipped = Some(SkippedRow {
                        row,
                        sides,
                        opened,
                        header,
                        pixels,
                    });
                    *summary = PlaySummary {
                        last_row: scheduler.last_shown_row(),
                        displayed: scheduler.displayed(),
                        dropped: scheduler.dropped(),
                    };
                    context.compare_status(
                        row,
                        PairPlaybackState::Playing,
                        summary.displayed,
                        summary.dropped,
                    );
                    last_status = Some(PairPlaybackState::Playing);
                }
                SchedulerStep::Ended { reason, .. } => return Ok(reason),
                _ => {
                    return Err(invalid(
                        "The paired playback scheduler returned an unexpected state.",
                    ));
                }
            }
        }
    }

    /// Re-verifies the opened sides of a retained late row before publishing it.
    /// Reports `SourceChanged` immediately if either file changed; skips
    /// publishing if verification is refused without proving a change.
    fn flush_skipped(
        &mut self,
        context: &Context<'_>,
        scheduler: &mut PairScheduler,
        summary: &mut PlaySummary,
        skipped: SkippedRow,
    ) -> Outcome<()> {
        let unverified = self.verify_opened(&skipped.sides, skipped.opened)?;
        context.check()?;
        if unverified.is_some() {
            return Ok(());
        }
        context.pair(skipped.header, skipped.pixels, false);
        scheduler.record_flushed_skipped(skipped.row);
        *summary = PlaySummary {
            last_row: scheduler.last_shown_row(),
            displayed: scheduler.displayed(),
            dropped: scheduler.dropped(),
        };
        Ok(())
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn build_play_row(
        &mut self,
        context: &Context<'_>,
        scheduler: &mut PairScheduler,
        started: Instant,
        row_due: Instant,
        fetches: &[SideFetch],
        sides: &Sides,
        kind: PairContent,
        display: Display,
        opened: &mut [bool; 2],
        last_status: &mut Option<PairPlaybackState>,
        watcher: &DeadlineWatch,
    ) -> Outcome<RowOutcome> {
        let row = fetches[0].row;
        self.release_unnamed(sides);
        let mut final_step = SchedulerStep::WaitingForPartner;
        match kind {
            PairContent::Sides => {
                let mut header = PairHeader {
                    generation: context.generation,
                    row: Some(row),
                    a: None,
                    b: None,
                    difference: None,
                    refused: [None, None],
                };
                let mut side_pixels: [Option<Vec<u8>>; 2] = [None, None];
                let mut first_refusal: Option<(PictureFailure, String)> = None;
                for fetch in fetches {
                    context.check()?;
                    watcher.arm(
                        row,
                        row_due,
                        WaitingSide::of(fetch.side),
                        scheduler.displayed(),
                        scheduler.dropped(),
                    );
                    #[cfg(test)]
                    BEFORE_PLAY_SIDE.with_borrow_mut(|hook| {
                        if let Some(hook) = hook.as_mut() {
                            hook(fetch.side, fetch.ordinal);
                        }
                    });
                    let Some(output) = sides[fetch.side as usize].as_ref() else {
                        watcher.clear();
                        continue;
                    };
                    let picture = self.side_picture(context, fetch.side, output, display, opened);
                    let notified_buffering = watcher.clear();
                    if notified_buffering {
                        *last_status = Some(PairPlaybackState::Buffering {
                            waiting_for: WaitingSide::of(fetch.side),
                        });
                    }
                    match self.of_side(fetch.side, picture) {
                        Ok((pic_header, bytes)) => {
                            let pic = Some(Box::new(pic_header));
                            match fetch.side {
                                Side::A => header.a = pic,
                                Side::B => header.b = pic,
                            }
                            side_pixels[fetch.side as usize] = Some(bytes);
                            if first_refusal.is_none() {
                                let step = scheduler.on_side_ready(
                                    fetch.generation,
                                    fetch.side,
                                    fetch.ordinal,
                                    started.elapsed(),
                                );
                                if let SchedulerStep::Buffering {
                                    row: buf_row,
                                    waiting_for,
                                } = step
                                {
                                    let state = PairPlaybackState::Buffering { waiting_for };
                                    if *last_status != Some(state) {
                                        context.compare_status(
                                            buf_row,
                                            state,
                                            scheduler.displayed(),
                                            scheduler.dropped(),
                                        );
                                        *last_status = Some(state);
                                    }
                                }
                                final_step = step;
                            }
                        }
                        Err(Stopped::Superseded) => return Err(Stopped::Superseded),
                        Err(changed @ Stopped::Unavailable(PictureFailure::SourceChanged, _)) => {
                            return Err(changed);
                        }
                        Err(Stopped::Unavailable(code, message)) => {
                            if first_refusal.is_none() {
                                let _ = scheduler.on_side_refused(
                                    fetch.generation,
                                    fetch.side,
                                    fetch.ordinal,
                                );
                                first_refusal = Some((code, message.clone()));
                            }
                            header.refused[fetch.side as usize] =
                                Some(SideRefusal { code, message });
                        }
                    }
                }
                let mut pixels = Vec::new();
                for bytes in side_pixels.into_iter().flatten() {
                    pixels.extend_from_slice(&bytes);
                }
                if let Some((code, message)) = first_refusal {
                    if header.a.is_some() || header.b.is_some() {
                        return Ok(RowOutcome::PartialRefused(header, pixels));
                    }
                    return Ok(RowOutcome::AbortedRefused(code, message));
                }
                Ok(RowOutcome::Ready(header, pixels, final_step))
            }
            PairContent::Difference { display: shown } => {
                let Some(plane) = display.plane() else {
                    return Err(invalid("A difference needs both sides and a native plane."));
                };
                for fetch in fetches {
                    context.check()?;
                    watcher.arm(
                        row,
                        row_due,
                        WaitingSide::of(fetch.side),
                        scheduler.displayed(),
                        scheduler.dropped(),
                    );
                    #[cfg(test)]
                    BEFORE_PLAY_SIDE.with_borrow_mut(|hook| {
                        if let Some(hook) = hook.as_mut() {
                            hook(fetch.side, fetch.ordinal);
                        }
                    });
                    let Some(output) = sides[fetch.side as usize].as_ref() else {
                        watcher.clear();
                        continue;
                    };
                    let held =
                        self.hold(context, fetch.side, output, display.options.grain, opened);
                    let notified_buffering = watcher.clear();
                    if notified_buffering {
                        *last_status = Some(PairPlaybackState::Buffering {
                            waiting_for: WaitingSide::of(fetch.side),
                        });
                    }
                    match self.of_side(fetch.side, held) {
                        Ok(()) => {
                            let step = scheduler.on_side_ready(
                                fetch.generation,
                                fetch.side,
                                fetch.ordinal,
                                started.elapsed(),
                            );
                            if let SchedulerStep::Buffering {
                                row: buf_row,
                                waiting_for,
                            } = step
                            {
                                let state = PairPlaybackState::Buffering { waiting_for };
                                if *last_status != Some(state) {
                                    context.compare_status(
                                        buf_row,
                                        state,
                                        scheduler.displayed(),
                                        scheduler.dropped(),
                                    );
                                    *last_status = Some(state);
                                }
                            }
                            final_step = step;
                        }
                        Err(Stopped::Superseded) => return Err(Stopped::Superseded),
                        Err(changed @ Stopped::Unavailable(PictureFailure::SourceChanged, _)) => {
                            return Err(changed);
                        }
                        Err(Stopped::Unavailable(code, message)) => {
                            let _ = scheduler.on_side_refused(
                                fetch.generation,
                                fetch.side,
                                fetch.ordinal,
                            );
                            return Ok(RowOutcome::AbortedRefused(code, message));
                        }
                    }
                }
                self.pair.check_reference_domains()?;
                let first = self.pair.frame(Side::A)?;
                let second = self.pair.frame(Side::B)?;
                let (minuend, subtrahend) = planes(&first, &second, plane)?;
                let rendered = picture::render_difference(
                    minuend,
                    subtrahend,
                    first.bit_depth,
                    shown,
                    display.view,
                    display.size,
                )
                .ok_or_else(|| incomparable("The planes of the sides have different sizes."))?;
                let (width, height) = minuend.size();
                let header = PairHeader {
                    generation: context.generation,
                    row: Some(row),
                    a: None,
                    b: None,
                    difference: Some(DifferenceHeader {
                        plane,
                        bit_depth: first.bit_depth,
                        display: shown,
                        width: rendered.width,
                        height: rendered.height,
                        frame_width: u32::try_from(width).unwrap_or(u32::MAX),
                        frame_height: u32::try_from(height).unwrap_or(u32::MAX),
                        view: rendered.view,
                    }),
                    refused: [None, None],
                };
                Ok(RowOutcome::Ready(header, rendered.pixels, final_step))
            }
        }
    }
}

struct SkippedRow {
    row: u64,
    sides: Sides,
    opened: [bool; 2],
    header: PairHeader,
    pixels: Vec<u8>,
}

#[derive(Default)]
struct WatchState {
    active: Option<ArmedWatch>,
    notified: bool,
    done: bool,
}

#[derive(Clone, Copy)]
struct ArmedWatch {
    row: u64,
    due: Instant,
    waiting_for: WaitingSide,
    displayed: u64,
    dropped: u64,
}

/// Condvar-backed deadline watcher for one `ComparePlay` run.
/// Sleeps until the active side decode passes its presentation deadline, then
/// emits one coalesced `Buffering` status without busy polling.
#[derive(Default)]
struct DeadlineWatch {
    state: Mutex<WatchState>,
    changed: Condvar,
}

impl DeadlineWatch {
    fn arm(&self, row: u64, due: Instant, waiting_for: WaitingSide, displayed: u64, dropped: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active = Some(ArmedWatch {
            row,
            due,
            waiting_for,
            displayed,
            dropped,
        });
        state.notified = false;
        drop(state);
        self.changed.notify_one();
    }

    fn clear(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active = None;
        let notified = std::mem::take(&mut state.notified);
        drop(state);
        self.changed.notify_one();
        notified
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active = None;
        state.done = true;
        drop(state);
        self.changed.notify_one();
    }

    fn run(&self, shared: &super::Shared, serial: u64, request_id: u64, generation: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.done {
                return;
            }
            let Some(watch) = state.active else {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            if state.notified {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let left = watch.due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                state.notified = true;
                // Keep `state` locked while publishing so `clear()` cannot
                // overtake an in-flight Buffering status with a later Playing
                // status for the same row. `Shared::compare_status` never
                // acquires `DeadlineWatch::state`.
                shared.compare_status(
                    serial,
                    request_id,
                    generation,
                    watch.row,
                    PairPlaybackState::Buffering {
                        waiting_for: watch.waiting_for,
                    },
                    watch.displayed,
                    watch.dropped,
                );
            } else {
                state = self
                    .changed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }
}

struct WatcherFinish<'a>(&'a DeadlineWatch);

impl Drop for WatcherFinish<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

enum RowOutcome {
    Ready(PairHeader, Vec<u8>, SchedulerStep),
    PartialRefused(PairHeader, Vec<u8>),
    AbortedRefused(PictureFailure, String),
}
