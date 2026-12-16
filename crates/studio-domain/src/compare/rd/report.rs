// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Reproducible, offline evidence for a directed rate-distortion comparison.
//! Paths are replaced with local roles. No report authorizes a media read.

mod corpus;

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use thiserror::Error;

use super::{METHOD, POINTS, Point, Refusal, compare};
use crate::analysis::SourceDigest;
use crate::compare::baseline::lowercase_hex;
use crate::compare::metrics::{
    MetricEnd, MetricRequest, PictureFormat, SampleError, StructuralMetric, VmafRequest,
};
use crate::compare::{DescribeInput, EncodeProvenance};
use crate::job::{Rational, WirePath};
use crate::options::OptionRequest;
use crate::preview::GrainPolicy;
use crate::protocol::OptionsIdentity;
use crate::task::{MAX_TASK_REPORT_BYTES, TASK_REPORT_SCHEMA, TaskReport, TaskStatus};

/// Command name in the shared task envelope.
pub const COMMAND: &str = "bd-rate";
/// Maximum number of source comparisons in one report.
pub const MAX_SOURCES: usize = 32;
const POLICY: &str = "All file bytes including framing, in bits per second. Native all-sample PSNR in dB over every frame. PCHIP of log rate over PSNR, with at least half of each range in common. Negative BD-rate means fewer bits for the test relative to the anchor. Each corpus uses the geometric mean of test-to-anchor rate ratios. Each distinct source has equal weight. Only scored pairs with matching encoder settings, decoder, grain, depth and chroma contribute.";

/// A structural error. A well-formed but incomparable pair instead records its refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Error {
    /// Unknown version or command.
    #[error("Use a supported BD-rate report schema and method.")]
    Method,
    /// Input or output outside the task limits.
    #[error("Use 1 to 32 sources, 1 to 4 trials per series and at most 16 MiB in total.")]
    Limit,
    /// The same source would have more than one vote.
    #[error("Include each source file only once per encoder comparison.")]
    RepeatedSource,
    /// Malformed or inconsistent evidence.
    #[error("Check the recorded trial identities and measurement data.")]
    Evidence,
    /// An imported result did not match the retained measurements.
    #[error("The saved BD-rate result does not match its measurements.")]
    Result,
}

/// One original point with no queue ID, media path, timing rank or native file ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    input: Input,
    bits_per_second: Option<f64>,
    psnr_db: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Input {
    Measured(Box<Observation>),
    Excluded(Box<Excluded>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    encode: EncodeProvenance,
    request: MetricRequest,
    measured: u64,
    #[serde(with = "crate::timeline::numerator")]
    sse: u128,
    #[serde(with = "crate::timeline::numerator")]
    samples: u128,
}

/// Why an encode or measurement stopped. Intentionally omit free-form local diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// No final encode outcome.
    Pending,
    /// Job did not run.
    NotRun,
    /// Job or measurement stopped on request.
    Cancelled,
    /// Job or measurement failed.
    Failed,
    /// The job lost its worker or the application closed.
    Interrupted,
    /// Published file with no measurement.
    Unmeasured,
    /// A measurement exists, but does not qualify.
    Measured,
}

/// Recorded facts of an excluded trial. They can never contribute a score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Excluded {
    /// Requested settings, including CRF and preset.
    pub requested: OptionRequest,
    /// Recorded trial outcome.
    pub outcome: Outcome,
    /// Reason the point cannot enter a curve.
    pub reason: Refusal,
    /// Number of source frames encoded, if known.
    pub frames: Option<u64>,
    /// All published file bytes, if known.
    pub bytes: Option<u64>,
    /// Source content identity when available.
    pub source: Option<SourceDigest>,
    /// Published output digest when available.
    pub output: Option<SourceDigest>,
    /// Number of measured pairs.
    pub measured: Option<u64>,
    /// Grain policy when measured.
    pub grain: Option<GrainPolicy>,
}

