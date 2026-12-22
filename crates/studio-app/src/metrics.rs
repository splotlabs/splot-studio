// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The quality measurement of the comparison in the Compare workspace.
//!
//! A measurement is one immutable [`MetricRequest`] made from the session.
//! A dedicated inspect process measures it, sends the rows as it goes and
//! keeps them for the report. This model holds the rows for the table and
//! the graph. It never holds a sample.
//!
//! A measurement belongs to the [`EvidenceIdentity`] of its request.
//! [`Metrics::sync`] drops it when the session has another identity: the
//! files, the codec, the film grain policy or the alignment changed. Its
//! ended form stays in a small store of earlier measurements, at most
//! [`EARLIER_MEASUREMENTS`], and comes back when the session has its
//! identity again. A pair never shows the values of another identity.
//!
//! The journal and an investigation file keep an ended measurement as a
//! [`SavedMetrics`]: its request, its coverage and the summed error of each
//! plane. No row and no sample is kept. A saved measurement applies only
//! while the identity of the session equals the identity of its request.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRefusal, MetricReportFormat, MetricRequest, MetricRow,
    SampleError, Scores, StructuralMetric, StructuralScores, VmafCapability, VmafModel,
    VmafPooledScores, VmafRequest, VmafRuntimeIdentity,
};
use studio_domain::compare::{ComparisonSession, EvidenceIdentity, Position, SideFiles};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Event};

use crate::changed_files::ChangedFiles;

/// A selectable quality metric policy in Compare and Experiment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MetricChoice {
    /// Native sample error (MSE and PSNR) only.
    #[default]
    SampleError,
    /// Native sample error plus a deterministic structural metric.
    Structural(StructuralMetric),
    /// Native sample error plus a pinned local VMAF request on SDR luma.
    Vmaf(VmafRequest),
}

impl MetricChoice {
    /// All built-in default choices in deterministic display order.
    pub const ALL: [Self; 7] = [
        Self::SampleError,
        Self::Structural(StructuralMetric::SsimWang2004Gaussian11V1),
        Self::Structural(StructuralMetric::MsSsimWang2003Gaussian11V1),
        Self::Vmaf(VmafRequest::new(VmafModel::VmafV061)),
        Self::Vmaf(VmafRequest::new(VmafModel::VmafV061Neg)),
        Self::Vmaf(VmafRequest::new(VmafModel::Vmaf4kV061)),
        Self::Vmaf(VmafRequest::new(VmafModel::Vmaf4kV061Neg)),
    ];

    /// Choices that are currently executable under `vmaf_capability`.
    /// Never includes an unavailable VMAF model.
    #[must_use]
    pub fn available(vmaf: Option<&VmafCapability>) -> Vec<Self> {
        let mut choices = vec![
            Self::SampleError,
            Self::Structural(StructuralMetric::SsimWang2004Gaussian11V1),
            Self::Structural(StructuralMetric::MsSsimWang2003Gaussian11V1),
        ];
        if let Some(cap) = vmaf
            && cap.available
        {
            for &model in &cap.available_models {
                choices.push(Self::Vmaf(VmafRequest::new(model)));
            }
        }
        choices
    }

    /// Reconstructs the exact choice (including VMAF `cpumask` and `threads`)
    /// from a measurement request.
    #[must_use]
    pub const fn from_request(request: &MetricRequest) -> Self {
        if let Some(vmaf) = request.vmaf {
            Self::Vmaf(vmaf)
        } else if let Some(structural) = request.structural {
            Self::Structural(structural)
        } else {
            Self::SampleError
        }
    }

    /// The structural metric, if selected.
    #[must_use]
    pub const fn structural(self) -> Option<StructuralMetric> {
        match self {
            Self::Structural(metric) => Some(metric),
            Self::SampleError | Self::Vmaf(_) => None,
        }
    }

    /// The VMAF model, if selected.
    #[must_use]
    pub const fn vmaf(self) -> Option<VmafModel> {
        match self {
            Self::Vmaf(req) => Some(req.model),
            Self::SampleError | Self::Structural(_) => None,
        }
    }

    /// The complete VMAF request (model, `cpumask`, `threads`), if selected.
    #[must_use]
    pub const fn vmaf_request(self) -> Option<VmafRequest> {
        match self {
            Self::Vmaf(req) => Some(req),
            Self::SampleError | Self::Structural(_) => None,
        }
    }

