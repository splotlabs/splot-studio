// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The one display transform: planar 8-bit or 10-bit limited-range YCbCr
//! (4:2:0, 4:2:2, 4:4:4 or monochrome) to a small 8-bit RGB presentation
//! copy. Source, result and live pictures all go through [`render`].
//!
//! Samples stay at their own precision until the last step: the area
//! filter averages code values as `f32`, the matrix runs on those, and only
//! the final value is rounded to 8 bits. Chroma is taken at its own
//! resolution and mapped to luma positions by plain subsampling (no siting
//! correction, nearest sample when chroma is coarser than the picture).
//! Values outside the nominal range are clipped. This is an SDR
//! approximation for comparing pictures, not colour management.
//!
//! The matrix is the one the source states. When it states none, the rule
//! of [`basis`] picks one and the picture says it was assumed.

use studio_domain::compare::DifferenceDisplay;
use studio_domain::preview::{
    ColorBasis, ColorMatrix, PictureBox, PictureHeader, PictureView, SampleColor, SamplePlane,
    SamplePoint, rgb_transform, to_byte,
};

pub mod scopes;

/// One plane's samples, row by row.
#[derive(Debug, Clone, Copy)]
pub enum Samples<'a> {
    /// One byte per sample (8-bit).
    Narrow(&'a [u8]),
    /// One `u16` per sample, value in the low bits (8-bit or 10-bit).
    Wide(&'a [u16]),
}

/// A plane: `width` x `height` samples, row `y` starting at
/// `offset + y * stride`.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    samples: Samples<'a>,
    offset: usize,
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> Plane<'a> {
    /// A plane over `samples`, or `None` when the geometry does not fit in
    /// them or is empty.
    #[must_use]
    pub fn new(
        samples: Samples<'a>,
        offset: usize,
        stride: usize,
        width: usize,
        height: usize,
    ) -> Option<Self> {
        let len = match samples {
            Samples::Narrow(s) => s.len(),
            Samples::Wide(s) => s.len(),
        };
        let last = (height.checked_sub(1)?)
            .checked_mul(stride)?
            .checked_add(offset)?
            .checked_add(width)?;
        (width > 0 && stride >= width && last <= len).then_some(Self {
            samples,
            offset,
            stride,
            width,
            height,
        })
    }

    /// A tightly packed plane.
    #[must_use]
    pub fn packed(samples: &'a [u16], width: usize, height: usize) -> Option<Self> {
        Self::new(Samples::Wide(samples), 0, width, width, height)
    }

    /// The visible plane size.
    #[must_use]
    pub const fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Returns the visible samples of row `y` (`0..height`), respecting crop offset and stride.
    #[must_use]
    pub fn row(&self, y: usize) -> Option<Samples<'a>> {
        if y >= self.height {
            return None;
        }
        let start = self.offset.checked_add(y.checked_mul(self.stride)?)?;
        let end = start.checked_add(self.width)?;
        match self.samples {
            Samples::Narrow(samples) => samples.get(start..end).map(Samples::Narrow),
            Samples::Wide(samples) => samples.get(start..end).map(Samples::Wide),
        }
    }

    /// Reads one sample at a visible coordinate.
    #[must_use]
    pub fn sample(&self, x: u32, y: u32) -> Option<u16> {
        let (x, y) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = self.offset + y * self.stride + x;
        match self.samples {
            Samples::Narrow(samples) => samples.get(index).copied().map(u16::from),
            Samples::Wide(samples) => samples.get(index).copied(),
        }
    }

    /// The sample that covers a luma position. A short chroma edge repeats
    /// its last sample, just as in the area filter.
    fn position(&self, x: usize, y: usize, full: (usize, usize)) -> (usize, usize) {
        let x = if self.width < full.0 { x / 2 } else { x };
        let y = if self.height < full.1 { y / 2 } else { y };
        (x.min(self.width - 1), y.min(self.height - 1))
    }

    /// Native views use the exact sample at each luma position.
    fn native(&self, x: usize, y: usize, full: (usize, usize)) -> f32 {
        let (x, y) = self.position(x, y, full);
        let index = self.offset + y * self.stride + x;
        match self.samples {
            Samples::Narrow(values) => f32::from(values[index]),
            Samples::Wide(values) => f32::from(values[index]),
        }
    }

    /// The sum of squared differences of the code values of this plane and
    /// `other`, exactly. `None` when the sizes differ or the sum does not
    /// fit 64 bits.
    #[must_use]
    pub fn squared_error(&self, other: &Self) -> Option<u64> {
        if self.size() != other.size() {
            return None;
        }
        let mut sum = 0_u64;
        for y in 0..self.height {
            let (a, b) = (
                self.offset + y * self.stride,
                other.offset + y * other.stride,
            );
            let row = match (self.samples, other.samples) {
                (Samples::Narrow(a_all), Samples::Narrow(b_all)) => {
                    row_error(a_all.get(a..a + self.width)?, b_all.get(b..b + self.width)?)
                }
                (Samples::Narrow(a_all), Samples::Wide(b_all)) => {
                    row_error(a_all.get(a..a + self.width)?, b_all.get(b..b + self.width)?)
                }
                (Samples::Wide(a_all), Samples::Narrow(b_all)) => {
                    row_error(a_all.get(a..a + self.width)?, b_all.get(b..b + self.width)?)
                }
                (Samples::Wide(a_all), Samples::Wide(b_all)) => {
                    row_error(a_all.get(a..a + self.width)?, b_all.get(b..b + self.width)?)
                }
            }?;
            sum = sum.checked_add(row)?;
        }
        Some(sum)
    }

    fn add_row(&self, y: usize, weight: f32, acc: &mut [f32]) {
        match self.row(y) {
            Some(Samples::Narrow(row)) => {
                for (a, &v) in acc.iter_mut().zip(row) {
                    *a += weight * f32::from(v);
                }
            }
            Some(Samples::Wide(row)) => {
                for (a, &v) in acc.iter_mut().zip(row) {
                    *a += weight * f32::from(v);
                }
            }
            None => {}
        }
    }
}