impl Excluded {
    fn check(&self) -> Result<(), Error> {
        let published = self.frames.is_some();
        let measured = self.measured.is_some();
        let consistent = match self.outcome {
            Outcome::Pending | Outcome::NotRun | Outcome::Interrupted => !published && !measured,
            Outcome::Unmeasured => published && !measured,
            Outcome::Measured => published && measured,
            Outcome::Cancelled | Outcome::Failed => published == measured,
        };
        if !consistent
            || self.bytes.is_some() != published
            || self.grain.is_some() != measured
            || self.source.is_some() && !measured
            || self
                .source
                .iter()
                .chain(&self.output)
                .any(|d| !valid_digest(d))
            || self
                .output
                .as_ref()
                .is_some_and(|d| Some(d.bytes) != self.bytes)
            || !matches!(
                self.reason,
                Refusal::Coverage
                    | Refusal::Source
                    | Refusal::Metric
                    | Refusal::Configuration
                    | Refusal::Timing
                    | Refusal::Output
                    | Refusal::Quality
                    | Refusal::Rate
            )
        {
            return Err(Error::Evidence);
        }
        Ok(())
    }
}

impl Trial {
    /// Retain the exact complete measurement. Use different source slots when
    /// the two original source paths differ, even if the digests match.
    ///
    /// # Errors
    /// Returns the numerical method's point refusal.
    pub fn measured(point: Point<'_>, separate_source: bool) -> Result<Self, Refusal> {
        let quality = point.quality()?;
        let rate = point.bits_per_second()?;
        let mut encode = point.encode.clone();
        let mut request = point.request.clone();
        encode.source.path = source_slot(separate_source);
        if let Some(file) = &mut encode.file {
            file.file_id = None;
        }
        request.identity.a.input = DescribeInput::Source {
            source: encode.source.clone(),
        };
        let DescribeInput::Stream { path, .. } = &mut request.identity.b.input else {
            return Err(Refusal::Output);
        };
        *path = WirePath::Utf8("output".into());
        Ok(Self {
            input: Input::Measured(Box::new(Observation {
                encode,
                request,
                measured: point.measured,
                sse: point.error.sse,
                samples: point.error.samples,
            })),
            bits_per_second: Some(rate),
            psnr_db: Some(quality),
        })
    }

    /// Retain a trial without fabricating a coordinate.
    #[must_use]
    pub fn excluded(excluded: Excluded) -> Self {
        Self {
            input: Input::Excluded(Box::new(excluded)),
            bits_per_second: None,
            psnr_db: None,
        }
    }

    fn settings(&self) -> &OptionRequest {
        match &self.input {
            Input::Measured(m) => &m.encode.requested,
            Input::Excluded(e) => &e.requested,
        }
    }

    fn point(&self, frame_rate: Option<Rational>) -> Result<Point<'_>, Refusal> {
        match &self.input {
            Input::Measured(m) => Ok(Point {
                encode: &m.encode,
                request: &m.request,
                frame_rate,
                end: &MetricEnd::Complete,
                measured: m.measured,
                error: SampleError {
                    samples: m.samples,
                    sse: m.sse,
                },
            }),
            Input::Excluded(e) => Err(e.reason),
        }
    }
}

fn source_slot(separate: bool) -> WirePath {
    WirePath::Utf8(if separate { "other-source" } else { "source" }.into())
}

/// A preset in original experiment order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Series {
    /// Source track.
    pub track: u32,
    /// Exact source timing. Absent for older trials.
    pub frame_rate: Option<Rational>,
    /// Native picture geometry and sample domain.
    pub format: PictureFormat,
    /// Encoder build and schema.
    pub encoder: OptionsIdentity,
    /// Optional structural measurement policy, incompatible with this method.
    pub structural: Option<StructuralMetric>,
    /// Optional model and configuration, incompatible with this method.
    pub vmaf: Option<VmafRequest>,
    /// No filtering or sorting of measured or failed points.
    pub trials: Vec<Trial>,
}

// Option keys and named choices are identifiers. A local path or control
// character from an imported investigation cannot be a portable option.
fn check_options(value: &impl Serialize) -> Result<(), Error> {
    fn safe(value: &serde_json::Value) -> bool {
        let text = |s: &str| !s.contains(['/', '\\']) && !s.chars().any(char::is_control);
        match value {
            serde_json::Value::Object(map) => map.iter().all(|(k, v)| text(k) && safe(v)),
            serde_json::Value::Array(items) => items.iter().all(safe),
            serde_json::Value::String(s) => text(s),
            _ => true,
        }
    }
    if !serde_json::to_value(value).is_ok_and(|v| safe(&v)) {
        return Err(Error::Evidence);
    }
    Ok(())
}