    /// Short display label for selectors.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SampleError => "MSE and PSNR",
            Self::Structural(StructuralMetric::SsimWang2004Gaussian11V1) => "SSIM",
            Self::Structural(StructuralMetric::MsSsimWang2003Gaussian11V1) => "MS-SSIM",
            Self::Vmaf(VmafRequest {
                model: VmafModel::VmafV061,
                ..
            }) => "VMAF v0.6.1",
            Self::Vmaf(VmafRequest {
                model: VmafModel::VmafV061Neg,
                ..
            }) => "VMAF v0.6.1 NEG",
            Self::Vmaf(VmafRequest {
                model: VmafModel::Vmaf4kV061,
                ..
            }) => "VMAF 4K v0.6.1",
            Self::Vmaf(VmafRequest {
                model: VmafModel::Vmaf4kV061Neg,
                ..
            }) => "VMAF 4K v0.6.1 NEG",
        }
    }
}

/// The notice when a file of the shown measurement changed after Studio read it.
const CHANGED: &str = "A file changed after Studio read it. The measurement does not apply. \
                       Compare the files again.";

/// The most ended measurements of other pairs that Studio keeps. The oldest
/// is dropped first.
pub const EARLIER_MEASUREMENTS: usize = 8;

/// Something the user did in the metrics section.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    /// Select the metric policy for the next measurement.
    Choose(MetricChoice),
    /// Select the metric policy at `index` of the available choices list.
    ChooseIndex(usize),
    /// Measure all matched pairs of the comparison.
    Measure,
    /// Stop the measurement. The rows before the stop are kept.
    Stop,
    /// Select the row at this index of the measured rows.
    Select(usize),
    /// Select the row that the graph shows at this share of its width.
    SelectAt(f32),
    /// Select the aligned pair with the lowest score.
    SelectLowest,
    /// Move the selection by a number of rows.
    Move(i32),
    /// The table shows this many whole rows from the first one on.
    View {
        /// The first row in view.
        first: usize,
        /// The whole rows that fit.
        rows: usize,
    },
    /// Export a report in this format. The window asks for the file.
    Export(MetricReportFormat),
}

/// What the session must do for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Start a new inspect process and send this measurement under this ID.
    Start(u64, Box<Command>),
    /// Send a command to the process of the measurement.
    Send(u64, Box<Command>),
    /// Let the process go.
    Stop,
}

/// Where a measurement is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The engine measures.
    Running,
    /// A stop was sent.
    Stopping,
    /// The engine ended the measurement and holds its rows.
    Ended(MetricEnd),
    /// The engine process ended or sent rows that the request does not hold.
    /// The engine did not check the files at the end, so Studio keeps no row.
    Interrupted(String),
}

/// One measurement and the rows received for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    id: u64,
    request: MetricRequest,
    rows: Vec<MetricRow>,
    phase: Phase,
    /// Verified VMAF runtime and model digest, when a VMAF run completed.
    vmaf_runtime: Option<VmafRuntimeIdentity>,
    /// The engine process lives: it measures, or it holds the rows for a report.
    held: bool,
    /// The tick of the record of changed files when the measurement started.
    since: u64,
    /// The canonical paths of the files of the comparison that it measures.
    files: SideFiles,
    /// The canonical paths of the files that the end of the engine read.
    read: SideFiles,
}

impl Measurement {
    /// The tick of the record of changed files when the measurement started.
    #[must_use]
    pub(crate) const fn since(&self) -> u64 {
        self.since
    }

    /// The canonical paths of the files of the comparison that it measures:
    /// the key of its scores.
    #[must_use]
    pub(crate) const fn files(&self) -> &SideFiles {
        &self.files
    }

    /// The canonical paths of the files that the engine read for the end:
    /// the files that the end verified or found changed.
    #[must_use]
    pub(crate) const fn read(&self) -> &SideFiles {
        &self.read
    }

    /// The engine process holds the rows. A report needs them.
    #[must_use]
    pub const fn held(&self) -> bool {
        self.held
    }

    /// What was asked.
    #[must_use]
    pub const fn request(&self) -> &MetricRequest {
        &self.request
    }

    /// The rows measured so far, in request order.
    #[must_use]
    pub fn rows(&self) -> &[MetricRow] {
        &self.rows
    }

    /// The structural aggregate of the measured pairs.
    #[must_use]
    pub fn structural_scores(&self) -> Option<StructuralScores> {
        StructuralScores::of(self.request.structural?, &self.rows, &self.request.format)
    }

