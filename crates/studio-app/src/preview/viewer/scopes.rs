// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A single cancellable measurement of the displayed document output.

use super::{Command, Effect, PictureTarget, Preview, SampleRect, crop_origin, plane, sample_grid};
use crate::investigation::offline::ScopeLocation;
use studio_domain::preview::scopes::{PAGE_COLUMNS, ScopeQuery, SignalScope};

#[derive(Debug)]
pub(super) struct Scope {
    generation: u64,
    pub(super) query: ScopeQuery,
    /// The area to measure when this began. A report can name another one, and
    /// its values stay until the user moves the view.
    area: SampleRect,
    pub(super) digest: Box<studio_domain::analysis::SourceDigest>,
    data: SignalScope,
    expected: Option<Box<ScopeLocation>>,
    error: Option<String>,
}

/// The request, what it measured, and the values or why there are none.
type ScopeResult<'a> = (u64, &'a ScopeQuery, Result<&'a SignalScope, &'a str>);

impl Scope {
    fn result(&self) -> Option<ScopeResult<'_>> {
        self.pending().is_none().then(|| {
            let data = self.error.as_deref().map_or(Ok(&self.data), Err);
            (self.generation, &self.query, data)
        })
    }

    pub(super) fn pending(&self) -> Option<u64> {
        (self.error.is_none() && self.data.columns.len() < self.query.region.width as usize)
            .then_some(self.generation)
    }

    pub(super) fn fail(&mut self, message: &str) {
        self.data = SignalScope::default();
        self.error = Some(message.to_owned());
    }

    fn append(&mut self, first: u32, page: SignalScope) -> bool {
        let region = self.query.region;
        let bins = 1_usize << self.query.info.bit_depth;
        let start = first as usize;
        if start != self.data.columns.len()
            || page.columns.len() != PAGE_COLUMNS.min((region.width as usize).saturating_sub(start))
            || page.columns.is_empty()
        {
            return false;
        }
        if first == 0 {
            if page.histogram.len() != bins
                || page.histogram.iter().copied().map(u64::from).sum::<u64>()
                    != u64::from(region.width) * u64::from(region.height)
            {
                return false;
            }
            let output = self.query.output;
            if let Some(row) = &page.hdr {
                use studio_domain::layers::{LayerFact, LayerScope};
                if row.origin.is_none()
                    || row.origin != output.showing_offset
                    || row.scope
                        != (LayerScope::Extended {
                            id: output.extended_layer,
                        })
                    || !matches!(
                        row.fact,
                        LayerFact::Hdr { embedded, temporal, .. }
                            if embedded == output.embedded_layer && temporal == output.temporal_layer
                    )
                {
                    return false;
                }
            }
            self.data.histogram = page.histogram;
            self.data.hdr = page.hdr;
        } else if page.hdr.is_some() || !page.histogram.is_empty() {
            return false;
        }
        if !page.columns.iter().all(|&[lo, hi]| {
            lo <= hi
                && usize::from(hi) < bins
                && self.data.histogram[usize::from(lo)] > 0
                && self.data.histogram[usize::from(hi)] > 0
        }) {
            return false;
        }
        self.data.columns.extend(page.columns);
        if self.pending().is_some() {
            return true;
        }
        let codes = &self.data.histogram;
        self.data.columns.iter().map(|c| usize::from(c[0])).min()
            == codes.iter().position(|&n| n > 0)
            && self.data.columns.iter().map(|c| usize::from(c[1])).max()
                == codes.iter().rposition(|&n| n > 0)
    }
}

impl super::Viewer {
    /// The picture or its view changed, so the measurement is only a drawing now.
    pub(super) fn retire_scope(&mut self) {
        if let Some(scope) = self.scope.take()
            && scope.pending().is_none()
        {
            self.scope_before = Some(scope).filter(|scope| scope.error.is_none());
        }
    }

    /// The user stopped `query`. It waits for Measure.
    pub(crate) fn cancel_scope(&mut self, query: Option<ScopeQuery>) {
        self.scope_cancelled = query;
        self.scope_before = None;
    }
}

impl Preview {
    pub(crate) fn scope_job(&self) -> Option<u64> {
        self.viewer.scope.as_ref().and_then(Scope::pending)
    }

    pub(crate) fn scope_running(&self) -> bool {
        self.scope_job().is_some()
    }

    /// The panel says that a measurement runs. The next one after a step says
    /// it only when it is late.
    pub(crate) fn scope_busy(&self) -> bool {
        self.scope_running()
            && (self.viewer.scope_before.is_none() || !self.document_progress.is_empty())
    }

    pub(crate) fn scope_partial(&self) -> bool {
        matches!(self.on_screen().and_then(|s|s.target.as_ref()),
            Some(PictureTarget::Document { fingerprint, digest, .. }) if digest.bytes < fingerprint.len)
    }

    pub(crate) const fn scope_whole(&self) -> bool {
        self.viewer.scope_whole
    }

    /// The measurement of what the user sees: the part of the plane in view,
    /// or all of it.
    pub(crate) fn scope_query(&self) -> Option<ScopeQuery> {
        let header = &self.shown.as_ref()?.picture.header;
        let rect = self.viewer.rect()?;
        if self.viewer.canvas.is_some() || !self.has_samples() {
            return None;
        }
        Some(ScopeQuery {
            output: header.output?,
            info: **header.document_info.as_ref()?,
            grain: header.options.grain,
            plane: plane(header.options.surface),
            region: if self.viewer.scope_whole {
                SampleRect { x: 0, y: 0, ..rect }
            } else {
                let (x, y) = crop_origin(header.view);
                let (width, height) = sample_grid(
                    header.view,
                    (rect.width, rect.height),
                    (header.width, header.height),
                );
                SampleRect {
                    x,
                    y,
                    width,
                    height,
                }
            },
        })
    }