/// The sum of squared differences of two rows of samples. A difference of
/// two 16-bit values squared fits 32 bits.
fn row_error<A: Copy + Into<u32>, B: Copy + Into<u32>>(a: &[A], b: &[B]) -> Option<u64> {
    a.iter().zip(b).try_fold(0_u64, |sum, (&a, &b)| {
        let difference = a.into().abs_diff(b.into());
        sum.checked_add(u64::from(difference * difference))
    })
}

/// A frame to show: luma, and chroma unless monochrome.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// The luma plane; its size is the frame size.
    pub luma: Plane<'a>,
    /// The Cb and Cr planes, `None` for monochrome.
    pub chroma: Option<[Plane<'a>; 2]>,
    /// 8 or 10.
    pub bit_depth: u8,
}

impl<'a> Frame<'a> {
    /// Copy only visible samples. Decoder row padding never crosses the pipe.
    pub(crate) fn packed_planes(&self, len: usize) -> Option<Vec<u8>> {
        let [u, v] = self.chroma?;
        let mut bytes = Vec::with_capacity(len);
        for plane in [self.luma, u, v] {
            for y in 0..plane.size().1 {
                match (self.bit_depth, plane.row(y)?) {
                    (8, Samples::Narrow(row)) => bytes.extend_from_slice(row),
                    (8, Samples::Wide(row)) => {
                        bytes.extend(row.iter().map(|&s| s.to_le_bytes()[0]));
                    }
                    (10, Samples::Wide(row)) => {
                        bytes.extend(row.iter().flat_map(|s| s.to_le_bytes()));
                    }
                    _ => return None,
                }
            }
        }
        (bytes.len() == len).then_some(bytes)
    }

    /// The planes the source reader returns: packed `u16`, the chroma
    /// planes empty for monochrome. `None` when a plane's length does not
    /// match its size.
    #[must_use]
    pub fn packed(
        planes: &'a [Vec<u16>; 3],
        sizes: [(usize, usize); 3],
        bit_depth: u8,
    ) -> Option<Self> {
        let plane = |i: usize| {
            let (w, h) = sizes[i];
            (planes[i].len() == w * h)
                .then(|| Plane::packed(&planes[i], w, h))
                .flatten()
        };
        let chroma = if sizes[1] == (0, 0) {
            None
        } else {
            Some([plane(1)?, plane(2)?])
        };
        Some(Self {
            luma: plane(0)?,
            chroma,
            bit_depth,
        })
    }

    /// The selected visible plane, if it exists.
    #[must_use]
    pub fn plane(&self, plane: SamplePlane) -> Option<&Plane<'a>> {
        match plane {
            SamplePlane::Y => Some(&self.luma),
            SamplePlane::U => self.chroma.as_ref().map(|planes| &planes[0]),
            SamplePlane::V => self.chroma.as_ref().map(|planes| &planes[1]),
        }
    }

    /// The frame size in luma samples.
    #[must_use]
    pub const fn size(&self) -> (usize, usize) {
        (self.luma.width, self.luma.height)
    }

    /// The codes at `point`, and the color that a native RGB view converted
    /// with `basis` shows there. `None` outside the plane.
    #[must_use]
    pub fn color(&self, point: SamplePoint, basis: Option<ColorBasis>) -> Option<SampleColor> {
        let SamplePoint { plane, x, y } = point;
        let own = self.plane(plane)?.sample(x, y)?;
        if plane != SamplePlane::Y {
            // Both chroma planes share one grid. Luma has several samples here.
            let [u, v] = self.chroma?;
            return Some(SampleColor {
                codes: [None, u.sample(x, y), v.sample(x, y)],
                rgb: None,
            });
        }
        let full = self.size();
        let (left, top) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        let code = |plane: Plane<'_>| {
            let (x, y) = plane.position(left, top, full);
            plane.sample(u32::try_from(x).ok()?, u32::try_from(y).ok()?)
        };
        let chroma = match self.chroma {
            Some([u, v]) => Some((code(u)?, code(v)?)),
            None => None,
        };
        let rgb = basis.map(|basis| {
            rgb_transform(self.bit_depth, basis.matrix)(
                f32::from(own),
                chroma.map(|(u, v)| (f32::from(u), f32::from(v))),
            )
        });
        Some(SampleColor {
            codes: [Some(own), chroma.map(|c| c.0), chroma.map(|c| c.1)],
            rgb,
        })
    }
}

/// The matrix of a picture of a `width` x `height` frame whose source
/// states `stated` (`None`: unstated). The rule for an unstated matrix:
/// BT.709 above standard definition (wider than 1024 or taller than 576),
/// else BT.601, marked as assumed. Monochrome needs no matrix.
#[must_use]
pub fn basis(stated: Option<ColorMatrix>, monochrome: bool, width: u32, height: u32) -> ColorBasis {
    if monochrome {
        return ColorBasis {
            matrix: ColorMatrix::Monochrome,
            assumed: false,
        };
    }
    match stated {
        Some(matrix) => ColorBasis {
            matrix,
            assumed: false,
        },
        None => ColorBasis {
            matrix: if width > 1024 || height > 576 {
                ColorMatrix::Bt709
            } else {
                ColorMatrix::Bt601
            },
            assumed: true,
        },
    }
}

/// The matrix `FFmpeg` names `color_space`, when the transform implements
/// it. Any other stated matrix is treated as unstated (and so assumed).
#[must_use]
pub fn ffmpeg_matrix(color_space: &str) -> Option<ColorMatrix> {
    match color_space {
        "bt709" => Some(ColorMatrix::Bt709),
        "smpte170m" | "bt470bg" => Some(ColorMatrix::Bt601),
        "bt2020nc" => Some(ColorMatrix::Bt2020),
        _ => None,
    }
}

