// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A small region of the accepted display buffer. The native sample comes
//! from a separate engine read. Never recover a sample from RGB.

use std::fmt::Write as _;

use studio_domain::preview::PictureView;

use super::{SampleLocation, escape, sha256};
use crate::preview::Preview;

const EDGE: usize = 32;

#[derive(Debug)]
pub(crate) struct Crop {
    pub(crate) rgb: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) caption: String,
}

impl Crop {
    pub(super) fn capture(preview: &Preview, sample: SampleLocation) -> Option<Self> {
        let view = preview.view();
        let picture = view.picture?;
        let header = &picture.header;
        let (w, h) = (usize::from(header.width), usize::from(header.height));
        let point = sample.point;
        // Zoom is a paint transform. The accepted buffer still contains
        // one pixel per visible plane sample. Fit can rescale both axes.
        let (x, y) = match header.view {
            PictureView::Fit => (
                project(point.x, header.frame_width, w)?,
                project(point.y, header.frame_height, h)?,
            ),
            PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => (
                usize::try_from(point.x.checked_sub(x)?).ok()?,
                usize::try_from(point.y.checked_sub(y)?).ok()?,
            ),
        };
        if x >= w || y >= h {
            return None;
        }
        let (width, height) = (w.min(EDGE), h.min(EDGE));
        let left = x.saturating_sub(width / 2).min(w - width);
        let top = y.saturating_sub(height / 2).min(h - height);
        let mut rgb = Vec::with_capacity(width * height * 3);
        let pixels = picture.rgb();
        for row in top..top + height {
            let start = (row * w + left) * 3;
            rgb.extend_from_slice(pixels.as_bytes().get(start..start + width * 3)?);
        }
        let caption = format!(
            "Rendered RGB8 crop of decoded output index {} (from zero). Surface {:?}. {} × {} px at ({left}, {top}) \
             in the {w} × {h} preview. View {:?}. Report display 4×. No difference gain. {} {} \
             SHA-256 of row-major RGB8 bytes: {}",
            sample.output,
            header.options.surface,
            width,
            height,
            header.view,
            view.viewer.geometry,
            view.viewer.policy,
            sha256(&rgb)
        );
        Some(Self {
            rgb,
            width: width.try_into().ok()?,
            height: height.try_into().ok()?,
            caption,
        })
    }

    /// Numeric rectangles only. No external files, image codecs or URLs.
    pub(super) fn append(&self, html: &mut String) {
        let _ = write!(
            html,
            r#"<figure><svg role="img" aria-label="Rendered RGB crop" width="{}" height="{}" viewBox="0 0 {} {}">"#,
            self.width * 4,
            self.height * 4,
            self.width,
            self.height
        );
        let width = self.width as usize;
        for (i, pixel) in self.rgb.as_chunks::<3>().0.iter().enumerate() {
            let _ = write!(
                html,
                r##"<rect x="{}" y="{}" width="1" height="1" fill="#{:02x}{:02x}{:02x}"/>"##,
                i % width,
                i / width,
                pixel[0],
                pixel[1],
                pixel[2]
            );
        }
        let _ = write!(
            html,
            "</svg><figcaption>{}</figcaption></figure>",
            escape(&self.caption)
        );
    }
}

fn project(sample: u32, length: u32, pixels: usize) -> Option<usize> {
    let n = u64::from(sample) * u64::try_from(pixels).ok()?;
    usize::try_from(n.checked_div(u64::from(length))?).ok()
}
