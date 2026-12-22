// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A single cancellable measurement of the displayed document output.

use super::{Command, Effect, PictureTarget, Preview, SampleRect, plane};
use studio_domain::preview::scopes::{MAX_COLUMNS, PAGE_COLUMNS, ScopeQuery, SignalScope};

#[derive(Debug)]
pub(super) struct Scope {
    generation: u64,
    pub(super) query: ScopeQuery,
    pub(super) digest: Box<studio_domain::analysis::SourceDigest>,
    data: SignalScope,
    error: Option<String>,
}

impl Scope {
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
            self.data.histogram = page.histogram;
        } else if !page.histogram.is_empty() {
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

impl Preview {
    pub(crate) fn scope_job(&self) -> Option<u64> {
        self.viewer.scope.as_ref().and_then(Scope::pending)
    }

    pub(crate) fn scope_running(&self) -> bool {
        self.scope_job().is_some()
    }

    pub(crate) fn scope_partial(&self) -> bool {
        matches!(self.shown.as_ref().and_then(|s|s.target.as_ref()),
            Some(PictureTarget::Document { fingerprint, digest, .. }) if digest.bytes < fingerprint.len)
    }

    pub(crate) fn scope_query(&self) -> Option<ScopeQuery> {
        let header = &self.shown.as_ref()?.picture.header;
        let rect = self.viewer.rect()?;
        if self.viewer.canvas.is_some() || !self.can_sample() {
            return None;
        }
        Some(ScopeQuery {
            output: header.output?,
            info: **header.document_info.as_ref()?,
            grain: header.options.grain,
            plane: plane(header.options.surface),
            region: SampleRect { x: 0, y: 0, ..rect },
        })
    }

    pub(crate) fn scope_result(&self) -> Option<(u64, &ScopeQuery, Result<&SignalScope, &str>)> {
        let scope = self.viewer.scope.as_ref()?;
        if scope.pending().is_some() {
            return None;
        }
        Some((
            scope.generation,
            &scope.query,
            scope.error.as_deref().map_or(Ok(&scope.data), Err),
        ))
    }

    /// Measures the whole visible plane for the shown Scopes panel. A result,
    /// a failure and a plane that the user cancelled stay as they are.
    pub(crate) fn load_scope(&mut self) -> Vec<Effect> {
        if self.viewer.scope.is_some() || self.waiting() || self.is_playing() || self.moving_view()
        {
            return Vec::new();
        }
        let Some(query) = self.scope_query() else {
            return Vec::new();
        };
        if self.viewer.scope_cancelled == Some(query) {
            return Vec::new();
        }
        let region = self
            .viewer
            .scope_region
            .filter(|(plane, _)| *plane == query)
            .map_or(query.region, |(_, region)| region);
        self.measure_scope(region)
    }

    pub(crate) fn measure_scope(&mut self, region: SampleRect) -> Vec<Effect> {
        let Some(mut query) = self.scope_query() else {
            return Vec::new();
        };
        let Some(target) = self.shown.as_ref().and_then(|s| s.target.as_ref()) else {
            return Vec::new();
        };
        let PictureTarget::Document { digest, .. } = target else {
            return Vec::new();
        };
        let digest = digest.clone();
        let target = target.clone();
        self.viewer.scope_cancelled = None;
        self.viewer.scope_region = Some((query, region));
        let bounds = query.region;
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
            data: SignalScope::default(),
            error: None,
        };
        if !matches!(query.info.bit_depth, 8 | 10)
            || !(1..=MAX_COLUMNS).contains(&region.width)
            || region.height == 0
            || region
                .x
                .checked_add(region.width)
                .is_none_or(|x| x > bounds.width)
            || region
                .y
                .checked_add(region.height)
                .is_none_or(|y| y > bounds.height)
        {
            scope.fail("Enter a nonempty region within the visible plane. The maximum width is 65536 samples.");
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
        self.dirty.view = true;
        self.document_progress.clear();
        self.pump()
    }
}