/// A presentation picture: `width * height * 3` bytes of RGB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// Rows top to bottom, R, G, B, no padding.
    pub pixels: Vec<u8>,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// The view produced, with the origin used.
    pub view: PictureView,
}

/// The picture size and luma origin a `view` of a `width` x `height`
/// surface gets in `size`. Fit scales down and preserves aspect ratio.
/// Native and Zoom crop at the sample grid with the origin moved inside the surface.
#[must_use]
pub fn layout(
    width: usize,
    height: usize,
    view: PictureView,
    size: PictureBox,
) -> (usize, usize, PictureView) {
    let (bw, bh) = (usize::from(size.width), usize::from(size.height));
    match view {
        PictureView::Fit => {
            if width <= bw && height <= bh {
                (width, height, view)
            } else if width * bh >= height * bw {
                let h = ((height * bw * 2 + width) / (width * 2)).clamp(1, bh);
                (bw, h, view)
            } else {
                let w = ((width * bh * 2 + height) / (height * 2)).clamp(1, bw);
                (w, bh, view)
            }
        }
        PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => {
            let factor = match view {
                PictureView::Zoom { factor, .. } => usize::from(factor.max(1)),
                _ => 1,
            };
            let (w, h) = (
                width.min((bw / factor).max(1)),
                height.min((bh / factor).max(1)),
            );
            let x = usize::try_from(x).unwrap_or(usize::MAX).min(width - w);
            let y = usize::try_from(y).unwrap_or(usize::MAX).min(height - h);
            let (x, y) = (
                u32::try_from(x).unwrap_or(u32::MAX),
                u32::try_from(y).unwrap_or(u32::MAX),
            );
            let used = match view {
                PictureView::Zoom { factor, .. } => PictureView::Zoom { x, y, factor },
                _ => PictureView::Native { x, y },
            };
            (w, h, used)
        }
    }
}

/// Converts `frame` to RGB with `basis`, as `view` in at most `size`.
#[must_use]
pub fn render(
    frame: &Frame<'_>,
    basis: ColorBasis,
    view: PictureView,
    size: PictureBox,
) -> Rendered {
    render_rgb(frame, basis, view, size, None)
}

/// During a drag, only the newly exposed rows and columns need conversion.
/// The caller matches the source, frame, surface and grain policy.
pub(crate) fn render_rgb(
    frame: &Frame<'_>,
    basis: ColorBasis,
    view: PictureView,
    size: PictureBox,
    previous: Option<(&PictureHeader, &[u8])>,
) -> Rendered {
    let (width, height) = frame.size();
    let (ow, oh, used) = layout(width, height, view, size);
    let mut pixels = vec![0; ow * oh * 3];
    let rgb = rgb_transform(frame.bit_depth, basis.matrix);
    if let Some((left, top)) = sample_origin(used, (ow, oh) == (width, height)) {
        let full = (width, height);
        let overlap = previous.and_then(|(header, rgb)| {
            let (x, y) = stored_origin(header)?;
            let stride = usize::from(header.width);
            let start = x.max(left);
            let end = (x + stride).min(left + ow);
            (basis == header.basis && start < end).then_some((
                start..end,
                y..y + usize::from(header.height),
                stride,
                rgb,
                start - x,
            ))
        });
        let convert = |out: &mut [u8], y, start| {
            for (i, dst) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let x = start + i;
                let chroma = frame
                    .chroma
                    .as_ref()
                    .map(|[cb, cr]| (cb.native(x, y, full), cr.native(x, y, full)));
                *dst = rgb(frame.luma.native(x, y, full), chroma);
            }
        };
        rgb_bands(&mut pixels, ow, |first, band| {
            for (row, dst) in band.chunks_exact_mut(ow * 3).enumerate() {
                let y = top + first + row;
                if let Some((cols, rows, stride, source, offset)) = &overlap
                    && rows.contains(&y)
                {
                    let at = ((y - rows.start) * stride + offset) * 3;
                    let (before, rest) = dst.split_at_mut(3 * (cols.start - left));
                    let (copy, after) = rest.split_at_mut(3 * cols.len());
                    convert(before, y, left);
                    copy.copy_from_slice(&source[at..at + copy.len()]);
                    convert(after, y, cols.end);
                } else {
                    convert(dst, y, left);
                }
            }
        });
    } else {
        let filter = |plane: &Plane<'_>| {
            let sub_x = if plane.width < width { 2 } else { 1 };
            let sub_y = if plane.height < height { 2 } else { 1 };
            (
                axis(width, ow, sub_x, plane.width),
                axis(height, oh, sub_y, plane.height),
            )
        };
        let luma = filter(&frame.luma);
        let chroma = frame
            .chroma
            .map(|planes| planes.map(|plane| filter(&plane)));
        rgb_bands(&mut pixels, ow, |first, band| {
            let rows = first..first + band.len() / (ow * 3);
            let scaled =
                |plane, (ax, ay): &(Axis, Axis)| resample_rows(plane, ax, ay, ow, rows.clone());
            let y = scaled(&frame.luma, &luma);
            let uv = frame
                .chroma
                .as_ref()
                .zip(chroma.as_ref())
                .map(|([u, v], [a, b])| (scaled(u, a), scaled(v, b)));
            for (i, dst) in band.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *dst = rgb(y[i], uv.as_ref().map(|(cb, cr)| (cb[i], cr[i])));
            }
        });
    }
    rendered(pixels, ow, oh, used)
}