    /// The pooled VMAF aggregate of the completed measurement, when requested.
    #[must_use]
    pub fn vmaf_scores(&self) -> Option<VmafPooledScores> {
        if self.request.vmaf.is_some() && self.end() == Some(&MetricEnd::Complete) {
            VmafPooledScores::of(&self.rows)
        } else {
            None
        }
    }

    /// The verified VMAF runtime and model digest, when a VMAF run completed.
    #[must_use]
    pub const fn vmaf_runtime(&self) -> Option<&VmafRuntimeIdentity> {
        self.vmaf_runtime.as_ref()
    }

    /// Where the measurement is.
    #[must_use]
    pub const fn phase(&self) -> &Phase {
        &self.phase
    }

    /// How the engine ended it. `None` while it runs and after an interruption.
    #[must_use]
    pub const fn end(&self) -> Option<&MetricEnd> {
        match &self.phase {
            Phase::Ended(end) => Some(end),
            _ => None,
        }
    }

    /// The engine still works on it.
    #[must_use]
    pub const fn active(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopping)
    }
}

/// An ended measurement without its rows, as the journal and an
/// investigation file keep it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedMetrics {
    /// What was measured, with the identity of its comparison.
    pub request: MetricRequest,
    /// The pairs measured, from the first pair of the request.
    pub measured: u64,
    /// How the measurement ended.
    pub end: MetricEnd,
    /// The sum of squared differences of Y, U and V over the measured pairs.
    pub sse: [u128; 3],
    /// The structural aggregate of the measured pairs, when requested and available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralScores>,
    /// The pooled VMAF aggregate of the completed measurement, when requested and available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafPooledScores>,
    /// The verified VMAF runtime and model digest, when a VMAF run completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf_runtime: Option<VmafRuntimeIdentity>,
}

impl SavedMetrics {
    fn of(measurement: &Measurement) -> Option<Self> {
        let scores = Scores::of(&measurement.rows, &measurement.request.format);
        Some(Self {
            request: measurement.request.clone(),
            measured: scores.pairs,
            end: measurement.end()?.clone(),
            sse: scores.planes.map(|plane| plane.sse),
            structural: measurement.structural_scores(),
            vmaf: measurement.vmaf_scores(),
            vmaf_runtime: measurement.vmaf_runtime.clone(),
        })
    }

    /// The summed error of each plane and of all planes.
    #[must_use]
    pub fn scores(&self) -> Scores {
        let format = &self.request.format;
        let mut scores = Scores {
            pairs: self.measured,
            ..Scores::default()
        };
        for plane in 0..format.planes() {
            let error = SampleError {
                sse: self.sse[plane],
                samples: u128::from(self.measured) * u128::from(format.plane_samples()[plane]),
            };
            scores.planes[plane] = error;
            scores.all.sse += error.sse;
            scores.all.samples += error.samples;
        }
        scores
    }

