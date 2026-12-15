// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A linked window onto a single, immutable stage capture policy.

use std::collections::VecDeque;

use studio_domain::blocks::{BlockCoverage, BlockEvidence, BlockEvidenceKind};
use studio_domain::preview::SampleRect;
use studio_domain::protocol::{BuildIdentity, Command};
use studio_domain::stages::{
    DecodeStage, STAGE_SIDE, StageRegion, StageSamples, StageStatus, StageTile, TileError,
};

use super::{Analysis, Asked, Document, Effect, Stages, coords};

// A misaligned 96 × 96 window intersects at most 4 × 4 tiles per operand.
// Each slot reserves a full tile even for short edges or unavailable data.
const SIDE: u32 = 3 * STAGE_SIDE;
const CACHE_BYTES: usize = 192 * 1024;
const SLOTS: usize = CACHE_BYTES / (STAGE_SIDE as usize * STAGE_SIDE as usize * size_of::<i32>());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    stage: DecodeStage,
    index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    key: Key,
    samples: Result<StageSamples, TileError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Browser {
    // All entries share the source, codec, frame, layers, plane, grain,
    // region and depth. Only the stage and tile index vary.
    pub(crate) scope: StageRegion,
    cache: VecDeque<Entry>,
    pending: Option<Key>,
    pub(crate) window: SampleRect,
}

fn contains(r: SampleRect, (x, y): (u32, u32)) -> bool {
    x >= r.x && x - r.x < r.width && y >= r.y && y - r.y < r.height
}

