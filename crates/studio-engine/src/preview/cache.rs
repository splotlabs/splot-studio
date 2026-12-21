// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Recently sent presentation pictures, bounded in bytes.

use std::collections::VecDeque;

use studio_domain::preview::{PictureHeader, PictureView};

use super::Display;

/// The most pixel bytes kept: about 24 pictures at 1280×720.
pub const CACHE_BYTES: usize = 64 << 20;

/// Bounds retained headers and file paths even for one-pixel views.
const MAX_ENTRIES: usize = 256;

struct Entry<K> {
    key: K,
    display: Display,
    header: PictureHeader,
    pixels: Vec<u8>,
}

/// Pictures by file, frame, requested view and box; least recently used
/// first out.
pub struct Cache<K> {
    entries: VecDeque<Entry<K>>,
    bytes: usize,
}

impl<K> Default for Cache<K> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
        }
    }
}

impl<K: PartialEq> Cache<K> {
    /// A copy of the picture, if kept.
    pub fn get(
        &mut self,
        key: &K,
        index: u64,
        display: Display,
    ) -> Option<(PictureHeader, Vec<u8>)> {
        let at = self
            .entries
            .iter()
            .position(|e| e.key == *key && e.header.frame == index && e.display == display)?;
        let entry = self.entries.remove(at)?;
        let found = (entry.header.clone(), entry.pixels.clone());
        self.entries.push_back(entry);
        Some(found)
    }

    /// The latest native pixels for this output and transform, even if the
    /// requested position or zoom changed. A scaled Fit has a different grid.
    pub(super) fn previous(
        &self,
        key: &K,
        index: u64,
        display: Display,
    ) -> Option<(&PictureHeader, &[u8])> {
        if display.plane().is_some() {
            return None;
        }
        let entry = self.entries.iter().rev().find(|e| {
            e.key == *key
                && e.header.frame == index
                && e.display.options == display.options
                && crate::picture::stored_origin(&e.header).is_some()
        })?;
        Some((&entry.header, &entry.pixels))
    }

    /// Keeps a copy of the picture, dropping the oldest pictures over
    /// [`CACHE_BYTES`].
    pub fn put(&mut self, key: K, display: Display, header: &PictureHeader, pixels: &[u8]) {
        let bytes = pixels.len();
        if bytes > CACHE_BYTES {
            return;
        }
        // Keep one moving window per output and picture size. Reusing its
        // allocation also prevents a long drag from evicting other frames.
        let mut buffer = Vec::new();
        if display.view != PictureView::Fit
            && let Some(at) = self.entries.iter().rposition(|e| {
                e.key == key
                    && e.header.frame == header.frame
                    && e.display.options == display.options
                    && e.display.size == display.size
                    && e.header.view != PictureView::Fit
                    && e.pixels.len() == bytes
            })
            && let Some(old) = self.entries.remove(at)
        {
            buffer = old.pixels;
            self.bytes -= buffer.len();
            buffer.clear();
        }
        buffer.extend_from_slice(pixels);
        while self.entries.len() >= MAX_ENTRIES || self.bytes + bytes > CACHE_BYTES {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.pixels.len();
        }
        self.bytes += bytes;
        self.entries.push_back(Entry {
            key,
            display,
            header: header.clone(),
            pixels: buffer,
        });
    }

    /// Drops every picture of `key`'s file.
    pub fn forget(&mut self, key: &K) {
        self.forget_matching(|candidate| candidate == key);
    }

    /// Drops the pictures of every matching file.
    pub fn forget_matching(&mut self, matches: impl Fn(&K) -> bool) {
        self.entries.retain(|entry| !matches(&entry.key));
        self.bytes = self.entries.iter().map(|e| e.pixels.len()).sum();
    }

    /// Pixel bytes kept.
    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use studio_domain::preview::{PictureBox, PictureOptions, PictureView};

    use super::*;

    fn display(size: PictureBox) -> Display {
        Display {
            planar: false,
            view: PictureView::Fit,
            size,
            options: PictureOptions::default(),
        }
    }

    fn header(frame: u64) -> PictureHeader {
        use studio_domain::preview::{ColorBasis, ColorMatrix, PictureOrigin};
        PictureHeader {
            planar: false,
            generation: 0,
            origin: PictureOrigin::Result,
            output: None,
            options: PictureOptions::default(),
            document_info: None,
            frame,
            time: None,
            frame_count: None,
            width: 1,
            height: 1,
            frame_width: 1,
            frame_height: 1,
            view: PictureView::Fit,
            basis: ColorBasis {
                matrix: ColorMatrix::Bt709,
                assumed: true,
            },
        }
    }