fn valid_digest(d: &SourceDigest) -> bool {
    d.bytes > 0 && lowercase_hex(&d.sha256, 64)
}

// Recalculation on another platform can differ in the last bits of log and exp.
fn close(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-10 + b.abs() * 1e-13
}

impl Series {
    fn observation(&self) -> Result<&Observation, Error> {
        match &self.trials.first().ok_or(Error::Evidence)?.input {
            Input::Measured(m) => Ok(m),
            Input::Excluded(_) => Err(Error::Evidence),
        }
    }

    fn check(&self, anchor: bool) -> Result<(), Error> {
        if !(1..=POINTS).contains(&self.trials.len()) {
            return Err(Error::Limit);
        }
        if !self.format.is_supported()
            || self
                .frame_rate
                .is_some_and(|fps| fps.num == 0 || fps.den == 0)
            || self.structural.is_some() && self.vmaf.is_some()
            || self.vmaf.is_some_and(|v| v.validate().is_err())
            || self.encoder.schema != crate::options::OPTIONS_SCHEMA_VERSION
            || !lowercase_hex(&self.encoder.codec_revision, 40)
        {
            return Err(Error::Evidence);
        }
        let first = self.trials[0].settings();
        for (i, t) in self.trials.iter().enumerate() {
            let settings = t.settings();
            if settings.values.len() > super::MAX_OPTIONS {
                return Err(Error::Evidence);
            }
            check_options(&settings.values)?;
            if first.base.preset != settings.base.preset
                || first.base.output != settings.base.output
                || first.values != settings.values
                || self.trials[..i]
                    .iter()
                    .any(|other| other.settings().base.crf == settings.base.crf)
            {
                return Err(Error::Evidence);
            }
            match &t.input {
                Input::Excluded(e) => {
                    e.check()?;
                    if t.bits_per_second.is_some() || t.psnr_db.is_some() {
                        return Err(Error::Evidence);
                    }
                }
                Input::Measured(m) => {
                    if m.encode.effective.len() > super::MAX_OPTIONS {
                        return Err(Error::Evidence);
                    }
                    check_options(&m.encode.effective)?;
                    let path = &m.encode.source.path;
                    if m.encode.codec.as_ref() != Some(&self.encoder)
                        || m.encode.source.video_stream != self.track
                        || self.format != m.request.format
                        || self.structural.is_some()
                        || self.vmaf.is_some()
                        || (*path != source_slot(false) && (anchor || *path != source_slot(true)))
                        || m.encode.file.as_ref().is_some_and(|f| f.file_id.is_some())
                        || !matches!(&m.request.identity.b.input, DescribeInput::Stream { path: WirePath::Utf8(p), .. } if p=="output")
                    {
                        return Err(Error::Evidence);
                    }
                    let p = t.point(self.frame_rate).map_err(|_| Error::Evidence)?;
                    let quality = p.quality().map_err(|_| Error::Evidence)?;
                    let rate = p.bits_per_second().map_err(|_| Error::Evidence)?;
                    if !t.psnr_db.is_some_and(|v| v >= 0. && close(v, quality))
                        || !t.bits_per_second.is_some_and(|v| v > 0. && close(v, rate))
                    {
                        return Err(Error::Result);
                    }
                }
            }
        }
        Ok(())
    }

    fn points(&self) -> Result<Vec<Point<'_>>, Refusal> {
        self.trials
            .iter()
            .map(|t| t.point(self.frame_rate))
            .collect()
    }
}

/// A complete per-source result. The interval is inclusive and measured in dB.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Score {
    /// Common lower limit.
    pub low_db: f64,
    /// Common upper limit.
    pub high_db: f64,
    /// Test relative to anchor in percent.
    pub percent: f64,
}

impl Score {
    fn matches(self, expected: Self) -> bool {
        self.low_db >= 0.
            && self.low_db < self.high_db
            && self.percent > -100.
            && close(self.low_db, expected.low_db)
            && close(self.high_db, expected.high_db)
            && close(self.percent, expected.percent)
    }
}