impl Browser {
    fn new(doc: &Document, bounds: &[String; 4]) -> Result<Self, &'static str> {
        let probe = doc
            .stages
            .evidence
            .as_ref()
            .filter(|e| {
                e.coverage == BlockCoverage::Complete
                    && Some(e.query.coded_offset) == doc.coded_offset()
                    && e.query.selection == doc.layer_decode_selection()
            })
            .ok_or("Capture the selected plane first.")?;
        let BlockEvidenceKind::Stages(plane) = probe.query.kind else {
            return Err("Capture the selected plane first.");
        };
        let reference = probe
            .stages
            .iter()
            .find(|s| s.stage == DecodeStage::Reference)
            .ok_or("The decoder did not report a reference plane.")?;
        let extent = reference.plane_extent.ok_or("The plane size is unknown.")?;
        let invalid = "Enter a region inside the plane. Leave both sizes empty for the full plane.";
        let region = if bounds[2].trim().is_empty() && bounds[3].trim().is_empty() {
            extent
        } else {
            let (x, y) = coords(&bounds[0], &bounds[1]).ok_or(invalid)?;
            let (width, height) = coords(&bounds[2], &bounds[3]).ok_or(invalid)?;
            SampleRect {
                x,
                y,
                width,
                height,
            }
        };
        let scope = StageRegion {
            document: doc.id(),
            digest: doc
                .summary()
                .and_then(|s| s.digest.as_deref())
                .ok_or("Reopen the source to verify its identity.")?
                .clone(),
            codec_revision: String::new(),
            frame: probe.frame.ok_or("Select a coded frame.")?,
            selection: probe.query.selection,
            plane: plane.plane,
            include_grain: plane.include_grain,
            stage: DecodeStage::Reference,
            bit_depth: reference.bit_depth,
            extent,
            region,
        };
        let mut browser = Self {
            scope,
            window: region,
            pending: None,
            cache: VecDeque::new(),
        };
        browser.scope.tile_count().ok_or(invalid)?;
        browser.zoom(0, None);
        Ok(browser)
    }

    pub(super) fn zoom(&mut self, zoom: i32, anchor: Option<(u32, u32)>) {
        let r = self.scope.region;
        let w = &mut self.window;
        let factor = 1 << zoom;
        w.width = r.width.min(SIDE).div_ceil(factor);
        w.height = r.height.min(SIDE).div_ceil(factor);
        if let Some((x, y)) = anchor.filter(|p| contains(r, *p)) {
            w.x = x.saturating_sub(w.width / 2);
            w.y = y.saturating_sub(w.height / 2);
        }
        self.pan(0, 0);
    }

    pub(super) fn pan(&mut self, dx: i32, dy: i32) {
        let r = self.scope.region;
        let w = &mut self.window;
        w.x =
            w.x.saturating_add_signed(dx)
                .clamp(r.x, r.x + r.width - w.width);
        w.y =
            w.y.saturating_add_signed(dy)
                .clamp(r.y, r.y + r.height - w.height);
    }

    pub(super) fn reveal(&mut self, point: (u32, u32), zoom: i32) -> bool {
        if !contains(self.scope.region, point) {
            return false;
        }
        if !contains(self.window, point) {
            self.zoom(zoom, Some(point));
        }
        true
    }

    pub(super) fn contains(&self, point: (u32, u32)) -> bool {
        contains(self.window, point)
    }

    fn index(&self, x: u32, y: u32) -> u64 {
        let r = self.scope.region;
        let columns = u64::from(r.width.div_ceil(STAGE_SIDE));
        u64::from((y - r.y) / STAGE_SIDE) * columns + u64::from((x - r.x) / STAGE_SIDE)
    }

    fn visible(&self) -> impl Iterator<Item = u64> {
        let r = self.scope.region;
        let w = self.window;
        let left = (w.x - r.x) / STAGE_SIDE;
        let right = (w.x - r.x + w.width - 1) / STAGE_SIDE;
        let top = (w.y - r.y) / STAGE_SIDE;
        let bottom = (w.y - r.y + w.height - 1) / STAGE_SIDE;
        let columns = u64::from(r.width.div_ceil(STAGE_SIDE));
        (top..=bottom).flat_map(move |row| {
            (left..=right).map(move |col| u64::from(row) * columns + u64::from(col))
        })
    }

    fn entry(&self, key: Key) -> Option<&Entry> {
        self.cache.iter().find(|entry| entry.key == key)
    }

    fn tile(&self, key: Key) -> StageTile {
        StageTile {
            explain: false,
            capture: StageRegion {
                stage: key.stage,
                ..self.scope.clone()
            },
            index: key.index,
        }
    }

    fn next(&self, selected: [DecodeStage; 2], sample: Option<(u32, u32)>) -> Option<Key> {
        let priority = sample
            .filter(|p| contains(self.window, *p))
            .map(|(x, y)| self.index(x, y));
        priority
            .into_iter()
            .chain(self.visible())
            .flat_map(|index| selected.map(|stage| Key { stage, index }))
            .find(|key| {
                (key.stage != DecodeStage::Grain || self.scope.include_grain)
                    && self.entry(*key).is_none()
            })
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn accept(
        &mut self,
        mut evidence: BlockEvidence,
        selected: [DecodeStage; 2],
    ) -> Result<(), TileError> {
        let key = self.pending.take().ok_or(TileError::Stale)?;
        let samples = match self.tile(key).samples(&evidence) {
            Ok(_) => {
                let mut samples = evidence.stages.pop().ok_or(TileError::Mismatch)?;
                samples.samples.shrink_to_fit();
                Ok(samples)
            }
            // Record a hole once. Other visible tiles and the other
            // operand can still supply exact values.
            Err(error @ (TileError::Unavailable(_) | TileError::Incomplete(_))) => Err(error),
            Err(error) => return Err(error),
        };
        if !selected.contains(&key.stage) || !self.visible().any(|i| i == key.index) {
            return Ok(());
        }
        if self.cache.len() == SLOTS {
            // Evict the oldest off-screen entry. Keep both visible operands
            // so that requesting the last tile cannot displace the first.
            let at = self
                .cache
                .iter()
                .position(|entry| {
                    !selected.contains(&entry.key.stage)
                        || !self.visible().any(|i| i == entry.key.index)
                })
                .ok_or(TileError::Mismatch)?;
            self.cache.remove(at);
        }
        self.cache.push_back(Entry { key, samples });
        Ok(())
    }

    pub(crate) fn at(&self, stage: DecodeStage, point: (u32, u32)) -> Option<&StageSamples> {
        if !contains(self.window, point) {
            return None;
        }
        self.entry(Key {
            stage,
            index: self.index(point.0, point.1),
        })?
        .samples
        .as_ref()
        .ok()
    }

    pub(crate) fn coverage(&self, stage: DecodeStage) -> String {
        if stage == DecodeStage::Grain && !self.scope.include_grain {
            return "Grain is off".into();
        }
        let (mut ready, mut skipped, mut total) = (0, 0, 0);
        for index in self.visible() {
            total += 1;
            if let Some(entry) = self.entry(Key { stage, index }) {
                match &entry.samples {
                    Err(error) => return format!("Tile {index} · {error}"),
                    Ok(samples) => {
                        ready += 1;
                        skipped += usize::from(samples.status == StageStatus::Skipped);
                    }
                }
            }
        }
        if ready < total {
            format!("{ready}/{total} tiles · Missing samples")
        } else if skipped == 0 {
            format!("{total} tiles · Applied")
        } else if skipped == total {
            format!("{total} tiles · Skipped")
        } else {
            format!("{total} tiles · {skipped} skipped")
        }
    }

    /// Build a small display window only when every contributing tile is
    /// available. A missing row never becomes a black or interpolated pixel.
    pub(crate) fn assemble(&self, stage: DecodeStage) -> Option<StageSamples> {
        let w = self.window;
        let mut samples = Vec::with_capacity((w.width * w.height) as usize);
        let mut status = StageStatus::Skipped;
        for y in w.y..w.y + w.height {
            let mut x = w.x;
            while x < w.x + w.width {
                let tile = self.at(stage, (x, y))?;
                let r = tile.region?;
                let count = (r.x + r.width).min(w.x + w.width) - x;
                let start = ((y - r.y) * r.width + (x - r.x)) as usize;
                samples.extend_from_slice(tile.samples.get(start..start + count as usize)?);
                if tile.status == StageStatus::Applied {
                    status = StageStatus::Applied;
                }
                x += count;
            }
        }
        Some(StageSamples {
            stage,
            status,
            bit_depth: self.scope.bit_depth,
            region: Some(w),
            plane_extent: Some(self.scope.extent),
            samples,
        })
    }
}