    #[test]
    fn the_cache_checks_surface_and_grain() {
        use studio_domain::preview::{GrainPolicy, PictureSurface};

        let mut cache = Cache::default();
        let original = display(PictureBox::clamped(1, 1));
        let mut alternate = original;
        cache.put(1, original, &header(0), &[0; 3]);

        alternate.options.surface = PictureSurface::Y;
        assert!(cache.get(&1, 0, alternate).is_none());
        alternate.options.surface = PictureSurface::Rgb;
        alternate.options.grain = GrainPolicy::Skip;
        assert!(cache.get(&1, 0, alternate).is_none());
        assert!(cache.get(&1, 0, original).is_some());
    }

    #[test]
    fn moved_and_resized_views_match_fresh_rgb() -> Result<(), &'static str> {
        use crate::picture::{Frame, render, render_rgb};
        use studio_domain::preview::GrainPolicy;
        let mut cache = Cache::default();
        for depth in [8, 10] {
            let samples = |n, step| {
                (0..n)
                    .map(|i: u16| (i * step % 256) << (depth - 8))
                    .collect()
            };
            let planes = [samples(192, 7), samples(48, 13), samples(48, 19)];
            let frame = Frame::packed(&planes, [(16, 12), (8, 6), (8, 6)], depth).ok_or("frame")?;
            let mut h = header(u64::from(depth));
            h.frame_width = 16;
            h.frame_height = 12;
            let mut d = display(PictureBox::clamped(16, 12));
            // A full-size Fit supplies the same samples as 1:1, even after
            // a smaller thumbnail of the same output arrives.
            for (w, height) in [(16, 12), (8, 6)] {
                d.size = PictureBox::clamped(w, height);
                let fit = render(&frame, h.basis, d.view, d.size);
                h.width = fit.width;
                h.height = fit.height;
                cache.put(1, d, &h, &fit.pixels);
            }
            d.size = PictureBox::clamped(16, 12);
            d.view = PictureView::Native { x: 0, y: 0 };
            let (full, rgb) = cache.previous(&1, h.frame, d).ok_or("missing native Fit")?;
            assert_eq!((full.width, full.height), (16, 12));
            assert_eq!(rgb, render(&frame, h.basis, d.view, d.size).pixels);
            for (x, y, factor) in [
                (0, 0, 2),
                (1, 3, 2),
                (3, 2, 2),
                (2, 1, 2),
                (5, 3, 4),
                (12, 9, 4),
                (20, 1, 2),
            ] {
                d.view = PictureView::Zoom { x, y, factor };
                let expected = render(&frame, h.basis, d.view, d.size);
                let actual = render_rgb(
                    &frame,
                    h.basis,
                    d.view,
                    d.size,
                    cache.previous(&1, h.frame, d),
                );
                assert_eq!(actual.pixels, expected.pixels);
                h.view = actual.view;
                h.width = actual.width;
                h.height = actual.height;
                cache.put(1, d, &h, &actual.pixels);
                assert!(cache.previous(&1, h.frame, d).is_some());
                assert!(cache.previous(&2, h.frame, d).is_none());
                assert!(cache.previous(&1, h.frame + 1, d).is_none());
                let mut other = d;
                other.options.grain = GrainPolicy::Skip;
                assert!(cache.previous(&1, h.frame, other).is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn tiny_pictures_do_not_fill_the_cache_with_headers() {
        let mut cache = Cache::default();
        let display = display(PictureBox::clamped(1, 1));
        for index in 0..=MAX_ENTRIES as u64 {
            cache.put(1, display, &header(index), &[0; 3]);
        }
        assert!(cache.get(&1, 0, display).is_none());
        assert!(cache.get(&1, 1, display).is_some());
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
    }

    #[test]
    fn the_byte_budget_holds() {
        let mut cache = Cache::default();
        let display = display(PictureBox {
            width: 1280,
            height: 720,
        });
        let big = vec![0; CACHE_BYTES / 3];
        for index in 0..10 {
            cache.put(1, display, &header(index), &big);
            assert!(cache.bytes() <= CACHE_BYTES);
        }
        assert!(cache.get(&1, 9, display).is_some());
        assert!(cache.get(&1, 0, display).is_none());
        // A use keeps a picture: 7 was used, so 8 goes first.
        assert!(cache.get(&1, 7, display).is_some());
        cache.put(1, display, &header(10), &big);
        assert!(cache.get(&1, 8, display).is_none());
        cache.put(2, display, &header(0), &vec![0; CACHE_BYTES + 1]);
        assert!(cache.get(&2, 0, display).is_none());
        cache.forget(&1);
        assert_eq!(cache.bytes(), 0);
    }
}