/// Original evidence and the result for a single source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    anchor: Series,
    test: Series,
    source_changed: bool,
    status: TaskStatus,
    result: Result<Score, Refusal>,
}

impl Pair {
    /// Calculate the result from both series, keeping any exclusion.
    ///
    /// # Errors
    /// Refuses malformed trials and unsupported evidence.
    pub fn new(anchor: Series, test: Series, source_changed: bool) -> Result<Self, Error> {
        anchor.check(true)?;
        test.check(false)?;
        let result = if source_changed {
            Err(Refusal::Source)
        } else {
            calculate(&anchor, &test).map(|(score, _)| score)
        };
        Ok(Self {
            status: coverage(&anchor, &test, result.is_ok()),
            anchor,
            test,
            source_changed,
            result,
        })
    }

    /// Recorded score or the reason this pair has no score.
    ///
    /// # Errors
    /// Returns the method's refusal for an incomplete or incompatible pair.
    pub const fn score(&self) -> Result<Score, Refusal> {
        self.result
    }

    fn check(&self) -> Result<Option<f64>, Error> {
        self.anchor.check(true)?;
        self.test.check(false)?;
        let expected = if self.source_changed {
            Err(Refusal::Source)
        } else {
            calculate(&self.anchor, &self.test)
        };
        if self.status != coverage(&self.anchor, &self.test, expected.is_ok()) {
            return Err(Error::Result);
        }
        match (self.result, expected) {
            (Ok(a), Ok((b, ratio))) if a.matches(b) => Ok(Some(ratio)),
            (Err(a), Err(b)) if a == b => Ok(None),
            _ => Err(Error::Result),
        }
    }
}

fn coverage(anchor: &Series, test: &Series, scored: bool) -> TaskStatus {
    if scored {
        TaskStatus::Complete
    } else if [anchor, test].iter().any(|s| {
        s.trials.len() != POINTS
            || s.trials
                .iter()
                .any(|t| matches!(t.input, Input::Excluded(_)))
    }) {
        TaskStatus::Partial
    } else {
        TaskStatus::Incomparable
    }
}

fn calculate(anchor: &Series, test: &Series) -> Result<(Score, f64), Refusal> {
    let c = compare(&anchor.points()?, &test.points()?)?;
    Ok((
        Score {
            low_db: c.interval.low,
            high_db: c.interval.high,
            percent: c.percent,
        },
        c.mean_log_ratio,
    ))
}

/// A versioned, path-free result. Recompute the figures before using imported data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    schema: u32,
    method: String,
    policy: String,
    pairs: Vec<Pair>,
    groups: Vec<corpus::Group>,
}

impl Report {
    /// Assemble source comparisons in input order.
    ///
    /// # Errors
    /// Rejects inconsistent results and excessive source counts.
    pub fn new(pairs: Vec<Pair>) -> Result<Self, Error> {
        Ok(Self {
            schema: 1,
            method: METHOD.into(),
            policy: POLICY.into(),
            groups: corpus::groups(&pairs)?,
            pairs,
        })
    }

    fn check(&self) -> Result<(), Error> {
        if self.schema != 1 || self.method != METHOD || self.policy != POLICY {
            return Err(Error::Method);
        }
        let expected = corpus::groups(&self.pairs)?;
        if self.groups.len() != expected.len()
            || !self.groups.iter().zip(&expected).all(|(a, b)| a.matches(b))
        {
            return Err(Error::Result);
        }
        Ok(())
    }

    /// Extract the checked evidence for another comparison report.
    #[must_use]
    pub fn into_pairs(self) -> Vec<Pair> {
        self.pairs
    }

    /// Complete, incomplete or incompatible coverage, independent of delivery.
    #[must_use]
    pub fn status(&self) -> TaskStatus {
        let complete = self.pairs.iter().filter(|p| p.result.is_ok()).count();
        if complete == self.pairs.len() {
            TaskStatus::Complete
        } else if complete > 0 || self.pairs.iter().any(|p| p.status == TaskStatus::Partial) {
            TaskStatus::Partial
        } else {
            TaskStatus::Incomparable
        }
    }