impl Document {
    /// The full selected region, independent of pan, zoom and display gain.
    #[must_use]
    pub fn stage_export(&self, right: bool) -> Option<StageRegion> {
        let browser = self.stages.browser.as_ref()?;
        let stage = self.stages.selected()[usize::from(right)];
        let scope = &browser.scope;
        if self.evidence.tab != super::TAB
            || self.layers.shown
            || self.source_changed()
            || !self.block_query_ready()
            || self.stages.busy()
            || self.stages.input_error.is_some()
            || self.stages.failure.is_some()
            || self.coded_offset() != Some(scope.frame.coded_offset)
            || self.layer_decode_selection() != scope.selection
            || self.summary()?.fingerprint.len != scope.digest.bytes
            || scope.codec_revision.is_empty()
            || scope.export_replay_limit().is_err()
            || !browser.visible().all(|index| {
                browser
                    .entry(Key { stage, index })
                    .is_some_and(|entry| entry.samples.is_ok())
            })
        {
            return None;
        }
        Some(StageRegion {
            stage,
            ..scope.clone()
        })
    }
}

impl Stages {
    pub(crate) fn selected(&self) -> [DecodeStage; 2] {
        self.selections.map(|i| DecodeStage::ALL[i])
    }
}

impl Analysis {
    pub(super) fn browse(&mut self, at: usize, bounds: &[String; 4], out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        if doc.stages.busy() || !doc.block_query_ready() {
            return;
        }
        let browser = match Browser::new(doc, bounds) {
            Ok(browser) => browser,
            Err(error) => {
                self.documents[at].stages.input_error = Some(error);
                return;
            }
        };
        let id = self.send(doc.id(), Asked::StageIdentity, out, |_| Command::Hello {
            client: BuildIdentity {
                name: crate::APP_NAME.into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
        });
        let stages = &mut self.documents[at].stages;
        stages.pending = Some(id);
        stages.trail = super::navigation::Trail::default();
        stages.replay = None;
        stages.explanation = None;
        stages.failure = None;
        stages.zoom = 0;
        stages.pan = (0, 0);
        stages.sample = Some((browser.window.x, browser.window.y));
        stages.browser = Some(Box::new(browser));
    }

    pub(in crate::analysis) fn stage_identity(
        &mut self,
        at: usize,
        id: u64,
        codec: Option<String>,
        out: &mut Vec<Effect>,
    ) {
        let stages = &mut self.documents[at].stages;
        if stages.pending != Some(id) {
            return;
        }
        stages.pending = None;
        let Some(codec) = codec.filter(|s| !s.is_empty()) else {
            stages.failure =
                Some("The engine did not report its codec revision. Reopen the source.".into());
            return;
        };
        if stages
            .replay
            .as_ref()
            .and_then(|r| r.saved.as_ref())
            .is_some_and(|s| !s.compatible(Some(&codec)))
        {
            stages.replay = None;
            stages.failure =
                Some("The engine or Studio build changed. Select the sample again.".into());
            return;
        }
        if let Some(browser) = &mut stages.browser {
            browser.scope.codec_revision = codec;
            self.next_stage_tile(at, out);
        }
    }

    pub(in crate::analysis) fn next_stage_tile(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let selected = doc.stages.selected();
        if doc.stages.busy() || doc.stages.failure.is_some() || !doc.block_query_ready() {
            return;
        }
        let Some(browser) = &mut doc.stages.browser else {
            if doc.stages.replay.is_some() && doc.stages.evidence.is_some() {
                self.prepare_operation(at, out);
            }
            return;
        };
        if browser.scope.codec_revision.is_empty() {
            return;
        }
        let Some(key) = browser.next(selected, doc.stages.sample) else {
            self.finish_operation(at, out);
            return;
        };
        let tile = browser.tile(key);
        let Some(query) = tile.query() else {
            return;
        };
        browser.pending = Some(key);
        let document = doc.id;
        let id = self.send(document, Asked::Blocks(query), out, |_| {
            Command::AnalysisStageTile {
                tile: Box::new(tile),
            }
        });
        self.documents[at].stages.pending = Some(id);
    }
}