    pub(crate) fn scope_result(&self) -> Option<ScopeResult<'_>> {
        self.viewer.scope.as_ref()?.result()
    }

    /// The measurement to draw: the complete one, or the one of the previous
    /// picture until then. Reports use only [`Self::scope_result`].
    pub(crate) fn scope_drawn(&self) -> Option<ScopeResult<'_>> {
        self.paused_header()
            .filter(|_| self.viewer.canvas.is_none())?;
        self.scope_result()
            .or_else(|| self.viewer.scope_before.as_ref()?.result())
    }

    pub(crate) fn report_scope(
        &self,
        doc: &crate::analysis::Document,
    ) -> Option<(&ScopeQuery, &SignalScope)> {
        let (_, query, result) = self.scope_result()?;
        let scope = self.viewer.scope.as_ref()?;
        let target = self.shown.as_ref()?.target.as_ref()?;
        let PictureTarget::Document {
            document,
            digest,
            selection,
            ..
        } = target
        else {
            return None;
        };
        let shown = self.scope_query()?;
        (self.on_side(target)
            && *document == doc.id()
            && !doc.source_changed()
            && doc.digest()? == digest.as_ref()
            && *selection == doc.layer_decode_selection()
            && *digest == scope.digest
            && *query
                == ScopeQuery {
                    region: query.region,
                    ..shown
                })
        .then_some((query, result.ok()?))
    }

    pub(crate) fn scope_repeated(&self) -> bool {
        self.viewer
            .scope
            .as_ref()
            .is_some_and(|s| s.expected.is_some() && s.pending().is_none() && s.error.is_none())
    }

    /// Measures the area in view for the shown Scopes panel. A result, a
    /// failure and an area that the user cancelled stay as they are.
    pub(crate) fn load_scope(&mut self) -> Vec<Effect> {
        // Another area replaces the measurement that runs. Other reads go first.
        let reading = self.waiting() && !self.scope_running();
        if reading || self.is_playing() || self.moving_view() {
            return Vec::new();
        }
        let Some(query) = self.scope_query() else {
            return Vec::new();
        };
        let current = self.viewer.scope.as_ref();
        if current.is_some_and(|scope| scope.area == query.region)
            || self.viewer.scope_cancelled == Some(query)
        {
            return Vec::new();
        }
        self.viewer.retire_scope();
        self.start_scope(query.region, None)
    }

    /// Measures again after the user cancelled, or after a failure.
    pub(crate) fn measure_scope(&mut self) -> Vec<Effect> {
        if self.scope_running() {
            return Vec::new();
        }
        self.viewer.scope = None;
        self.viewer.scope_cancelled = None;
        self.load_scope()
    }

    pub(crate) fn choose_scope_area(&mut self, whole: bool) -> Vec<Effect> {
        self.viewer.scope_whole = whole;
        self.dirty.view = true;
        self.load_scope()
    }

    pub(crate) fn start_scope(
        &mut self,
        region: SampleRect,
        expected: Option<Box<ScopeLocation>>,
    ) -> Vec<Effect> {
        let Some(mut query) = self.scope_query() else {
            return Vec::new();
        };
        let Some(target) = self.shown.as_ref().and_then(|s| s.target.as_ref()) else {
            return Vec::new();
        };
        let PictureTarget::Document {
            digest, selection, ..
        } = target
        else {
            return Vec::new();
        };
        if !self.can_sample() {
            return Vec::new();
        }
        let selection = *selection;
        let digest = digest.clone();
        let target = target.clone();
        if self.viewer.scope.is_some() {
            // A report replaces the values of this picture.
            self.viewer.scope_before = None;
        }
        self.viewer.scope_cancelled = None;
        let area = query.region;
        query.region = region;
        // An invalid region sends no replacement command to the worker.
        let mut out = if self.viewer.pending_sample().is_some() {
            self.cancel_sample()
        } else {
            self.begin_inspection()
        };
        let generation = self.take_generation();
        let mut scope = Scope {
            generation,
            digest,
            query,
            area,
            data: SignalScope::default(),
            expected,
            error: None,
        };
        if scope
            .expected
            .as_ref()
            .is_some_and(|saved| saved.query != query || saved.selection != selection)
        {
            scope.fail("The output or color information differs from the report. Select the matching source.");
        } else if !super::valid_scope(&query) {
            scope
                .fail("The area is not a part of this picture, or it is wider than 65536 samples.");
        } else {
            out.push(Effect {
                request_id: generation,
                command: Command::PictureScope {
                    generation,
                    target,
                    query: Box::new(query),
                },
            });
        }
        self.viewer.scope = Some(scope);
        if !self.scope_running() {
            out.extend(self.pump());
        }
        out
    }

    pub(crate) fn scope_answer(
        &mut self,
        generation: u64,
        query: &ScopeQuery,
        first: u32,
        page: SignalScope,
    ) -> Vec<Effect> {
        let Some(scope) = self
            .viewer
            .scope
            .as_mut()
            .filter(|s| s.pending() == Some(generation))
        else {
            return Vec::new();
        };
        if *query != scope.query || !scope.append(first, page) {
            scope.fail("The measurement is incomplete or inconsistent. Run it again.");
        }
        if scope.pending().is_some() {
            return Vec::new();
        }
        if scope.error.is_none()
            && scope
                .expected
                .as_ref()
                .is_some_and(|saved| !saved.matches(&scope.data))
        {
            scope.fail("The HDR declarations or measured codes differ from the report. Check the source and decoder.");
        }
        self.dirty.view = true;
        self.document_progress.clear();
        self.pump()
    }
}
