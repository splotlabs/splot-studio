// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One native canvas per preview process. Bind the cache to the verified open.

use studio_domain::preview::{
    CanvasKey, ColorBasis, ColorMatrix, GrainPolicy, PictureFailure, PictureHeader, PictureOrigin,
    PictureTarget, SamplePoint,
};
use studio_domain::protocol::Event;

use super::{Context, Display, Entry, Outcome, Previews, Stopped, Target, open, render_surface};
use crate::inspect::layers::canvas::{self, Image};

/// A canvas states no colors of its own.
const BASIS: ColorBasis = ColorBasis {
    matrix: ColorMatrix::Bt709,
    assumed: true,
};

pub(super) struct Retained {
    pub(super) opening: u64,
    key: CanvasKey,
    image: Image,
}

fn invalid() -> Stopped {
    Stopped::unavailable(
        PictureFailure::InvalidRequest,
        "Select a verified document canvas without film grain.",
    )
}

fn planes() -> Stopped {
    Stopped::unavailable(PictureFailure::Unreadable, "The canvas planes are invalid.")
}

pub(super) fn show(
    cached: &mut Option<Retained>,
    context: &Context<'_>,
    entry: &mut Entry,
    key: CanvasKey,
    display: Display,
) -> Outcome<()> {
    let (PictureTarget::Document { selection, .. }, Target::Result(open)) =
        (&entry.key, &mut entry.target)
    else {
        return Err(invalid());
    };
    if display.options.grain != GrainPolicy::Skip {
        return Err(invalid());
    }
    if cached
        .as_ref()
        .is_none_or(|c| c.opening != entry.opening || c.key != key)
    {
        *cached = None;
        let (file, len) = open.replay_file()?;
        let image = canvas::render(file, len, *selection, key, &|| context.superseded());
        context.check()?;
        open.check()?;
        *cached = Some(Retained {
            opening: entry.opening,
            key,
            image: image
                .map_err(|reason| Stopped::unavailable(PictureFailure::Unsupported, reason))?,
        });
    }
    let image = &cached.as_ref().ok_or_else(planes)?.image;
    let frame = image.frame().ok_or_else(planes)?;
    let (rendered, (width, height), basis) = render_surface(&frame, display, None, || Ok(BASIS))?;
    context.check()?;
    open.check()?;
    context.picture(
        PictureHeader {
            planar: false,
            generation: context.generation,
            origin: PictureOrigin::Canvas(key),
            frame: 0,
            output: None,
            options: display.options,
            document_info: Some(Box::new(image.info)),
            time: None,
            frame_count: None,
            width: rendered.width,
            height: rendered.height,
            frame_width: u32::try_from(width).map_err(|_| planes())?,
            frame_height: u32::try_from(height).map_err(|_| planes())?,
            view: rendered.view,
            basis,
        },
        rendered.pixels,
    );
    Ok(())
}

impl Previews {
    pub(super) fn canvas_sample(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        key: CanvasKey,
        point: SamplePoint,
    ) -> Outcome<()> {
        if !matches!(target, PictureTarget::Document { .. }) {
            return Err(invalid());
        }
        let entry = open(&mut self.targets, &mut self.cache, target, context)?;
        let image = &self
            .canvas
            .as_ref()
            .filter(|c| c.opening == entry.opening && c.key == key)
            .ok_or_else(|| {
                Stopped::unavailable(
                    PictureFailure::Unreadable,
                    "Show the canvas again before you select a sample.",
                )
            })?
            .image;
        let color = image
            .frame()
            .and_then(|frame| frame.color(point, Some(BASIS)))
            .ok_or_else(|| {
                Stopped::unavailable(
                    PictureFailure::OutOfRange,
                    "The coordinate is outside the canvas plane.",
                )
            })?;
        let inputs = image
            .inputs(point)
            .map_err(|reason| Stopped::unavailable(PictureFailure::Unreadable, reason))?;
        context.check()?;
        entry.target.check_document()?;
        context.event(Event::CanvasSample {
            generation: context.generation,
            key,
            point,
            color,
            inputs,
        });
        Ok(())
    }
}

use studio_domain::compare::{
    Compatibility, Side,
    canvas::{CanvasReading, CanvasRequest},
    compare_sample_domains,
};

fn check_name(
    request: &CanvasRequest,
    file: &mut Option<studio_domain::job::WirePath>,
) -> Outcome<()> {
    let PictureTarget::Document { path, .. } = &request.target else {
        return Err(invalid());
    };
    crate::source::still_names(path, Some(&request.file)).map_err(|now| {
        *file = now;
        Stopped::unavailable(PictureFailure::SourceChanged, crate::source::RETARGETED)
    })
}

fn read(
    context: &Context<'_>,
    request: &CanvasRequest,
    point: SamplePoint,
    file: &mut Option<studio_domain::job::WirePath>,
) -> Outcome<(Target, CanvasReading)> {
    let mut verified = request.target.clone();
    let PictureTarget::Document {
        path,
        selection,
        digest,
        fingerprint,
        ..
    } = &mut verified
    else {
        return Err(invalid());
    };
    if digest.bytes != fingerprint.len {
        return Err(invalid());
    }
    let selection = *selection;
    check_name(request, file)?;
    path.clone_from(&request.file);
    let mut target = Target::open(&verified, context)?;
    let Target::Result(open) = &mut target else {
        return Err(invalid());
    };
    let (file, len) = open.replay_file()?;
    let result = canvas::render(file, len, selection, request.key, &|| context.superseded())
        .and_then(|image| image.reading(request.key, point));
    context.check()?;
    target.check_document()?;
    Ok((
        target,
        result.map_err(|why| Stopped::unavailable(PictureFailure::Unsupported, why))?,
    ))
}

/// Keep both verified handles until publication, but only one decoded group at a time.
pub(super) fn compare(
    context: &Context<'_>,
    sides: &[CanvasRequest; 2],
    point: SamplePoint,
    failed: &mut Option<Side>,
    files: &mut super::SideFiles,
) -> Outcome<()> {
    *failed = Some(Side::A);
    let (left, a) = read(context, &sides[0], point, &mut files[0])?;
    *failed = Some(Side::B);
    let (right, b) = read(context, &sides[1], point, &mut files[1])?;
    for (side, target) in [(Side::A, &left), (Side::B, &right)] {
        *failed = Some(side);
        check_name(&sides[side as usize], &mut files[side as usize])?;
        target.check_document()?;
    }
    *failed = None;
    if let Compatibility::Refused { .. } =
        compare_sample_domains(Some(a.domain), Some(b.domain), GrainPolicy::Skip)
    {
        return Err(Stopped::unavailable(
            PictureFailure::Unsupported,
            "The canvas size, depth, chroma or color interpretation differs.",
        ));
    }
    context.check()?;
    context.event(Event::ComparedCanvases {
        generation: context.generation,
        point,
        readings: Box::new([a, b]),
    });
    Ok(())
}
