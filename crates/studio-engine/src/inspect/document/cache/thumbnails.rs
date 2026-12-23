// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Disposable filmstrip pixels shared by the inspection and preview processes.
//! A collision in this direct-mapped cache is a miss. Sequential outputs occupy
//! adjacent slots so a clip does not evict its own thumbnails before wraparound.

use super::{Cache, ENTRY_PREFIX, MAGIC, SHA_BYTES, busy, invalid};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use studio_domain::analysis::{FILMSTRIP_DIR_VAR, SourceDigest};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{
    GrainPolicy, PictureBox, PictureHeader, PictureOrigin, PictureSurface, PictureView,
};

const DIRECTORY: &str = "analysis-thumbnails";
const SLOTS: u64 = 2 * studio_domain::preview::SAVED_THUMBNAILS;
const SIZE: PictureBox = PictureBox::FILMSTRIP;
const MAX_HEADER: usize = 4096;
const MAX_RECORD: usize =
    MAGIC.len() + 2 * SHA_BYTES + 4 + MAX_HEADER + SIZE.width as usize * SIZE.height as usize * 3;

pub(crate) struct Thumbnails {
    cache: Cache,
    key: [u8; SHA_BYTES],
}

fn directory() -> io::Result<Option<Cache>> {
    std::env::var_os(FILMSTRIP_DIR_VAR)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| Cache::in_directory(&path, DIRECTORY))
        .transpose()
}

impl Thumbnails {
    pub(crate) fn open(digest: &SourceDigest, selection: LayerDecodeSelection) -> Option<Self> {
        Self::new(directory().ok()??, digest, selection)
    }

    fn new(cache: Cache, digest: &SourceDigest, selection: LayerDecodeSelection) -> Option<Self> {
        let mut hash = Sha256::new();
        hash.update(cache.compatibility);
        hash.update(b"filmstrip-rgb-v2");
        hash.update(SIZE.width.to_le_bytes());
        hash.update(SIZE.height.to_le_bytes());
        hash.update(serde_json::to_vec(&(digest, selection)).ok()?);
        if let Ok(_lock) = cache.lock() {
            let _ = cache.remove_staging();
        }
        Some(Self {
            cache,
            key: hash.finalize().into(),
        })
    }

    pub(crate) fn clear() -> io::Result<()> {
        if let Some(cache) = directory()? {
            let _lock = cache.lock()?;
            cache.remove_staging()?;
            // Avoid holding thousands of handles simultaneously.
            for entry in cache.entries()?.into_iter().filter(|e| e.owned) {
                let file = cache.exclusive_entry(&entry.path)?.ok_or_else(busy)?;
                cache.remove_file(&entry.path, &file)?;
            }
        }
        Ok(())
    }

    fn slot(&self, ordinal: u64, grain: GrainPolicy) -> PathBuf {
        let start = u64::from(u16::from_le_bytes([self.key[0], self.key[1]]));
        let offset = if grain == GrainPolicy::Apply {
            SLOTS / 2
        } else {
            0
        };
        let slot = (start + ordinal % SLOTS + offset) % SLOTS;
        self.cache
            .root
            .join(format!("{ENTRY_PREFIX}{slot:016x}-{:064x}", 0))
    }

    pub(crate) fn get(&self, index: u64, grain: GrainPolicy) -> Option<(PictureHeader, Vec<u8>)> {
        let (mut header, pixels) = self
            .read(index, GrainPolicy::Skip)
            .filter(|(h, _)| {
                h.options.grain == grain || h.document_info.as_ref().is_some_and(|i| !i.film_grain)
            })
            .or_else(|| {
                (grain == GrainPolicy::Apply)
                    .then(|| self.read(index, grain))
                    .flatten()
            })?;
        header.options.grain = grain;
        Some((header, pixels))
    }

    fn read(&self, index: u64, slot: GrainPolicy) -> Option<(PictureHeader, Vec<u8>)> {
        let path = self.slot(index, slot);
        let file = self.cache.open_regular(&path).ok()??;
        self.cache.check_file(&path, &file).ok()?;
        let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if size > MAX_RECORD {
            return None;
        }
        let mut bytes = Vec::with_capacity(size);
        file.take(MAX_RECORD as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        let (data, checksum) = bytes.split_at_checked(size.checked_sub(SHA_BYTES)?)?;
        let row = data.strip_prefix(MAGIC)?.strip_prefix(&self.key)?;
        if Sha256::digest(data)[..] != *checksum {
            return None;
        }
        let (prefix, row) = row.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*prefix) as usize;
        if len > MAX_HEADER {
            return None;
        }
        let (encoded, pixels) = row.split_at_checked(len)?;
        let header: PictureHeader = serde_json::from_slice(encoded).ok()?;
        if header.frame != index
            || header.origin != PictureOrigin::Document
            || header.output?.ordinal != index
            || header.document_info.is_none()
            || header.options.surface != PictureSurface::Rgb
            || header.options.grain != slot
            || header.planar
            || header.view != PictureView::Fit
            || header.width > SIZE.width
            || header.height > SIZE.height
            || header.payload_len()? as usize != pixels.len()
        {
            return None;
        }
        Some((header, pixels.to_vec()))
    }

    pub(crate) fn put(&self, header: &PictureHeader, pixels: &[u8]) -> io::Result<()> {
        let mut header = header.clone();
        if header
            .document_info
            .as_ref()
            .is_some_and(|info| !info.film_grain)
        {
            header.options.grain = GrainPolicy::Skip;
        }
        let path = self.slot(header.frame, header.options.grain);
        let encoded = serde_json::to_vec(&header)?;
        if encoded.len() > MAX_HEADER
            || pixels.len() > usize::from(SIZE.width) * usize::from(SIZE.height) * 3
        {
            return Err(invalid("Oversized thumbnail."));
        }
        let len = u32::try_from(encoded.len()).map_err(|_| invalid("Oversized thumbnail."))?;
        let _lock = self.cache.lock()?;
        let mut temp = self.cache.stage()?;
        let mut write = || {
            let mut checksum = Sha256::new();
            for bytes in [
                MAGIC.as_slice(),
                &self.key,
                &len.to_le_bytes(),
                &encoded,
                pixels,
            ] {
                checksum.update(bytes);
                temp.write_all(bytes)?;
            }
            temp.write_all(&checksum.finalize())?;
            self.cache.check_file(temp.path(), temp.as_file())?;
            if self.cache.open_regular(&path)?.is_some() {
                let old = self.cache.exclusive_entry(&path)?.ok_or_else(busy)?;
                self.cache.remove_file(&path, &old)?;
            }
            Ok::<_, io::Error>(())
        };
        if let Err(error) = write() {
            let _ = self.cache.remove_file(temp.path(), temp.as_file());
            return Err(error);
        }
        self.cache.publish(temp, &path)
    }
}