    /// Checks a saved measurement that came from a file.
    ///
    /// # Errors
    /// The reason, when a value is outside what a measurement can make.
    pub fn validate(&self) -> Result<(), &'static str> {
        self.request.validate()?;
        let (format, pairs) = (&self.request.format, self.request.coverage.pairs);
        if self.measured > pairs || (self.end == MetricEnd::Complete && self.measured != pairs) {
            return Err("The measured pair count does not fit the request.");
        }
        if matches!(
            self.end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ) && self.measured != 0
        {
            return Err("A source changed. Its measurement must contain no scores.");
        }
        // 2^20 pairs of 2^32 samples of at most 2^20 each fit 128 bits.
        let peak = u128::from(format.peak());
        let fits = (0..3).all(|plane| {
            let samples = format.plane_samples()[plane];
            let most = if plane < format.planes() {
                u128::from(self.measured) * u128::from(samples) * peak * peak
            } else {
                0
            };
            self.sse[plane] <= most
        });
        if !fits {
            return Err("A sum of squared differences is larger than the samples allow.");
        }
        match (self.request.structural, self.structural) {
            (Some(metric), Some(scores))
                if self.measured > 0 && scores.valid_for(metric, format) => {}
            (_, None) if self.measured == 0 || self.request.structural.is_none() => {}
            _ => return Err("The structural scores do not fit the request."),
        }
        match (self.request.vmaf, self.vmaf, &self.vmaf_runtime) {
            (Some(req), Some(scores), Some(runtime))
                if self.end == MetricEnd::Complete
                    && self.measured > 0
                    && scores.is_consistent()
                    && runtime.model == req.model
                    && runtime.model_sha256 == req.model.sha256()
                    && runtime.cpumask == req.cpumask
                    && runtime.threads > 0
                    && runtime.threads <= req.threads => {}
            (Some(_), None, None) if self.end != MetricEnd::Complete && self.measured == 0 => {}
            (None, None, None) => {}
            _ => return Err("The VMAF scores or runtime identity do not fit the request."),
        }
        Ok(())
    }

    /// Whether the measurement is a result of the comparison of `identity`.
    #[must_use]
    pub fn applies_to(&self, identity: Option<&EvidenceIdentity>) -> bool {
        identity == Some(&self.request.identity)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Export {
    request: u64,
    destination: PathBuf,
    partial: Option<PathBuf>,
    /// Why the journal could not record the temporary file.
    unrecorded: Option<String>,
}

/// The model of the metrics section.
#[derive(Debug, Default)]
pub struct Metrics {
    choice: MetricChoice,
    vmaf_capability: Option<VmafCapability>,
    measurement: Option<Measurement>,
    /// The last ended measurement, or the one the journal or an
    /// investigation file kept.
    saved: Option<SavedMetrics>,
    /// Ended measurements of other identities, oldest first. Each identity
    /// is here once.
    earlier: Vec<SavedMetrics>,
    selected: Option<usize>,
    /// The first row that the table shows, and the whole rows that fit.
    in_view: (usize, usize),
    export: Option<Export>,
    /// The format of the report whose Save dialog is open.
    asking: Option<MetricReportFormat>,
    notice: Option<String>,
    next_id: u64,
    dirty: bool,
}

impl Metrics {
    /// The measurement, when there is one.
    #[must_use]
    pub const fn measurement(&self) -> Option<&Measurement> {
        self.measurement.as_ref()
    }

    /// The last ended measurement without its rows, or the one that was
    /// restored. It is kept until a new measurement starts.
    #[must_use]
    pub const fn saved(&self) -> Option<&SavedMetrics> {
        self.saved.as_ref()
    }

    /// The ended measurements of other pairs, oldest first.
    #[must_use]
    pub fn earlier(&self) -> &[SavedMetrics] {
        &self.earlier
    }

    /// The model with the measurements that the journal kept.
    #[must_use]
    pub fn restored(saved: Option<SavedMetrics>, earlier: Vec<SavedMetrics>) -> Self {
        let mut metrics = Self {
            choice: saved.as_ref().map_or(MetricChoice::SampleError, |saved| {
                MetricChoice::from_request(&saved.request)
            }),
            saved,
            ..Self::default()
        };
        for kept in earlier {
            metrics.keep(kept);
        }
        metrics
    }

    /// Puts an ended measurement into the store of earlier ones. One that
    /// measured no pair and did not complete verified nothing: it does not
    /// take the place of a kept measurement of the same identity.
    fn keep(&mut self, saved: SavedMetrics) {
        let verified_nothing = saved.measured == 0 && saved.end != MetricEnd::Complete;
        if verified_nothing
            && self
                .earlier
                .iter()
                .any(|kept| kept.request.identity == saved.request.identity)
        {
            return;
        }
        self.earlier
            .retain(|kept| kept.request.identity != saved.request.identity);
        self.earlier.push(saved);
        if self.earlier.len() > EARLIER_MEASUREMENTS {
            self.earlier.remove(0);
        }
    }

    /// An investigation file replaces the measurement with the one it kept.
    pub(crate) fn replace(&mut self, saved: Option<SavedMetrics>) -> Vec<Effect> {
        let effects = if self.measurement.take().is_some() {
            vec![Effect::Stop]
        } else {
            Vec::new()
        };
        if let Some(earlier) = self.saved.take() {
            self.keep(earlier);
        }
        self.choice = saved.as_ref().map_or(MetricChoice::SampleError, |saved| {
            MetricChoice::from_request(&saved.request)
        });
        self.saved = saved;
        self.selected = None;
        self.asking = None;
        self.notice = None;
        self.dirty = true;
        effects
    }

    /// The index of the selected row.
    #[must_use]
    pub const fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The selected row: the output ordinals of its pair and its error.
    #[must_use]
    pub fn selected_row(&self) -> Option<&MetricRow> {
        self.measurement.as_ref()?.rows.get(self.selected?)
    }

    /// A message about the last action.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Whether the model changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub(crate) fn update_busy(&self) -> bool {
        self.measurement.as_ref().is_some_and(Measurement::active)
            || self.export.is_some()
            || self.asking.is_some()
    }

    /// The engine process must stay: it measures, or it holds the rows for a report.
    pub(crate) fn needs_worker(&self) -> bool {
        self.measurement
            .as_ref()
            .is_some_and(|m| m.held && !matches!(m.phase, Phase::Interrupted(_)))
    }

    /// A report can be exported: the engine ended the measurement and holds
    /// its rows, and no export runs.
    #[must_use]
    pub fn can_export(&self) -> bool {
        self.export.is_none()
            && self
                .measurement
                .as_ref()
                .is_some_and(|m| m.held && m.end().is_some())
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The selected metric policy for the next measurement.
    #[must_use]
    pub const fn choice(&self) -> MetricChoice {
        self.choice
    }

    /// The structural metric selected for the next measurement.
    #[must_use]
    pub const fn structural(&self) -> Option<StructuralMetric> {
        self.choice.structural()
    }

    /// The VMAF model selected for the next measurement.
    #[must_use]
    pub const fn vmaf(&self) -> Option<VmafModel> {
        self.choice.vmaf()
    }

    /// The VMAF capability reported by the engine handshake.
    #[must_use]
    pub const fn vmaf_capability(&self) -> Option<&VmafCapability> {
        self.vmaf_capability.as_ref()
    }

    /// Updates the reported engine VMAF capability without silently altering
    /// any restored or user-selected metric policy.
    pub fn set_vmaf_capability(&mut self, capability: Option<VmafCapability>) {
        if self.vmaf_capability != capability {
            self.vmaf_capability = capability;
            self.dirty = true;
        }
    }

    /// Returns an actionable reason when `model` cannot run in this build or installation.
    #[must_use]
    pub fn vmaf_unavailable_reason(&self, model: VmafModel) -> Option<String> {
        let Some(cap) = &self.vmaf_capability else {
            return Some(
                "VMAF availability has not been reported by the engine yet. MSE, PSNR, SSIM and MS-SSIM remain available."
                    .to_owned(),
            );
        };
        if !cap.available {
            return Some(cap.unavailable_reason.clone().unwrap_or_else(|| {
                "VMAF is unavailable in this build. MSE, PSNR, SSIM and MS-SSIM remain available."
                    .to_owned()
            }));
        }
        if !cap.available_models.contains(&model) {
            return Some(format!(
                "Pinned VMAF model {} ({}) is missing or failed SHA-256 verification. MSE, PSNR, SSIM and MS-SSIM remain available.",
                model.id(),
                model.filename()
            ));
        }
        None
    }

    /// Selects the metric policy for the next measurement.
    pub(crate) fn choose(&mut self, choice: MetricChoice) {
        if self.measurement.as_ref().is_some_and(Measurement::active) || self.choice == choice {
            return;
        }
        if let MetricChoice::Vmaf(req) = choice
            && self.vmaf_unavailable_reason(req.model).is_some()
        {
            return;
        }
        self.choice = choice;
        self.dirty = true;
    }

    /// Forces the metric policy (for example when reproducing an experiment's
    /// recorded policy without silently substituting another model or execution parameter).
    pub(crate) fn set_policy(&mut self, choice: MetricChoice) {
        if !self.measurement.as_ref().is_some_and(Measurement::active) && self.choice != choice {
            self.choice = choice;
            self.dirty = true;
        }
    }

    /// Builds the request for the next measurement.
    pub(crate) fn request(
        &self,
        session: &ComparisonSession,
    ) -> Result<MetricRequest, MetricRefusal> {
        MetricRequest::of_with_metrics(
            session,
            MetricRange::All,
            self.choice.structural(),
            self.choice.vmaf_request(),
        )
    }

    /// Starts a measurement of all matched pairs of `session`. The
    /// measurement takes its start tick from the record of changed files.
    pub(crate) fn measure(
        &mut self,
        session: Option<&ComparisonSession>,
        files: &mut ChangedFiles,
    ) -> Vec<Effect> {
        // The section shows why a pair cannot be measured.
        session
            .and_then(|session| self.measure_with(session, files).ok())
            .unwrap_or_default()
    }

    /// Starts a measurement or returns the reason the pair cannot be measured.
    pub(crate) fn measure_with(
        &mut self,
        session: &ComparisonSession,
        files: &mut ChangedFiles,
    ) -> Result<Vec<Effect>, MetricRefusal> {
        if self.measurement.as_ref().is_some_and(Measurement::active) {
            return Ok(Vec::new());
        }
        if let Some(model) = self.choice.vmaf()
            && self.vmaf_unavailable_reason(model).is_some()
        {
            return Err(MetricRefusal::Unsupported);
        }
        let request = self.request(session)?;
        // Its end verifies the files and clears only the reports before this tick.
        let since = files.start();
        self.dirty = true;
        let id = self.next();
        self.notice = None;
        self.selected = None;
        self.saved = None;
        self.measurement = Some(Measurement {
            id,
            request: request.clone(),
            rows: Vec::new(),
            phase: Phase::Running,
            vmaf_runtime: None,
            held: true,
            since,
            files: session.files(),
            read: SideFiles::default(),
        });
        Ok(vec![Effect::Start(
            id,
            Box::new(Command::CompareMeasure {
                request: Box::new(request),
                y4m_header_proof: session.a.y4m_header_proof,
            }),
        )])
    }

    /// Stops the running measurement.
    pub(crate) fn stop(&mut self) -> Vec<Effect> {
        let Some(measurement) = self
            .measurement
            .as_mut()
            .filter(|m| m.phase == Phase::Running)
        else {
            return Vec::new();
        };
        measurement.phase = Phase::Stopping;
        let measurement = measurement.id;
        self.dirty = true;
        vec![Effect::Send(
            self.next(),
            Box::new(Command::CompareMeasureCancel { measurement }),
        )]
    }

    /// Drops a measurement that `identity` does not own, and keeps its
    /// ended form. Shows the kept measurement of `identity`, when there is
    /// one. `None` means that the comparison is not read. A measurement of
    /// a file that `files` records as changed does not apply: its ended
    /// form stays kept and comes back after a read verifies the file.
    /// `read` are the canonical paths of the files of the comparison. The
    /// measurement checks the files that it measures.
    pub(crate) fn sync(
        &mut self,
        identity: Option<&EvidenceIdentity>,
        read: &SideFiles,
        files: &ChangedFiles,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let changed = |read: &SideFiles, since: u64| {
            identity.is_some_and(|identity| files.changed(identity, read, since))
        };
        let stale = self
            .measurement
            .as_ref()
            .is_some_and(|m| identity != Some(&m.request.identity));
        // A running measurement verifies the files at its end. Only a
        // report after its start stops it.
        let hidden = !stale
            && self
                .measurement
                .as_ref()
                .is_some_and(|m| changed(&m.files, if m.active() { m.since } else { 0 }));
        if stale || hidden {
            self.measurement = None;
            self.selected = None;
            // The session ends the export when it lets the process go.
            self.asking = None;
            self.dirty = true;
            effects.push(Effect::Stop);
        }
        let ended_changed = changed(read, 0);
        let mut hid_saved = false;
        if let Some(other) = self
            .saved
            .take_if(|saved| !saved.applies_to(identity) || ended_changed)
        {
            hid_saved = other.applies_to(identity);
            self.keep(other);
            self.dirty = true;
        }
        let kept = identity
            .filter(|_| self.saved.is_none() && self.measurement.is_none())
            .and_then(|identity| {
                self.earlier
                    .iter()
                    .position(|kept| kept.request.identity == *identity)
            });
        if let Some(at) = kept.filter(|_| !ended_changed) {
            // The section says that it shows a saved measurement.
            self.saved = Some(self.earlier.remove(at));
            self.notice = None;
            self.dirty = true;
        } else if hidden || hid_saved || kept.is_some() {
            // A kept measurement that the change holds back says why, also
            // when the section showed nothing before.
            if self.notice.as_deref() != Some(CHANGED) {
                self.notice = Some(CHANGED.into());
                self.dirty = true;
            }
        } else if stale {
            self.notice = identity.map(|_| {
                "The comparison changed. The earlier measurement does not apply. Measure again."
                    .into()
            });
        } else if !ended_changed && self.notice.as_deref() == Some(CHANGED) {
            // The notice of the change asked for this read.
            self.notice = None;
            self.dirty = true;
        }
        effects
    }

    /// Selects one measured row.
    pub(crate) fn select(&mut self, index: usize) {
        let rows = self.measurement.as_ref().map_or(0, |m| m.rows.len());
        if index < rows && self.selected != Some(index) {
            self.selected = Some(index);
            self.dirty = true;
        }
    }

    /// Selects the measured row of `position`, the row that the picture
    /// views show. A position that no measured row holds clears the selection.
    pub(crate) fn follow(&mut self, position: Option<Position>) {
        let at = position.and_then(|position| {
            let (Some(a), Some(b)) = (position.a, position.b) else {
                return None;
            };
            let rows = &self.measurement.as_ref()?.rows;
            // Measured rows arrive in increasing (a, b) mapping order.
            rows.binary_search_by_key(&(a, b), |row| (row.a, row.b))
                .ok()
        });
        if self.selected != at {
            self.selected = at;
            self.dirty = true;
        }
    }

    /// Moves the selection. With no selection, a move selects the first row,
    /// or the last one for End.
    pub(crate) fn step(&mut self, step: i32) {
        let rows = self.measurement.as_ref().map_or(0, |m| m.rows.len());
        let Some(last) = rows.checked_sub(1) else {
            return;
        };
        let target = match self.selected {
            Some(at) => at.saturating_add_signed(step as isize),
            None if step == i32::MAX => last,
            None => 0,
        };
        self.select(target.min(last));
    }

    /// The table scrolled or changed its height.
    pub(crate) fn show(&mut self, first: usize, rows: usize) {
        if self.in_view != (first, rows) {
            self.in_view = (first, rows);
            self.dirty = true;
        }
    }

    /// The measured rows that the table draws: those in view, and a cut row
    /// at each edge.
    pub(crate) fn drawn_rows(&self) -> std::ops::Range<usize> {
        let count = self.measurement.as_ref().map_or(0, |m| m.rows.len());
        let (first, rows) = self.in_view;
        let first = first.min(count);
        first..count.min(first + rows + 2)
    }

    /// The user asked for a report. The window then asks for the file.
    /// Returns the suggested file name.
    pub(crate) fn ask_export(&mut self, format: MetricReportFormat) -> Option<&'static str> {
        if !self.can_export() || self.asking.is_some() {
            return None;
        }
        self.asking = Some(format);
        Some(match format {
            MetricReportFormat::Json => "quality-metrics.json",
            MetricReportFormat::Csv => "quality-metrics.csv",
        })
    }

    /// The Save dialog closed. `None` means that it was cancelled.
    pub(crate) fn export(&mut self, destination: Option<&Path>) -> Vec<Effect> {
        let (Some(format), Some(destination), true) =
            (self.asking.take(), destination, self.can_export())
        else {
            return Vec::new();
        };
        let Some(measurement) = self.measurement.as_ref().map(|m| m.id) else {
            return Vec::new();
        };
        let request = self.next();
        self.export = Some(Export {
            request,
            destination: destination.to_path_buf(),
            partial: None,
            unrecorded: None,
        });
        self.notice = None;
        self.dirty = true;
        vec![Effect::Send(
            request,
            Box::new(Command::CompareMetricsExport {
                measurement,
                destination: WirePath::from_path(destination),
                format,
            }),
        )]
    }

    /// The temporary file of the export that runs, with its destination.
    pub(crate) fn partial(&self) -> Option<(&Path, &Path)> {
        let export = self.export.as_ref()?;
        Some((export.partial.as_deref()?, &export.destination))
    }

    /// Notes that the journal could not record the temporary file of the
    /// export that runs, for the reason `why`.
    pub(crate) fn unrecorded(&mut self, why: String) {
        if let Some(export) = &mut self.export {
            export.unrecorded = Some(why);
        }
    }

    /// Ends the export. Returns the temporary file of an export that did
    /// not end, with its destination.
    pub(crate) fn take_partial(&mut self) -> Option<(PathBuf, PathBuf)> {
        let export = self.export.take()?;
        Some((export.partial?, export.destination))
    }

    /// Studio kept the temporary file of a report that did not end. The
    /// notice says so: `notice`.
    pub(crate) fn report_kept(&mut self, notice: String) {
        self.notice = Some(notice);
        self.dirty = true;
    }

    /// The engine process could not start, or it ended.
    pub(crate) fn interrupted(&mut self, detail: &str) {
        self.export = None;
        self.asking = None;
        let Some(measurement) = &mut self.measurement else {
            return;
        };
        self.dirty = true;
        // An ended measurement keeps its end: the values stay what they were.
        if !measurement.active() {
            measurement.held = false;
            return;
        }
        // An exit status has no full stop. The text that follows is a new sentence.
        let stop = if detail.is_empty() || detail.ends_with('.') {
            ""
        } else {
            "."
        };
        let message = format!(
            "The engine stopped after {} of {}. {detail}{stop}",
            measurement.rows.len(),
            crate::present::metrics::pairs(measurement.request.coverage.pairs)
        );
        self.interrupt(message);
    }

    /// Ends the measurement without the end check of the engine. Studio did
    /// not check the files after the rows, so they are not a result. The
    /// rows go, and no view or report can show them.
    fn interrupt(&mut self, message: String) {
        if let Some(measurement) = &mut self.measurement {
            measurement.phase = Phase::Interrupted(message);
            measurement.held = false;
            measurement.rows.clear();
            self.selected = None;
        }
    }

    fn fail(&mut self, message: &str) -> Vec<Effect> {
        self.interrupt(message.to_owned());
        self.dirty = true;
        vec![Effect::Stop]
    }

    /// One answer from the inspect process.
    pub(crate) fn event(&mut self, request: u64, event: Event) -> Vec<Effect> {
        if self.export.as_ref().is_some_and(|e| e.request == request) {
            self.export_event(event);
            return Vec::new();
        }
        let Some(measurement) = self
            .measurement
            .as_mut()
            .filter(|m| m.id == request && m.active())
        else {
            return Vec::new();
        };
        match event {
            Event::CompareMetricRows { first, rows } => {
                // The rows must be the next pairs of the request, in order.
                let fits = first == measurement.rows.len() as u64
                    && !rows.is_empty()
                    && rows.len() <= measurement.request.rows_per_message()
                    && rows.len() as u64 <= measurement.request.coverage.pairs - first
                    && rows
                        .iter()
                        .zip(measurement.request.pairs_from(first))
                        .all(|(row, pair)| {
                            (row.a, row.b) == pair && measurement.request.accepts_row(row)
                        });
                if !fits {
                    return self.fail("The engine sent rows that the request does not hold.");
                }
                measurement.rows.extend(rows);
                self.dirty = true;
                Vec::new()
            }
            Event::CompareMeasured {
                measured,
                end,
                files,
                vmaf_runtime,
            } => {
                let kept = usize::try_from(measured).unwrap_or(usize::MAX);
                let complete = measured == measurement.request.coverage.pairs;
                if kept > measurement.rows.len() || (end == MetricEnd::Complete && !complete) {
                    return self.fail("The engine ended with a row count that does not fit.");
                }
                let vmaf_runtime = vmaf_runtime.map(|rt| *rt);
                if let Some(req) = measurement.request.vmaf {
                    if end == MetricEnd::Complete {
                        let valid_runtime = vmaf_runtime.as_ref().is_some_and(|rt| {
                            rt.model == req.model
                                && rt.model_sha256 == req.model.sha256()
                                && rt.cpumask == req.cpumask
                                && rt.threads > 0
                                && rt.threads <= req.threads
                        });
                        let valid_rows = measurement.rows[..kept]
                            .iter()
                            .all(|row| row.vmaf.is_some());
                        if !valid_runtime || !valid_rows {
                            return self.fail(
                                "The engine ended a VMAF measurement without valid scores or runtime identity.",
                            );
                        }
                    } else if vmaf_runtime.is_some() || kept != 0 {
                        return self.fail(
                            "The engine returned partial VMAF scores for an incomplete measurement.",
                        );
                    }
                } else if vmaf_runtime.is_some() {
                    return self.fail("The engine returned VMAF identity for a non-VMAF request.");
                }
                measurement.rows.truncate(kept);
                measurement.phase = Phase::Ended(end);
                measurement.vmaf_runtime = vmaf_runtime;
                measurement.read = files;
                self.saved = SavedMetrics::of(measurement);
                if self.selected.is_some_and(|at| at >= kept) {
                    self.selected = None;
                }
                self.dirty = true;
                Vec::new()
            }
            Event::Error { message, .. } => {
                self.fail(&format!("The engine refused the measurement. {message}"))
            }
            _ => Vec::new(),
        }
    }

    fn export_event(&mut self, event: Event) {
        let Some(mut export) = self.export.take() else {
            return;
        };
        self.dirty = true;
        match event {
            Event::CompareMetricsExportPrepared { partial, .. } => {
                export.partial = partial.to_path_buf().ok();
                self.export = Some(export);
            }
            Event::CompareMetricsExported { bytes, .. } => {
                let mut notice = format!(
                    "The report was exported: {}, {bytes} bytes.",
                    crate::present::file_name(&export.destination)
                );
                if let Some(why) = &export.unrecorded {
                    notice.push(' ');
                    notice.push_str(&crate::present::unrecorded(why));
                }
                self.notice = Some(notice);
            }
            Event::Error { message, .. } => {
                self.notice = Some(format!("The report was not exported. {message}"));
            }
            _ => self.export = Some(export),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