/// Maps native code values to diagnostic grayscale over the bit-depth range.
///
/// Fit uses the same area filter as RGB. The integer views return an unscaled crop.
#[must_use]
pub fn render_plane(
    plane: &Plane<'_>,
    bit_depth: u8,
    view: PictureView,
    size: PictureBox,
) -> Rendered {
    let (width, height) = plane.size();
    let (ow, oh, used) = layout(width, height, view, size);
    let max = f32::from((1_u16 << bit_depth.clamp(1, 15)) - 1);
    let mut pixels = Vec::with_capacity(ow * oh * 3);
    let mut write = |value| pixels.extend_from_slice(&[to_byte(value / max); 3]);
    if let Some((left, top)) = sample_origin(used, (ow, oh) == (width, height)) {
        for y in top..top + oh {
            for x in left..left + ow {
                write(plane.native(x, y, (width, height)));
            }
        }
    } else {
        let x = axis(width, ow, 1, width);
        let y = axis(height, oh, 1, height);
        for value in resample(plane, &x, &y, ow) {
            write(value);
        }
    }
    rendered(pixels, ow, oh, used)
}

/// The exact difference of one sample: `b` minus `a` at a visible
/// coordinate. `None` outside either plane.
#[must_use]
pub fn difference(a: &Plane<'_>, b: &Plane<'_>, x: u32, y: u32) -> Option<i32> {
    Some(i32::from(b.sample(x, y)?) - i32::from(a.sample(x, y)?))
}

/// Shows the exact differences `b - a` of two planes of one size as
/// diagnostic grayscale. `None` when the sizes differ.
///
/// Signed: mid grey is zero, lighter means `b` is larger, darker means `a`
/// is larger. Not signed: black is zero and the brightness is the absolute
/// difference. The full scale is the largest code value of `bit_depth`.
/// `gain` multiplies the differences before the display clips them. Fit
/// averages the differences with the area filter of [`render_plane`]. The
/// integer views show one difference per pixel.
#[must_use]
pub fn render_difference(
    a: &Plane<'_>,
    b: &Plane<'_>,
    bit_depth: u8,
    display: DifferenceDisplay,
    view: PictureView,
    size: PictureBox,
) -> Option<Rendered> {
    let (width, height) = a.size();
    if b.size() != (width, height) {
        return None;
    }
    let (ow, oh, used) = layout(width, height, view, size);
    // The part of the plane the picture shows: the crop, or all of it.
    let (left, top, columns, rows) = sample_origin(used, (ow, oh) == (width, height))
        .map_or((0, 0, width, height), |(x, y)| (x, y, ow, oh));
    let max = (1_u16 << bit_depth.clamp(1, 15)) - 1;
    let bias = if display.signed { i32::from(max) } else { 0 };
    let mut values = Vec::with_capacity(columns * rows);
    for row in top..top + rows {
        for column in left..left + columns {
            let exact = difference(a, b, u32::try_from(column).ok()?, u32::try_from(row).ok()?)?;
            let shown = if display.signed {
                exact + bias
            } else {
                exact.abs()
            };
            values.push(u16::try_from(shown).unwrap_or(u16::MAX));
        }
    }
    let plane = Plane::packed(&values, columns, rows)?;
    let (bias, max, gain) = (
        f32::from(u16::try_from(bias).unwrap_or(0)),
        f32::from(max),
        f32::from(display.gain),
    );
    let across = axis(columns, ow, 1, columns);
    let down = axis(rows, oh, 1, rows);
    let mut pixels = Vec::with_capacity(ow * oh * 3);
    for value in resample(&plane, &across, &down, ow) {
        let scaled = (value - bias) * gain / max;
        let level = if display.signed {
            // Zero is exactly 128, and +d and -d are equally far from it: 1..=255.
            (128.0 + scaled.clamp(-1.0, 1.0) * 127.0) / 255.0
        } else {
            scaled
        };
        pixels.extend([to_byte(level); 3]);
    }
    Some(rendered(pixels, ow, oh, used))
}

/// Only a downscaled Fit has lost the original sample grid.
pub(crate) fn stored_origin(header: &PictureHeader) -> Option<(usize, usize)> {
    sample_origin(
        header.view,
        u32::from(header.width) == header.frame_width
            && u32::from(header.height) == header.frame_height,
    )
}

fn sample_origin(view: PictureView, full_size: bool) -> Option<(usize, usize)> {
    match view {
        PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => {
            Some((x as usize, y as usize))
        }
        PictureView::Fit => full_size.then_some((0, 0)),
    }
}

fn rendered(pixels: Vec<u8>, width: usize, height: usize, view: PictureView) -> Rendered {
    Rendered {
        pixels,
        width: u16::try_from(width).unwrap_or(u16::MAX),
        height: u16::try_from(height).unwrap_or(u16::MAX),
        view,
    }
}

/// For each output position, the plane samples it covers and their weights.
#[derive(Debug)]
struct Axis {
    /// `taps[starts[i]..starts[i + 1]]` belong to output `i`.
    starts: Vec<usize>,
    taps: Vec<(usize, f32)>,
}

impl Axis {
    fn taps(&self, i: usize) -> &[(usize, f32)] {
        self.taps
            .get(self.starts[i]..self.starts[i + 1])
            .unwrap_or_default()
    }
}

/// The taps along one axis: `out` outputs over `full` luma samples, on a
/// plane of `len` samples subsampled by `sub`. Each output averages its
/// share of the frame (an area filter).
fn axis(full: usize, out: usize, sub: usize, len: usize) -> Axis {
    let mut starts = Vec::with_capacity(out + 1);
    let mut taps = Vec::with_capacity(out * 2);
    let last = len.saturating_sub(1);
    for i in 0..out {
        starts.push(taps.len());
        // Luma span of output i, in plane samples. Sizes are far below
        // 2^52, so they are exact as `f64`.
        #[allow(clippy::cast_precision_loss)]
        let (a, b) = {
            let scale = full as f64 / out as f64 / sub as f64;
            (i as f64 * scale, (i + 1) as f64 * scale)
        };
        let total = b - a;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (first, end) = (
            a.floor() as usize,
            (b.ceil() as usize).max(a.floor() as usize + 1),
        );
        for s in first..end {
            #[allow(clippy::cast_precision_loss)]
            let covered = (b.min((s + 1) as f64) - a.max(s as f64)).max(0.0);
            if covered <= 0.0 {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)]
            let weight = (covered / total) as f32;
            let s = s.min(last);
            let own = taps.len() > starts[i];
            match taps.last_mut() {
                // A span past the plane's end folds onto its last sample.
                Some((prev, w)) if own && *prev == s => *w += weight,
                _ => taps.push((s, weight)),
            }
        }
    }
    starts.push(taps.len());
    Axis { starts, taps }
}

