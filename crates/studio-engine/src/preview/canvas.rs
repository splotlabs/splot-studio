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

pub(super) struct Retained {
    pub(super) document: u64,
    opening: u64,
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
    let (
        PictureTarget::Document {
            document,
            selection,
            ..
        },
        Target::Result(open),
    ) = (&entry.key, &mut entry.target)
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
        let (file, len) = open.canvas_file()?;
        let image = canvas::render(file, len, *selection, key, &|| context.superseded());
        context.check()?;
        open.check()?;
        *cached = Some(Retained {
            document: *document,
            opening: entry.opening,
            key,
            image: image
                .map_err(|reason| Stopped::unavailable(PictureFailure::Unsupported, reason))?,
        });
    }
    let image = &cached.as_ref().ok_or_else(planes)?.image;
    let frame = image.frame().ok_or_else(planes)?;
    let (rendered, (width, height), basis) = render_surface(&frame, display, || {
        Ok(ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: true,
        })
    })?;
    context.check()?;
    open.check()?;
    context.picture(
        PictureHeader {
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
        let value = image
            .frame()
            .and_then(|frame| frame.plane(point.plane))
            .and_then(|plane| plane.sample(point.x, point.y))
            .ok_or_else(|| {
                Stopped::unavailable(
                    PictureFailure::OutOfRange,
                    "The coordinate is outside the canvas plane.",
                )
            })?;
        let source = image
            .source(point)
            .map_err(|reason| Stopped::unavailable(PictureFailure::Unreadable, reason))?;
        context.check()?;
        entry.target.check_document()?;
        context.event(Event::CanvasSample {
            generation: context.generation,
            key,
            point,
            value,
            source,
        });
        Ok(())
    }
}
