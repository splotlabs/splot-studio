// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Retain one canvas and its map. Keep native input pictures only for a verified alpha pair.

use splot_decode::{
    AtlasCompositor, AtlasLayout, AtlasSampleSource, AtlasSourceMap, Picture, PictureSamples,
    PixelFormat, PlaneId,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{
    CanvasInputs, CanvasSource, DocumentPictureInfo, SamplePlane, SamplePoint, SampleRect,
};

use super::{Group, limits};
use crate::picture::{Frame, Plane, Samples};

enum Data {
    Eight(Vec<u8>),
    Ten(Vec<u16>),
}

struct Native {
    data: Data,
    rect: SampleRect,
}

impl Native {
    fn copy(samples: PictureSamples<'_>) -> Result<Self, String> {
        fn copy<T: Copy>(values: &[T]) -> Result<Vec<T>, String> {
            let mut out = Vec::new();
            out.try_reserve_exact(values.len())
                .map_err(|e| e.to_string())?;
            out.extend_from_slice(values);
            Ok(out)
        }
        let (data, rect, stride) = match samples {
            PictureSamples::Eight(p) => (
                Data::Eight(copy(p.samples())?),
                p.visible_rect(),
                p.stride_samples(),
            ),
            PictureSamples::Ten(p) => (
                Data::Ten(copy(p.samples())?),
                p.visible_rect(),
                p.stride_samples(),
            ),
        };
        if rect.x() != 0 || rect.y() != 0 || stride != rect.width() {
            return Err("The canvas plane is not packed.".into());
        }
        let rect = SampleRect {
            x: 0,
            y: 0,
            width: u32::try_from(rect.width()).map_err(|e| e.to_string())?,
            height: u32::try_from(rect.height()).map_err(|e| e.to_string())?,
        };
        Ok(Self { data, rect })
    }

    fn plane(&self) -> Option<Plane<'_>> {
        let samples = match &self.data {
            Data::Eight(p) => Samples::Narrow(p),
            Data::Ten(p) => Samples::Wide(p),
        };
        let width = usize::try_from(self.rect.width).ok()?;
        Plane::new(
            samples,
            0,
            width,
            width,
            usize::try_from(self.rect.height).ok()?,
        )
    }
}

struct Input {
    output: u64,
    coded: u64,
    display: u64,
    layers: DecodeLayers,
    native: Option<Picture>,
}

pub(crate) struct Image {
    planes: [Native; 3],
    map: AtlasSourceMap,
    inputs: Vec<Input>,
    pub(crate) info: DocumentPictureInfo,
}

impl Image {
    pub(super) fn compose(
        group: Group,
        layout: &AtlasLayout,
        pts: i64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        let info = group
            .qualified(layout)
            .ok_or("This canvas configuration is unsupported.")?;
        let alpha = info.segments.iter().any(|s| s.alpha_segment_flag);
        let selected: Vec<_> = group
            .pictures
            .into_iter()
            .filter(|(_, p)| super::belongs(info, p))
            .collect();
        let pictures: Vec<_> = selected.iter().map(|(_, p)| p).collect();
        let mut compositor = AtlasCompositor::new(limits());
        let (canvas, map) = compositor
            .compose_with_inputs(layout, pts, &pictures)
            .map_err(|e| e.to_string())?;
        let copy = |id| {
            if cancelled() {
                return Err("Canvas rendering stopped.".into());
            }
            Native::copy(
                canvas
                    .plane(id)
                    .ok_or("The canvas has no selected plane.")?,
            )
        };
        let planes = [copy(PlaneId::Y)?, copy(PlaneId::U)?, copy(PlaneId::V)?];
        let y = planes[0].rect;
        let info = DocumentPictureInfo {
            bit_depth: canvas.bit_depth().bits(),
            chroma: match canvas.pixel_format() {
                PixelFormat::Monochrome => return Err("The canvas has no chroma.".into()),
                PixelFormat::Yuv420 => ChromaLayout::Yuv420,
                PixelFormat::Yuv422 => ChromaLayout::Yuv422,
                PixelFormat::Yuv444 => ChromaLayout::Yuv444,
            },
            coded_width: y.width,
            coded_height: y.height,
            y,
            u: Some(planes[1].rect),
            v: Some(planes[2].rect),
            color: None,
            chroma_position: None,
            film_grain: false,
        };
        let inputs = selected
            .into_iter()
            .map(|(output, picture)| {
                let p = picture.provenance();
                Input {
                    output,
                    coded: p.coded.user_data + p.coded.offset.get(),
                    display: p.display.user_data + p.display.offset.get(),
                    layers: DecodeLayers {
                        extended: picture.extended_layer_id().get(),
                        embedded: picture.embedded_layer_id().get(),
                        temporal: picture.temporal_layer_id().get(),
                    },
                    native: alpha.then_some(picture),
                }
            })
            .collect();
        Ok(Self {
            planes,
            map,
            inputs,
            info,
        })
    }

    pub(crate) fn frame(&self) -> Option<Frame<'_>> {
        Some(Frame {
            luma: self.planes[0].plane()?,
            chroma: Some([self.planes[1].plane()?, self.planes[2].plane()?]),
            bit_depth: self.info.bit_depth,
        })
    }

    pub(crate) fn inputs(&self, point: SamplePoint) -> Result<CanvasInputs, String> {
        let plane = match point.plane {
            SamplePlane::Y => PlaneId::Y,
            SamplePlane::U => PlaneId::U,
            SamplePlane::V => PlaneId::V,
        };
        let mut layers = self
            .map
            .inputs(plane, point.x, point.y)
            .map_err(|e| e.to_string())?;
        let Some(layer) = layers.next() else {
            return Ok(CanvasInputs::Background);
        };
        if layers.next().is_some() {
            return Err("The sample has more than one texture.".into());
        }
        let (texture, input) = self.source(layer.texture, point.plane)?;
        let Some(alpha) = layer.alpha else {
            return Ok(CanvasInputs::Single { source: texture });
        };
        let (mask, weight) = self.source(alpha, SamplePlane::Y)?;
        Ok(CanvasInputs::Blend {
            texture,
            texture_value: input.sample(texture.point)?,
            mask,
            mask_value: weight.sample(mask.point)?,
            background: self.map.background(plane),
        })
    }

    fn source(
        &self,
        source: AtlasSampleSource,
        plane: SamplePlane,
    ) -> Result<(CanvasSource, &Input), String> {
        let input = self
            .inputs
            .get(source.picture_index)
            .ok_or("The input picture is unavailable.")?;
        Ok((
            CanvasSource {
                segment: u32::try_from(source.segment_index).map_err(|e| e.to_string())?,
                output: input.output,
                coded: input.coded,
                display: input.display,
                layers: input.layers,
                point: SamplePoint {
                    plane,
                    x: source.x,
                    y: source.y,
                },
            },
            input,
        ))
    }
}

impl Input {
    fn sample(&self, point: SamplePoint) -> Result<u16, String> {
        self.native
            .as_ref()
            .and_then(crate::stream::frame)
            .and_then(|frame| frame.plane(point.plane)?.sample(point.x, point.y))
            .ok_or_else(|| "The blend input is unavailable.".into())
    }
}