/// Independent horizontal bands keep the filter taps and RGB rounding identical
/// at every worker count. Small crops and thumbnails stay on the caller.
fn rgb_bands(pixels: &mut [u8], width: usize, paint: impl Fn(usize, &mut [u8]) + Sync) {
    let workers = (pixels.len() / (3 * 65_536)).min(12);
    if workers < 2 {
        paint(0, pixels);
        return;
    }
    let workers = workers.min(std::thread::available_parallelism().map_or(1, usize::from));
    let stride = width * 3;
    let rows = (pixels.len() / stride).div_ceil(workers * 2);
    let bands = std::sync::Mutex::new(pixels.chunks_mut(rows * stride).enumerate());
    let work = || loop {
        let next = bands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next();
        let Some((i, band)) = next else { break };
        paint(i * rows, band);
    };
    std::thread::scope(|scope| {
        // If a helper cannot start, the caller still drains all remaining bands.
        for _ in 1..workers {
            if std::thread::Builder::new()
                .spawn_scoped(scope, work)
                .is_err()
            {
                break;
            }
        }
        work();
    });
}

/// The plane resampled to `ax` x `ay`, as code values.
fn resample(plane: &Plane<'_>, ax: &Axis, ay: &Axis, out_width: usize) -> Vec<f32> {
    resample_rows(
        plane,
        ax,
        ay,
        out_width,
        0..ay.starts.len().saturating_sub(1),
    )
}

