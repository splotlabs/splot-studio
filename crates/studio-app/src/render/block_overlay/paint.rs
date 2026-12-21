// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Draws the outlines of a frame into one transparent image.
//!
//! The rounding and the blending are those of a bordered Slint rectangle in
//! the software renderer, so that an outline looks like such an element.

use std::ops::Range;

use slint::{Color, Rgba8Pixel, SharedPixelBuffer};

use super::{Outline, as_float};

/// The `outlines` of a crop of `samples` for a painted `size` in logical
/// pixels.
pub(super) fn draw(
    outlines: &[Outline],
    samples: (f32, f32),
    size: (f32, f32),
    scale: f32,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let (width, height) = (pixels(size.0 * scale), pixels(size.1 * scale));
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let mut canvas = Canvas {
        pixels: buffer.make_mut_slice(),
        width,
        height,
    };
    let edge = |at: i32, size: f32, samples: f32| size * as_float(at) / samples * scale;
    for item in outlines {
        let x = edge(item.x, size.0, samples.0);
        let y = edge(item.y, size.1, samples.1);
        let right = x + edge(item.width, size.0, samples.0);
        let bottom = y + edge(item.height, size.1, samples.1);
        canvas.outline(item, round(x)..round(right), round(y)..round(bottom));
    }
    buffer
}

struct Canvas<'a> {
    pixels: &'a mut [Rgba8Pixel],
    width: u32,
    height: u32,
}

impl Canvas<'_> {
    fn outline(&mut self, item: &Outline, x: Range<i32>, y: Range<i32>) {
        let border = if item.strong { 2 } else { 1 };
        let tint = premultiply(item.tint);
        let line = over(tint, premultiply(item.line));
        let inner_x = x.start + border..x.end - border;
        let inner_y = y.start + border..y.end - border;
        if tint.a > 0 {
            self.fill(&inner_x, &inner_y, tint);
        }
        self.fill(&x, &(y.start..inner_y.start), line);
        self.fill(&x, &(inner_y.end..y.end), line);
        self.fill(&(x.start..inner_x.start), &inner_y, line);
        self.fill(&(inner_x.end..x.end), &inner_y, line);
    }

    fn fill(&mut self, x: &Range<i32>, y: &Range<i32>, color: Rgba8Pixel) {
        let clip = |range: &Range<i32>, size: u32| {
            let at = |value: i32| u32::try_from(value).unwrap_or(0).min(size) as usize;
            at(range.start)..at(range.end)
        };
        let columns = clip(x, self.width);
        let rows = clip(y, self.height);
        if columns.is_empty() || rows.is_empty() {
            return;
        }
        let stride = self.width as usize;
        for row in self.pixels[rows.start * stride..rows.end * stride].chunks_exact_mut(stride) {
            for pixel in &mut row[columns.clone()] {
                // Most pixels have one outline.
                *pixel = if pixel.a == 0 {
                    color
                } else {
                    over(*pixel, color)
                };
            }
        }
    }
}

fn premultiply(color: Color) -> Rgba8Pixel {
    let alpha = color.alpha();
    let part = |value: u8| scaled(value, alpha);
    Rgba8Pixel::new(
        part(color.red()),
        part(color.green()),
        part(color.blue()),
        alpha,
    )
}

/// Blends a premultiplied color over a premultiplied pixel.
fn over(below: Rgba8Pixel, color: Rgba8Pixel) -> Rgba8Pixel {
    let rest = u8::MAX - color.a;
    Rgba8Pixel::new(
        scaled(below.r, rest) + color.r,
        scaled(below.g, rest) + color.g,
        scaled(below.b, rest) + color.b,
        u8::MAX - scaled(u8::MAX - below.a, rest),
    )
}

#[allow(clippy::cast_possible_truncation)] // The product is at most 255 * 255.
fn scaled(value: u8, by: u8) -> u8 {
    (u16::from(value) * u16::from(by) / 255) as u8
}

/// Rounds a physical edge as the renderer does.
#[allow(clippy::cast_possible_truncation)] // The cast saturates past the range.
fn round(value: f32) -> i32 {
    value.round() as i32
}

fn pixels(value: f32) -> u32 {
    u32::try_from(round(value)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: Color = Color::from_argb_u8(255, 200, 100, 50);

    fn outline(x: i32, y: i32, side: i32, tint: Color) -> Outline {
        Outline {
            x,
            y,
            width: side,
            height: side,
            line: LINE,
            tint,
            strong: false,
            selected: false,
            label: None,
        }
    }

    /// Every block of a frame gets its line, with no limit on their number.
    #[test]
    fn a_dense_frame_has_every_outline() {
        let blocks: Vec<_> = (0..128 * 128)
            .map(|at| {
                outline(
                    at % 128 * 8,
                    at / 128 * 8,
                    8,
                    Color::from_argb_u8(64, 255, 0, 0),
                )
            })
            .collect();
        for scale in [1, 2] {
            #[allow(clippy::cast_precision_loss)] // One or two.
            let buffer = draw(&blocks, (1024.0, 1024.0), (1024.0, 1024.0), scale as f32);
            let side = 1024 * scale;
            assert_eq!((buffer.width(), buffer.height()), (side, side));
            for (at, pixel) in (0..).zip(buffer.as_slice()) {
                let (x, y) = (at % side % (8 * scale), at / side % (8 * scale));
                let edge = |at: u32| at == 0 || at == 8 * scale - 1;
                let expected = if edge(x) || edge(y) {
                    Rgba8Pixel::new(200, 100, 50, 255)
                } else {
                    Rgba8Pixel::new(64, 0, 0, 64)
                };
                assert_eq!(*pixel, expected, "{x} {y}");
            }
        }
    }

    /// A child is over its parent, and the crop cuts an outline without a
    /// line at the cut.
    #[test]
    fn outlines_overlap_in_order_and_end_at_the_crop() {
        let clear = Color::from_argb_u8(0, 0, 0, 0);
        let parent = Outline {
            line: Color::from_argb_u8(255, 0, 0, 9),
            strong: true,
            ..outline(-4, -4, 16, clear)
        };
        let buffer = draw(
            &[parent, outline(4, 4, 8, clear)],
            (8.0, 8.0),
            (8.0, 8.0),
            1.0,
        );
        let at = |x: usize, y: usize| buffer.as_slice()[y * 8 + x];
        assert_eq!(at(0, 0), Rgba8Pixel::new(0, 0, 0, 0));
        assert_eq!(at(4, 7), Rgba8Pixel::new(200, 100, 50, 255));
        assert_eq!(at(7, 7), Rgba8Pixel::new(0, 0, 0, 0));

        // Rectangles without an area on the target draw nothing.
        assert!(
            draw(&[parent], (8.0, 8.0), (0.0, 0.0), 1.0)
                .as_slice()
                .is_empty()
        );
        let huge = Outline {
            width: i32::MAX,
            height: i32::MAX,
            ..parent
        };
        let _ = draw(&[huge], (8.0, 8.0), (8.0, 8.0), 4.0);
    }
}
