// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Answered pictures, bounded in bytes.

use std::collections::HashSet;
use std::ops::Range;

use studio_domain::preview::{PICTURE_BYTES_PER_PIXEL, PictureBox, PictureFrame, SAVED_THUMBNAILS};

use super::{CACHE_BYTES, Key};
use crate::engine::Picture;

const fn bytes_of(size: PictureBox) -> usize {
    size.width as usize * size.height as usize * PICTURE_BYTES_PER_PIXEL as usize
}

const THUMBNAIL_BYTES: usize = bytes_of(PictureBox::FILMSTRIP);

/// Pictures up to `limit` bytes, oldest use first out.
#[derive(Debug)]
pub(super) struct Store {
    limit: usize,
    pub(super) entries: Vec<(Key, Picture)>,
    pub(super) bytes: usize,
}

impl Store {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            entries: Vec::new(),
            bytes: 0,
        }
    }

    /// The frame goes first: it differs most often and costs the least.
    fn position(&self, key: &Key) -> Option<usize> {
        self.entries
            .iter()
            .position(|(k, _)| k.frame == key.frame && k == key)
    }

    /// The filmstrip cells `in_view` stay, however old they are.
    fn put(&mut self, key: Key, picture: Picture, in_view: &Range<u64>) {
        if let Some(index) = self.position(&key) {
            self.bytes -= self.entries.remove(index).1.bytes();
        }
        let size = picture.bytes();
        if size > self.limit {
            return;
        }
        self.entries.push((key, picture));
        self.bytes += size;
        while self.bytes > self.limit {
            let oldest = self.entries.iter().position(|(k, _)| match k.frame {
                PictureFrame::Filmstrip { index } => !in_view.contains(&index),
                _ => true,
            });
            self.bytes -= self.entries.remove(oldest.unwrap_or(0)).1.bytes();
        }
    }

    fn retain(&mut self, keep: impl Fn(&Key) -> bool) {
        self.entries.retain(|(k, _)| keep(k));
        self.bytes = self.entries.iter().map(|(_, p)| p.bytes()).sum();
    }
}

/// The answered pictures. Thumbnails have their own room, because one picture
/// of a 4K stage takes as much as 400 of them.
#[derive(Debug)]
pub(super) struct Cache {
    pub(super) pictures: Store,
    pub(super) thumbnails: Store,
}

impl Default for Cache {
    fn default() -> Self {
        #[allow(clippy::cast_possible_truncation)] // 1024 thumbnails.
        let thumbnails = SAVED_THUMBNAILS as usize * THUMBNAIL_BYTES;
        Self {
            pictures: Store::new(CACHE_BYTES),
            thumbnails: Store::new(thumbnails),
        }
    }
}

impl Cache {
    const fn store(&self, key: &Key) -> &Store {
        if bytes_of(key.size) <= THUMBNAIL_BYTES {
            &self.thumbnails
        } else {
            &self.pictures
        }
    }

    const fn store_mut(&mut self, key: &Key) -> &mut Store {
        if bytes_of(key.size) <= THUMBNAIL_BYTES {
            &mut self.thumbnails
        } else {
            &mut self.pictures
        }
    }

    pub(super) const fn bytes(&self) -> usize {
        self.pictures.bytes + self.thumbnails.bytes
    }

    pub(super) fn get(&mut self, key: &Key) -> Option<Picture> {
        let store = self.store_mut(key);
        let index = store.position(key)?;
        let entry = store.entries.remove(index);
        let picture = entry.1.clone();
        store.entries.push(entry);
        Some(picture)
    }

    pub(super) fn peek(&self, key: &Key) -> Option<&Picture> {
        let store = self.store(key);
        store.position(key).map(|index| &store.entries[index].1)
    }

    /// The newest picture that differs from `key` only in the plane or the grain.
    pub(super) fn other_view(&self, key: &Key) -> Option<&Picture> {
        let same = |k: &Key| {
            (k.frame, k.view, k.size, &k.target) == (key.frame, key.view, key.size, &key.target)
        };
        self.store(key)
            .entries
            .iter()
            .rev()
            .find(|(k, _)| same(k))
            .map(|(_, picture)| picture)
    }

    pub(super) fn contains(&self, key: &Key) -> bool {
        self.store(key).position(key).is_some()
    }

    /// The outputs whose filmstrip cells differ from `key` only in the frame.
    pub(super) fn cells(&self, key: &Key) -> HashSet<u64> {
        let mut key = key.clone();
        let cells = self.thumbnails.entries.iter();
        cells
            .filter_map(|(k, _)| {
                key.frame = k.frame;
                match k.frame {
                    PictureFrame::Filmstrip { index } if *k == key => Some(index),
                    _ => None,
                }
            })
            .collect()
    }

    pub(super) fn put(&mut self, key: Key, picture: Picture, in_view: &Range<u64>) {
        self.store_mut(&key).put(key, picture, in_view);
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&Key) -> bool) {
        self.pictures.retain(&keep);
        self.thumbnails.retain(&keep);
    }
}
