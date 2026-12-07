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

use studio_domain::compare::{
    DifferenceHeader, PairContent, PairHeader, PairedOutput, SampleDomain, Side, SideRefusal,
};
use studio_domain::preview::{
    GrainPolicy, PictureFailure, PictureHeader, PictureOptions, PictureTarget, SamplePlane,
    SamplePoint,
};
use studio_domain::protocol::{Command, Event};

use super::{
    Context, Decoded, Display, Outcome, Previews, Request, Stopped, Target, open_for, render,
};
use crate::picture::{self, Frame};

/// The outputs of side A and side B in one row.
pub(super) type Sides = [Option<PairedOutput>; 2];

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
                view,
                size,
                options: PictureOptions { surface, grain },
            },
        }),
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

#[cfg(test)]
std::thread_local! {
    pub(super) static BEFORE_OPEN: std::cell::RefCell<Option<Change>> =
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
        let mut unverified = None;
        // A side that did not open has no file to check. Its refusal stays.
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
            context.pair(header, pixels);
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
}