fn resample_rows(
    plane: &Plane<'_>,
    ax: &Axis,
    ay: &Axis,
    out_width: usize,
    rows: std::ops::Range<usize>,
) -> Vec<f32> {
    // The filter covers the entire plane. Axis construction clips every tap
    // to the visible sample grid, including the last odd chroma column.
    let mut acc = vec![0.0_f32; plane.width];
    let mut out = Vec::with_capacity(out_width * rows.len());
    for oy in rows {
        acc.fill(0.0);
        for &(y, weight) in ay.taps(oy) {
            plane.add_row(y, weight, &mut acc);
        }
        for ox in 0..out_width {
            let mut value = 0.0;
            for &(x, weight) in ax.taps(ox) {
                value += weight * acc[x];
            }
            out.push(value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: PictureBox = PictureBox {
        width: 1280,
        height: 720,
    };
    const NATIVE: PictureView = PictureView::Native { x: 0, y: 0 };

    fn basis_of(matrix: ColorMatrix) -> ColorBasis {
        ColorBasis {
            matrix,
            assumed: false,
        }
    }

    /// One colour over a whole `w` x `h` 4:2:0 frame.
    fn flat(w: usize, h: usize, yuv: [u16; 3]) -> [Vec<u16>; 3] {
        let c = w.div_ceil(2) * h.div_ceil(2);
        [vec![yuv[0]; w * h], vec![yuv[1]; c], vec![yuv[2]; c]]
    }

    fn sizes420(w: usize, h: usize) -> [(usize, usize); 3] {
        let c = (w.div_ceil(2), h.div_ceil(2));
        [(w, h), c, c]
    }

    fn rgb_of(
        planes: &[Vec<u16>; 3],
        w: usize,
        h: usize,
        depth: u8,
        matrix: ColorMatrix,
    ) -> [u8; 3] {
        let frame = Frame::packed(planes, sizes420(w, h), depth);
        let Some(frame) = frame else {
            unreachable!("valid planes")
        };
        let out = render(&frame, basis_of(matrix), PictureView::Fit, BOX);
        [out.pixels[0], out.pixels[1], out.pixels[2]]
    }

    fn near(got: [u8; 3], want: [u8; 3], tolerance: u8) -> bool {
        got.iter()
            .zip(want)
            .all(|(&g, w)| g.abs_diff(w) <= tolerance)
    }

    /// Limited-range grey ramps at both depths: black to white, and every
    /// step against `(Y - black) / range` computed here independently.
    #[test]
    fn grey_ramps_map_to_full_rgb() {
        for depth in [8_u8, 10] {
            let shift = u32::from(depth - 8);
            let (black, white) = (16_u16 << shift, 235_u16 << shift);
            for y in black..=white {
                let got = rgb_of(
                    &flat(2, 2, [y, 128 << shift, 128 << shift]),
                    2,
                    2,
                    depth,
                    ColorMatrix::Bt709,
                );
                let want = (f64::from(y - black) * 255.0 / f64::from(white - black)).round();
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let want = want as u8;
                assert_eq!(got, [want; 3], "depth {depth}, Y {y}");
            }
            // Below black and above white clip.
            let low = rgb_of(
                &flat(2, 2, [0, 128 << shift, 128 << shift]),
                2,
                2,
                depth,
                ColorMatrix::Bt601,
            );
            let high = rgb_of(
                &flat(2, 2, [(1 << depth) - 1, 128 << shift, 128 << shift]),
                2,
                2,
                depth,
                ColorMatrix::Bt601,
            );
            assert_eq!((low, high), ([0; 3], [255; 3]));
        }
    }

    /// 100% primaries from the published BT.601 and BT.709 limited-range
    /// code values (ITU-R BT.601-7, BT.709-6 tables; 10-bit for BT.709).
    /// The published codes are themselves rounded, so one step of tolerance.
    #[test]
    fn published_primaries_come_back() {
        let cases: [(ColorMatrix, u8, [u16; 3], [u8; 3]); 10] = [
            (ColorMatrix::Bt709, 8, [63, 102, 240], [255, 0, 0]),
            (ColorMatrix::Bt709, 8, [173, 42, 26], [0, 255, 0]),
            (ColorMatrix::Bt709, 8, [32, 240, 118], [0, 0, 255]),
            (ColorMatrix::Bt709, 10, [250, 409, 960], [255, 0, 0]),
            (ColorMatrix::Bt709, 10, [691, 167, 105], [0, 255, 0]),
            (ColorMatrix::Bt709, 10, [127, 960, 471], [0, 0, 255]),
            (ColorMatrix::Bt601, 8, [81, 90, 240], [255, 0, 0]),
            (ColorMatrix::Bt601, 8, [145, 54, 34], [0, 255, 0]),
            (ColorMatrix::Bt601, 8, [41, 240, 110], [0, 0, 255]),
            (ColorMatrix::Bt709, 8, [235, 128, 128], [255, 255, 255]),
        ];
        for (matrix, depth, yuv, want) in cases {
            let got = rgb_of(&flat(4, 4, yuv), 4, 4, depth, matrix);
            assert!(
                near(got, want, 2),
                "{matrix:?} {depth}-bit {yuv:?}: {got:?}"
            );
        }
        // BT.2020 red (Kr 0.2627, Kb 0.0593), 10-bit, computed by hand:
        // Y = 64 + 876 * 0.2627, Cb = 512 - 448 * 0.2627 / 0.9407,
        // Cr = 512 + 448.
        let got = rgb_of(&flat(2, 2, [294, 387, 960]), 2, 2, 10, ColorMatrix::Bt2020);
        assert!(near(got, [255, 0, 0], 2), "{got:?}");
    }

    /// The same colour at 8 and 10 bits gives the same RGB.
    #[test]
    fn both_depths_agree() {
        for yuv in [[63_u16, 102, 240], [100, 150, 90], [200, 60, 180]] {
            let eight = rgb_of(&flat(2, 2, yuv), 2, 2, 8, ColorMatrix::Bt709);
            let ten = rgb_of(
                &flat(2, 2, yuv.map(|v| v << 2)),
                2,
                2,
                10,
                ColorMatrix::Bt709,
            );
            assert_eq!(eight, ten);
        }
    }

    #[test]
    fn monochrome_is_grey() {
        let planes = [vec![126_u16; 4], Vec::new(), Vec::new()];
        let frame = Frame::packed(&planes, [(2, 2), (0, 0), (0, 0)], 8);
        let Some(frame) = frame else { unreachable!() };
        let out = render(&frame, basis(None, true, 2, 2), PictureView::Fit, BOX);
        assert_eq!(out.pixels, [128; 12]);
    }

    #[test]
    fn samples_and_diagnostic_crop_use_the_visible_plane_grid() -> Result<(), &'static str> {
        // Three visible samples per row. Padding and crop offsets contain different values.
        let storage = [
            16_u16, 16, 16, 16, 16, 17, 513, 1023, 16, 16, 300, 700, 0, 16, 16,
        ];
        let plane = Plane::new(Samples::Wide(&storage), 5, 5, 3, 2).ok_or("Invalid test plane.")?;
        assert_eq!(plane.sample(0, 0), Some(17));
        assert_eq!(plane.sample(1, 0), Some(513));
        assert_eq!(plane.sample(2, 1), Some(0));
        assert_eq!(plane.sample(3, 0), None);
        assert_eq!(plane.sample(0, 2), None);
        let output = render_plane(
            &plane,
            10,
            PictureView::Zoom {
                x: u32::MAX,
                y: u32::MAX,
                factor: 3,
            },
            PictureBox {
                width: 8,
                height: 6,
            },
        );
        assert_eq!(
            output.view,
            PictureView::Zoom {
                x: 1,
                y: 0,
                factor: 3
            }
        );
        assert_eq!((output.width, output.height), (2, 2));
        assert_eq!(
            output.pixels,
            [128, 128, 128, 255, 255, 255, 174, 174, 174, 0, 0, 0],
        );
        Ok(())
    }

    /// The area filter averages each output's share; it never picks one
    /// sample (nearest) and never scales up.
    #[test]
    fn fit_averages_and_never_upscales() {
        // 4x2 luma: left half black, right half white; to 2x1.
        let y = vec![16, 16, 235, 235, 16, 16, 235, 235];
        let planes = [y, vec![128; 2], vec![128; 2]];
        let frame = Frame::packed(&planes, [(4, 2), (2, 1), (2, 1)], 8);
        let Some(frame) = frame else { unreachable!() };
        let small = PictureBox {
            width: 2,
            height: 2,
        };
        let out = render(
            &frame,
            basis_of(ColorMatrix::Bt709),
            PictureView::Fit,
            small,
        );
        assert_eq!((out.width, out.height), (2, 1));
        assert_eq!(out.pixels, [0, 0, 0, 255, 255, 255]);
        // A 3:1 reduction of 0, 1, 2 steps over three samples averages them.
        let y: Vec<u16> = vec![16, 16 + 73, 16 + 146, 235, 235, 235];
        let planes = [y, vec![128; 3], vec![128; 3]];
        let frame = Frame::packed(&planes, [(6, 1), (3, 1), (3, 1)], 8);
        let Some(frame) = frame else { unreachable!() };
        let out = render(
            &frame,
            basis_of(ColorMatrix::Bt709),
            PictureView::Fit,
            PictureBox {
                width: 2,
                height: 1,
            },
        );
        assert_eq!(out.pixels, [85, 85, 85, 255, 255, 255]);
        // Never up.
        let planes = flat(4, 2, [16, 128, 128]);
        let frame = Frame::packed(&planes, sizes420(4, 2), 8);
        let Some(frame) = frame else { unreachable!() };
        let out = render(&frame, basis_of(ColorMatrix::Bt709), PictureView::Fit, BOX);
        assert_eq!((out.width, out.height), (4, 2));
    }

    #[test]
    fn large_fit_and_native_keep_every_row_in_order() -> Result<(), &'static str> {
        // Each 2x2 block has one colour. Halving the frame must reproduce
        // those exact colours, even at boundaries between worker bands.
        let (w, h) = (1024, 514);
        for depth in [8, 10] {
            let mut planes = flat(w, h, [0; 3]);
            for (p, plane) in planes.iter_mut().enumerate() {
                for (i, sample) in plane.iter_mut().enumerate() {
                    let block = if p == 0 {
                        i / w / 2 * (w / 2) + (i % w) / 2
                    } else {
                        i
                    };
                    *sample = u16::try_from((block + p * 67) % 220 + 16).unwrap_or_default()
                        << (depth - 8);
                }
            }
            let frame = Frame::packed(&planes, sizes420(w, h), depth).ok_or("bad frame")?;
            let basis = basis_of(ColorMatrix::Bt709);
            let native = render(
                &frame,
                basis,
                PictureView::Native { x: 0, y: 0 },
                PictureBox::clamped(1024, 514),
            );
            let fit = render(
                &frame,
                basis,
                PictureView::Fit,
                PictureBox::clamped(512, 257),
            );
            for (i, pixel) in fit.pixels.as_chunks::<3>().0.iter().enumerate() {
                let start = 3 * (i / 512 * 2 * w + i % 512 * 2);
                assert_eq!(
                    pixel,
                    &native.pixels[start..start + 3],
                    "pixel {i} at {depth} bits"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn fit_keeps_the_aspect() {
        for ((w, h), (bw, bh), want) in [
            ((1920, 1080), (1280, 720), (1280, 720)),
            ((1920, 1080), (640, 640), (640, 360)),
            ((1080, 1920), (1280, 720), (405, 720)),
            ((4000, 1), (100, 100), (100, 1)),
            ((64, 48), (1280, 720), (64, 48)),
        ] {
            let size = PictureBox {
                width: bw,
                height: bh,
            };
            let (ow, oh, _) = layout(w, h, PictureView::Fit, size);
            assert_eq!((ow, oh), want, "{w}x{h} in {bw}x{bh}");
        }
    }

    /// Native is one to one, the origin is moved inside the frame, and
    /// chroma follows luma positions.
    #[test]
    fn native_crops_and_clamps() {
        let (w, h) = (8, 4);
        let y: Vec<u16> = (0..w * h)
            .map(|i| 16 + u16::try_from(i).unwrap_or(0) * 6)
            .collect();
        let planes = [y, vec![128; 8], vec![128; 8]];
        let frame = Frame::packed(&planes, sizes420(w, h), 8);
        let Some(frame) = frame else { unreachable!() };
        let size = PictureBox {
            width: 3,
            height: 2,
        };
        let out = render(
            &frame,
            basis_of(ColorMatrix::Bt709),
            PictureView::Native { x: 100, y: 1 },
            size,
        );
        assert_eq!(out.view, PictureView::Native { x: 5, y: 1 });
        assert_eq!((out.width, out.height), (3, 2));
        let grey = |i: usize| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let v = (f64::from(u16::try_from(i * 6).unwrap_or(0)) * 255.0 / 219.0).round() as u8;
            v
        };
        let want: Vec<u8> = [13, 14, 15, 21, 22, 23]
            .iter()
            .flat_map(|&i| [grey(i); 3])
            .collect();
        assert_eq!(out.pixels, want);
    }

    /// Chroma of a 4:2:0 frame lands on its luma positions.
    #[test]
    fn subsampled_chroma_follows_luma() {
        // 4x2: left chroma sample red-ish, right one neutral.
        let planes = [
            vec![81, 81, 126, 126, 81, 81, 126, 126],
            vec![90, 128],
            vec![240, 128],
        ];
        let frame = Frame::packed(&planes, sizes420(4, 2), 8);
        let Some(frame) = frame else { unreachable!() };
        let out = render(
            &frame,
            basis_of(ColorMatrix::Bt601),
            PictureView::Native { x: 0, y: 0 },
            BOX,
        );
        let px = |i: usize| {
            [
                out.pixels[i * 3],
                out.pixels[i * 3 + 1],
                out.pixels[i * 3 + 2],
            ]
        };
        assert!(
            near(px(0), [255, 0, 0], 2) && near(px(1), [255, 0, 0], 2),
            "{:?}",
            px(0)
        );
        assert_eq!(px(2), [128; 3]);

        // An odd origin crosses the chroma boundary after one sample.
        let zoom = render(
            &frame,
            basis_of(ColorMatrix::Bt601),
            PictureView::Zoom {
                x: 1,
                y: 1,
                factor: 8,
            },
            PictureBox::clamped(16, 8),
        );
        assert_eq!(zoom.pixels, out.pixels[15..21]);
    }

    #[test]
    fn the_unstated_matrix_follows_the_size() {
        assert_eq!(basis(None, false, 720, 576).matrix, ColorMatrix::Bt601);
        assert_eq!(basis(None, false, 1024, 576).matrix, ColorMatrix::Bt601);
        assert_eq!(basis(None, false, 1280, 720).matrix, ColorMatrix::Bt709);
        assert!(basis(None, false, 1280, 720).assumed);
        let stated = basis(Some(ColorMatrix::Bt601), false, 1920, 1080);
        assert_eq!((stated.matrix, stated.assumed), (ColorMatrix::Bt601, false));
        assert_eq!(ffmpeg_matrix("bt470bg"), Some(ColorMatrix::Bt601));
        assert_eq!(ffmpeg_matrix("fcc"), None);
    }

    #[test]
    fn differences_are_exact_at_both_depths_and_at_plane_edges() -> Result<(), &'static str> {
        // 5 x 3 luma and 3 x 2 chroma: odd sizes, so the last column and
        // row of each plane are edges that 4:2:0 rounds up.
        let sizes = [(5, 3), (3, 2), (3, 2)];
        for (depth, max) in [(8_u8, 255_u16), (10, 1023)] {
            let mut a = [vec![100; 15], vec![max; 6], vec![0; 6]];
            let mut b = [vec![100; 15], vec![0; 6], vec![max; 6]];
            a[0][0] = max;
            b[0][0] = 0;
            a[0][14] = 3;
            b[0][14] = 10;
            let (fa, fb) = (
                Frame::packed(&a, sizes, depth).ok_or("frame A")?,
                Frame::packed(&b, sizes, depth).ok_or("frame B")?,
            );
            let at = |plane, x, y| {
                let (a, b) = (fa.plane(plane)?, fb.plane(plane)?);
                difference(a, b, x, y)
            };
            // Zero, the largest negative value and a positive value.
            assert_eq!(at(SamplePlane::Y, 1, 1), Some(0));
            assert_eq!(at(SamplePlane::Y, 0, 0), Some(-i32::from(max)));
            assert_eq!(at(SamplePlane::Y, 4, 2), Some(7));
            assert_eq!(at(SamplePlane::Y, 5, 2), None);
            assert_eq!(at(SamplePlane::Y, 4, 3), None);
            // Chroma coordinates are in the chroma plane: 3 x 2 samples.
            assert_eq!(at(SamplePlane::U, 2, 1), Some(-i32::from(max)));
            assert_eq!(at(SamplePlane::V, 2, 1), Some(i32::from(max)));
            assert_eq!(at(SamplePlane::U, 3, 1), None);
            assert_eq!(at(SamplePlane::V, 2, 2), None);

            // The picture shows the same differences: grey for zero, white
            // and near black for the largest values, and the amplification
            // changes only the picture.
            let grey = |rendered: &Rendered, x: usize, y: usize| {
                rendered.pixels[(y * usize::from(rendered.width) + x) * 3]
            };
            let show = |signed, gain| {
                let display = DifferenceDisplay { signed, gain };
                render_difference(&fa.luma, &fb.luma, depth, display, NATIVE, BOX)
            };
            let signed = show(true, 1).ok_or("signed")?;
            assert_eq!((signed.width, signed.height), (5, 3));
            assert_eq!(grey(&signed, 1, 1), 128);
            assert_eq!(grey(&signed, 0, 0), 1);
            assert!(grey(&signed, 4, 2) > 128);
            let absolute = show(false, 1).ok_or("absolute")?;
            assert_eq!(grey(&absolute, 1, 1), 0);
            assert_eq!(grey(&absolute, 0, 0), 255);
            let expected = u8::try_from((7 * 255 + u32::from(max) / 2) / u32::from(max));
            assert_eq!(Ok(grey(&absolute, 4, 2)), expected);
            let amplified = show(false, 64).ok_or("amplified")?;
            assert!(grey(&amplified, 4, 2) > grey(&absolute, 4, 2));
            assert_eq!(grey(&amplified, 1, 1), 0);
            assert_eq!(at(SamplePlane::Y, 4, 2), Some(7));
            // Fit averages signed differences: +max and -max cancel to grey.
            let (p, q) = ([max, 0], [0, max]);
            let (p, q) = (
                Plane::packed(&p, 2, 1).ok_or("plane P")?,
                Plane::packed(&q, 2, 1).ok_or("plane Q")?,
            );
            let display = DifferenceDisplay {
                signed: true,
                gain: 1,
            };
            let one = PictureBox {
                width: 1,
                height: 1,
            };
            let fit = render_difference(&p, &q, depth, display, PictureView::Fit, one);
            assert_eq!(fit.map(|r| r.pixels), Some(vec![128; 3]));
            // +max and -max are equally far from mid grey.
            let ends = render_difference(&p, &q, depth, display, NATIVE, BOX);
            assert_eq!(ends.map(|r| r.pixels), Some(vec![1, 1, 1, 255, 255, 255]));
        }
        Ok(())
    }

    #[test]
    fn a_difference_needs_planes_of_one_size() -> Result<(), &'static str> {
        let (a, b) = (vec![1_u16; 12], vec![1_u16; 6]);
        let (a, b) = (
            Plane::packed(&a, 4, 3).ok_or("plane A")?,
            Plane::packed(&b, 3, 2).ok_or("plane B")?,
        );
        let display = DifferenceDisplay {
            signed: false,
            gain: 1,
        };
        assert_eq!(render_difference(&a, &b, 8, display, NATIVE, BOX), None);
        // A crop of a larger plane keeps its coordinates.
        let wide: Vec<u16> = (0..64).collect();
        let zero = vec![0_u16; 64];
        let (wide, zero) = (
            Plane::packed(&wide, 8, 8).ok_or("wide")?,
            Plane::packed(&zero, 8, 8).ok_or("zero")?,
        );
        let size = PictureBox {
            width: 2,
            height: 2,
        };
        let crop = render_difference(
            &wide,
            &zero,
            8,
            display,
            PictureView::Native { x: 6, y: 6 },
            size,
        )
        .ok_or("crop")?;
        assert_eq!(crop.view, PictureView::Native { x: 6, y: 6 });
        let grey: Vec<u8> = crop.pixels.iter().step_by(3).copied().collect();
        assert_eq!(grey, [54, 55, 62, 63]);
        Ok(())
    }

    #[test]
    fn bad_geometry_is_refused() {
        let samples = [0_u16; 10];
        assert!(Plane::packed(&samples, 4, 3).is_none());
        assert!(Plane::packed(&samples, 0, 1).is_none());
        assert!(Plane::new(Samples::Wide(&samples), 0, 2, 3, 1).is_none());
        assert!(Plane::packed(&samples, 5, 2).is_some());
    }
}