    /// Validate both the envelope and the measured results. Never open embedded paths.
    ///
    /// # Errors
    /// Rejects unsupported versions, malformed data or inconsistent results.
    pub fn read(bytes: &[u8]) -> Result<TaskReport<Self>, Error> {
        if bytes.len() > MAX_TASK_REPORT_BYTES {
            return Err(Error::Limit);
        }
        let file: TaskReport<Self> = serde_json::from_slice(bytes).map_err(|_| Error::Evidence)?;
        if file.schema != TASK_REPORT_SCHEMA || file.command != COMMAND {
            return Err(Error::Method);
        }
        file.result.check()?;
        if !lowercase_hex(&file.codec_revision, 40)
            || file
                .studio_build_commit
                .as_deref()
                .is_some_and(|s| !lowercase_hex(s.strip_suffix("-dirty").unwrap_or(s), 40))
            || file.engine_version.is_empty()
            || file.engine_version.len() > 64
            || !file
                .engine_version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
            || match file.status {
                TaskStatus::InfrastructureFailure => file.publication_failure.is_none(),
                TaskStatus::Cancelled => file.publication_failure.is_some(),
                status => file.publication_failure.is_some() || status != file.result.status(),
            }
        {
            return Err(Error::Evidence);
        }
        Ok(file)
    }

    /// Policy shown by the GUI and CLI.
    #[must_use]
    pub fn policy(&self) -> String {
        format!("{}\n{}", self.method, self.policy)
    }

    /// Per-source verdicts for the GUI and CLI.
    #[must_use]
    pub fn summary(&self) -> String {
        let complete = self.pairs.iter().filter(|p| p.result.is_ok()).count();
        let mut lines = format!(
            "{complete} of {} comparisons have a score.",
            self.pairs.len()
        );
        for (i, pair) in self.pairs.iter().enumerate() {
            let _ = write!(lines, "\nSource {} · {:?} · ", i + 1, pair.status);
            match pair.result {
                Ok(s) => {
                    let _ = write!(
                        lines,
                        "BD-rate {:+.10}% · {:.10}–{:.10} dB",
                        s.percent, s.low_db, s.high_db
                    );
                }
                Err(reason) => lines.push_str(&reason.to_string()),
            }
        }
        self.corpus_summary(&mut lines);
        lines
    }

    /// Individual measurements in the same order as the exported rows.
    pub fn details(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.rows().map(|(i, _, role, series, t)| {
            let base = t.settings().base;
            let heading = format!(
                "Source {i} · {role} · Preset {} · CRF {}",
                base.preset.get(), base.crf.get()
            );
            let mut description = format!(
                "Encoder {} · {} · Track {} · {} × {} · {}-bit",
                series.encoder.codec_revision, base.output.label(), series.track,
                series.format.width, series.format.height, series.format.bit_depth
            );
            if let Some(fps) = series.frame_rate {
                let _ = write!(description, " · {}/{} fps", fps.num, fps.den);
            }
            match &t.input {
                Input::Measured(m) => {
                    if let (Some(rate), Some(db)) = (t.bits_per_second, t.psnr_db) {
                        let _ = write!(description, "\n{rate} bit/s · {db} dB");
                    }
                    let _ = write!(
                        description,
                        "\n{} bytes · {} frames · SSE {} · {} samples · Grain {:?}\nMeasuring decoder {}",
                        m.encode.bytes, m.measured, m.sse, m.samples,
                        m.request.identity.grain, m.request.identity.codec_revision
                    );
                }
                Input::Excluded(e) => {
                    let _ = write!(description, "\n{:?} · {}", e.outcome, e.reason);
                }
            }
            (heading, description)
        })
    }

    fn rows(&self) -> impl Iterator<Item = (usize, &Pair, &'static str, &Series, &Trial)> {
        self.pairs.iter().enumerate().flat_map(|(i, pair)| {
            [("Anchor", &pair.anchor), ("Test", &pair.test)]
                .into_iter()
                .flat_map(move |(role, series)| {
                    series
                        .trials
                        .iter()
                        .map(move |t| (i + 1, pair, role, series, t))
                })
        })
    }

    /// Unique source and output digests available for manual relinking.
    #[must_use]
    pub fn identities(&self) -> Vec<(String, SourceDigest)> {
        let mut items = Vec::new();
        for (i, _, role, _, t) in self.rows() {
            let (source, output) = match &t.input {
                Input::Measured(m) => (&m.request.identity.a.digest, &m.request.identity.b.digest),
                Input::Excluded(e) => (&e.source, &e.output),
            };
            for (d, label) in [
                (source, format!("Source {i} · {role}")),
                (
                    output,
                    format!("Source {i} · {role} · CRF {}", t.settings().base.crf.get()),
                ),
            ] {
                if let Some(d) = d
                    && !items.iter().any(|(_, v)| v == d)
                {
                    items.push((label, d.clone()));
                }
            }
        }
        items
    }

    /// Spreadsheet rows with quoted, lossless JSON evidence for each point.
    ///
    /// # Errors
    /// Returns an error when the encoded report exceeds the task byte limit.
    pub fn csv(&self) -> Result<Vec<u8>, Error> {
        self.check()?;
        let mut out = String::from(
            "method,source,series,preset,crf,bits_per_second,psnr_db,low_db,high_db,bd_rate_percent,group,group_sources,corpus_percent,refusal,track,fps_num,fps_den,encoder,format,metric_policy,source_status,source_changed,report_status,policy,trial\r\n",
        );
        for (i, pair, role, series, t) in self.rows() {
            let base = t.settings().base;
            let score = pair.result.ok();
            let reason = match &t.input {
                Input::Excluded(e) => Some(e.reason),
                Input::Measured(_) => pair.result.err(),
            };
            let n = |v: Option<f64>| v.map_or_else(String::new, |v| v.to_string());
            let _ = write!(
                out,
                "{METHOD},{i},{role},{},{},{},{},{},{},{},",
                base.preset.get(),
                base.crf.get(),
                n(t.bits_per_second),
                n(t.psnr_db),
                n(score.map(|s| s.low_db)),
                n(score.map(|s| s.high_db)),
                n(score.map(|s| s.percent))
            );
            self.corpus_csv(&mut out, i);
            quoted(
                &mut out,
                &reason.map_or_else(String::new, |r| r.to_string()),
            );
            let _ = write!(
                out,
                ",{},{},{},{},",
                series.track,
                series
                    .frame_rate
                    .map_or_else(String::new, |r| r.num.to_string()),
                series
                    .frame_rate
                    .map_or_else(String::new, |r| r.den.to_string()),
                series.encoder.codec_revision
            );
            quoted(&mut out, &json(&series.format)?);
            out.push(',');
            quoted(&mut out, &json(&(series.structural, series.vmaf))?);
            out.push(',');
            let _ = write!(
                out,
                "{:?},{},{:?},",
                pair.status,
                pair.source_changed,
                self.status()
            );
            quoted(&mut out, &self.policy);
            out.push(',');
            quoted(&mut out, &json(t)?);
            out.push_str("\r\n");
            if out.len() > MAX_TASK_REPORT_BYTES {
                return Err(Error::Limit);
            }
        }
        Ok(out.into_bytes())
    }
}

fn json(v: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(v).map_err(|_| Error::Evidence)
}

fn quoted(out: &mut String, text: &str) {
    out.push('"');
    out.push_str(&text.replace('"', "\"\""));
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerance_cannot_reverse_an_interval_or_admit_a_zero_ratio() {
        let expected = Score {
            low_db: 30.,
            high_db: 30. + 3.18e-11,
            percent: -100. + 1e-12,
        };
        assert!(expected.matches(expected));
        let reversed = Score {
            low_db: expected.high_db,
            high_db: expected.low_db,
            ..expected
        };
        assert!(!reversed.matches(expected));
        assert!(
            !Score {
                percent: -100.,
                ..expected
            }
            .matches(expected)
        );
    }

    #[test]
    fn check_decoded_choices_and_keys_before_escaping() {
        use serde_json::json;
        assert!(check_options(&json!({"origin": ["cinema \"wide\""]})).is_ok());
        for text in ["/media", "a\\b", "c\n", "a\u{0085}b"] {
            assert_eq!(check_options(&json!({(text): 1})), Err(Error::Evidence));
            assert_eq!(
                check_options(&json!([{"field": text}])),
                Err(Error::Evidence)
            );
        }
    }
}
