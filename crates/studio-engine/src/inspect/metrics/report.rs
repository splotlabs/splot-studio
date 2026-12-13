// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes the report of a measurement and publishes it through the shared
//! output transaction.
//!
//! JSON and CSV hold the same metadata and the same rows. The metadata names
//! each input by its file name, size, modification time and digest. It holds
//! no directory. A failure is reported by its code and a fixed sentence: the
//! text of a native error can hold a path.
//!
//! PSNR has no finite value when the error is zero. JSON then holds `null`
//! and `"identical": true`. CSV holds `inf`.

use std::fmt::Write as _;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    Coverage, METRICS_IMPLEMENTATION, MetricEnd, MetricPolicy, MetricRange, MetricReportFormat,
    MetricRequest, MetricRow, PictureFormat, Psnr, SampleError, Scope, Scores, StructuralPolicy,
    StructuralScore, StructuralScores, VmafPolicy, VmafPooledScores, VmafRuntimeIdentity,
    VmafScore, plane_names, policy, scope,
};
use studio_domain::compare::{
    AlignmentBasis, DescribeInput, InputIdentity, ReferenceFormat, SampleDomain,
};
use studio_domain::job::{ChromaLayout, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;

use crate::inspect::report::{check_name, check_source_slot};
use crate::job::Stop;
use crate::output;

/// The version of the report layout.
pub(super) const REPORT_SCHEMA: u16 = 1;
const STRUCTURAL_REPORT_SCHEMA: u16 = 2;
const VMAF_REPORT_SCHEMA: u16 = 3;
const REPORT_NAME: &str = "splot-studio-quality-metrics";
const NONFINITE: &str = "psnr_db is null when it has no finite value. With identical true, the samples are equal and PSNR is infinite. With mse null, no sample was measured. CSV writes inf for an infinite PSNR.";

/// A measurement and how it ended.
pub(super) struct Report<'a> {
    pub request: &'a MetricRequest,
    pub rows: &'a [MetricRow],
    pub end: &'a MetricEnd,
    pub inputs_verified: bool,
    pub vmaf_runtime: Option<&'a VmafRuntimeIdentity>,
}

#[derive(Serialize)]
struct Metadata<'a> {
    report: &'static str,
    schema: u16,
    engine_version: &'static str,
    metric: Metric<'a>,
    comparison: Comparison<'a>,
    format: Format,
    range: MetricRange,
    coverage: Completed,
    aggregate: Values,
}

#[derive(Serialize)]
struct Metric<'a> {
    implementation: &'static str,
    schema: u32,
    policy: MetricPolicy,
    nonfinite: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    structural: Option<StructuralPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vmaf: Option<VmafPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vmaf_runtime: Option<&'a VmafRuntimeIdentity>,
}

#[derive(Serialize)]
struct Comparison<'a> {
    schema: u32,
    codec_revision: &'a str,
    film_grain: GrainPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    film_grain_policy: Option<&'static str>,
    alignment: AlignmentBasis,
    side_a: Input<'a>,
    side_b: Input<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_domains: Option<[NativeDomain; 2]>,
}

// A selected range may omit outputs that signal film grain.
#[derive(Serialize)]
struct NativeDomain {
    #[serde(flatten)]
    format: PictureFormat,
    primaries: Option<u8>,
    transfer: Option<u8>,
    matrix: Option<u8>,
    full_range: Option<bool>,
    chroma_position: Option<(u32, u32)>,
}

impl From<SampleDomain> for NativeDomain {
    fn from(domain: SampleDomain) -> Self {
        Self {
            format: PictureFormat::of(&domain),
            primaries: domain.primaries,
            transfer: domain.transfer,
            matrix: domain.matrix,
            full_range: domain.full_range,
            chroma_position: domain.chroma_position,
        }
    }
}

/// One input without its directory.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Input<'a> {
    Source {
        name: String,
        bytes: u64,
        modified: Option<(i64, u32)>,
        video_stream: u32,
    },
    Reference {
        name: String,
        bytes: u64,
        modified: Option<(i64, u32)>,
        sha256: Option<&'a str>,
        grain: GrainPolicy,
        layout: &'a ReferenceFormat,
    },
    Stream {
        name: String,
        bytes: u64,
        modified: Option<(i64, u32)>,
        sha256: Option<&'a str>,
        layers: LayerDecodeSelection,
    },
}

#[derive(Serialize)]
struct Format {
    width: u32,
    height: u32,
    bit_depth: u8,
    chroma: ChromaLayout,
    samples_per_picture: Planes<u64>,
}

#[derive(Serialize)]
struct Completed {
    #[serde(flatten)]
    requested: Coverage,
    measured: u64,
    completion: &'static str,
    failure: Option<Failure>,
    /// The digests and fingerprints of both inputs were checked after the last pair.
    inputs_verified: bool,
    scope: Scope,
}

#[derive(Serialize)]
struct Failure {
    code: AnalysisFailure,
    reason: &'static str,
}

/// One value for each plane the format has, and one for all planes.
#[derive(Serialize)]
struct Planes<T> {
    y: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    u: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    v: Option<T>,
    all: T,
}

impl<T> Planes<T> {
    fn new(format: &PictureFormat, planes: [T; 3], all: T) -> Self {
        let [y, u, v] = planes;
        let chroma = format.planes() == 3;
        Self {
            y,
            u: chroma.then_some(u),
            v: chroma.then_some(v),
            all,
        }
    }
}

/// A sum as a JSON integer. A sum that does not fit 64 bits is a string of digits.
fn sum<S: serde::Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    match u64::try_from(*value) {
        Ok(value) => serializer.serialize_u64(value),
        Err(_) => serializer.serialize_str(&value.to_string()),
    }
}

#[derive(Serialize)]
struct Value4 {
    #[serde(serialize_with = "sum")]
    sse: u128,
    #[serde(serialize_with = "sum")]
    samples: u128,
    mse: Option<f64>,
    psnr_db: Option<f64>,
    identical: bool,
}

impl Value4 {
    fn of(error: &SampleError, peak: u32) -> Self {
        let psnr = error.psnr(peak);
        Self {
            sse: error.sse,
            samples: error.samples,
            mse: error.mse(),
            psnr_db: psnr.decibels(),
            identical: psnr == Psnr::Infinite,
        }
    }
}

#[derive(Serialize)]
struct Values {
    pairs: u64,
    #[serde(flatten)]
    planes: Planes<Value4>,
    #[serde(skip_serializing_if = "Option::is_none")]
    structural: Option<Planes<Option<StructuralScore>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vmaf: Option<VmafPooledScores>,
}

impl Values {
    fn of(rows: &[MetricRow], format: &PictureFormat) -> Self {
        let scores = Scores::of(rows, format);
        let value = |error: &SampleError| Value4::of(error, format.peak());
        Self {
            pairs: scores.pairs,
            planes: Planes::new(
                format,
                scores.planes.each_ref().map(value),
                value(&scores.all),
            ),
            structural: None,
            vmaf: None,
        }
    }
}

#[derive(Serialize)]
struct Frame {
    a: u64,
    b: u64,
    #[serde(flatten)]
    planes: Planes<Value4>,
    #[serde(skip_serializing_if = "Option::is_none")]
    structural: Option<Planes<Option<StructuralScore>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vmaf: Option<VmafScore>,
}

fn structural(
    scores: Option<StructuralScores>,
    format: &PictureFormat,
) -> Planes<Option<StructuralScore>> {
    let (planes, all) = scores.map_or(([None; 3], None), |scores| {
        (scores.planes, Some(scores.all))
    });
    Planes::new(format, planes, all)
}

fn name(path: &WirePath) -> String {
    path.to_path_buf()
        .ok()
        .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Unnamed file".to_owned())
}

fn input(identity: &InputIdentity) -> Input<'_> {
    let (bytes, modified) = (identity.fingerprint.len, identity.fingerprint.modified);
    match &identity.input {
        DescribeInput::Source { source } => Input::Source {
            name: name(&source.path),
            bytes,
            modified,
            video_stream: source.video_stream,
        },
        DescribeInput::Reference { reference } => Input::Reference {
            name: name(&reference.path),
            bytes,
            modified,
            sha256: identity
                .digest
                .as_ref()
                .map(|digest| digest.sha256.as_str()),
            grain: reference.grain,
            layout: &reference.format,
        },
        DescribeInput::Stream { path, selection } => Input::Stream {
            name: name(path),
            bytes,
            modified,
            sha256: identity
                .digest
                .as_ref()
                .map(|digest| digest.sha256.as_str()),
            layers: *selection,
        },
    }
}

const fn failure_reason(code: AnalysisFailure) -> &'static str {
    match code {
        AnalysisFailure::InvalidRequest => "The engine refused the request.",
        AnalysisFailure::UnknownDocument | AnalysisFailure::Unsupported => {
            "The engine cannot measure these inputs."
        }
        AnalysisFailure::SourceChanged => "An input changed. Its rows were dropped.",
        AnalysisFailure::Io => "The engine could not read an input.",
        AnalysisFailure::Missing => "An input is missing.",
        AnalysisFailure::Cancelled => "The measurement was stopped.",
        AnalysisFailure::LimitReached => "The engine reached a resource limit.",
    }
}

impl<'a> Metadata<'a> {
    fn new(report: &Report<'a>) -> Self {
        let request = report.request;
        let identity = &request.identity;
        let format = &request.format;
        let measured = report.rows.len() as u64;
        let (completion, failure) = match report.end {
            MetricEnd::Complete => ("complete", None),
            MetricEnd::Cancelled => ("cancelled", None),
            MetricEnd::Failed { code, .. } => (
                "failed",
                Some(Failure {
                    code: *code,
                    reason: failure_reason(*code),
                }),
            ),
        };
        Self {
            report: REPORT_NAME,
            schema: if request.vmaf.is_some() {
                VMAF_REPORT_SCHEMA
            } else if request.structural.is_some() {
                STRUCTURAL_REPORT_SCHEMA
            } else {
                REPORT_SCHEMA
            },
            engine_version: env!("CARGO_PKG_VERSION"),
            metric: Metric {
                implementation: METRICS_IMPLEMENTATION,
                schema: request.schema,
                policy: policy(format),
                nonfinite: NONFINITE,
                structural: request.structural.map(|metric| metric.policy(format)),
                vmaf: request.vmaf.map(|vmaf_req| {
                    let threads = report
                        .vmaf_runtime
                        .map_or(vmaf_req.threads, |runtime| runtime.threads);
                    vmaf_req.model.policy(format, vmaf_req.cpumask, threads)
                }),
                vmaf_runtime: report.vmaf_runtime,
            },
            comparison: Comparison {
                schema: identity.schema,
                codec_revision: &identity.codec_revision,
                film_grain: identity.grain,
                film_grain_policy: (request.structural.is_some() || request.vmaf.is_some()).then_some(
                    "The film_grain field selects whether the decoder applies signaled film grain to measured outputs.",
                ),
                alignment: identity.basis,
                side_a: input(&identity.a),
                side_b: input(&identity.b),
                native_domains: request
                    .native_domains
                    .map(|domains| domains.map(NativeDomain::from)),
            },
            format: Format {
                width: format.width,
                height: format.height,
                bit_depth: format.bit_depth,
                chroma: format.chroma,
                // At most three planes of 2^32 samples.
                samples_per_picture: Planes::new(
                    format,
                    format.plane_samples(),
                    format.plane_samples()[..format.planes()].iter().sum(),
                ),
            },
            range: request.range,
            coverage: Completed {
                requested: request.coverage,
                measured,
                completion,
                failure,
                inputs_verified: report.inputs_verified,
                scope: scope(request, measured, Some(report.end)),
            },
            aggregate: Values {
                structural: request.structural.map(|metric| {
                    structural(StructuralScores::of(metric, report.rows, format), format)
                }),
                vmaf: request.vmaf.and_then(|_| VmafPooledScores::of(report.rows)),
                ..Values::of(report.rows, format)
            },
        }
    }
}

pub(super) fn export(
    destination: &Path,
    report: &Report<'_>,
    format: MetricReportFormat,
    prepared: &dyn Fn(&Path) -> Result<(), Stop>,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64, Stop> {
    check_cancelled(cancelled)?;
    check_name(destination)?;
    check_inputs(report.request, destination)?;
    let mut temp = output::prepare_new(destination)?;
    prepared(temp.path())?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        match format {
            MetricReportFormat::Json => json(&mut writer, report, cancelled)?,
            MetricReportFormat::Csv => csv(&mut writer, report, cancelled)?,
        }
        writer.flush().map_err(write_failed)?;
    }
    temp.as_file().sync_all().map_err(write_failed)?;
    check_cancelled(cancelled)?;
    check_inputs(report.request, destination)?;
    output::publish(temp, destination)
}

/// A report never takes the place of an input.
fn check_inputs(request: &MetricRequest, destination: &Path) -> Result<(), Stop> {
    for identity in [&request.identity.a, &request.identity.b] {
        if let Ok(path) = identity.input.path().to_path_buf() {
            check_source_slot(&path, destination)?;
        }
    }
    Ok(())
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), Stop> {
    if cancelled() {
        return Err(Stop::Cancelled);
    }
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // Result::map_err takes the error.
fn write_failed(error: io::Error) -> Stop {
    output::output(format!("Cannot write the metric report. {error}"))
}

fn serialize(writer: &mut impl Write, value: &impl Serialize) -> Result<(), Stop> {
    serde_json::to_writer(writer, value)
        .map_err(|error| output::output(format!("Cannot write the metric report. {error}")))
}

fn frame(row: &MetricRow, format: &PictureFormat) -> Frame {
    Frame {
        a: row.a,
        b: row.b,
        planes: Values::of(std::slice::from_ref(row), format).planes,
        structural: row
            .structural
            .map(|scores| structural(Some(scores), format)),
        vmaf: row.vmaf,
    }
}

fn json(
    writer: &mut impl Write,
    report: &Report<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    writer.write_all(b"{\"metadata\":").map_err(write_failed)?;
    serialize(writer, &Metadata::new(report))?;
    writer.write_all(b",\"frames\":[").map_err(write_failed)?;
    for (index, row) in report.rows.iter().enumerate() {
        check_cancelled(cancelled)?;
        if index > 0 {
            writer.write_all(b",\n").map_err(write_failed)?;
        }
        serialize(writer, &frame(row, &report.request.format))?;
    }
    writer.write_all(b"]}\n").map_err(write_failed)
}

/// One CSV field. A field that a spreadsheet can read as a formula gets a
/// leading apostrophe. A field with a separator, a quote or a line break is
/// quoted.
pub(super) fn csv_text(text: &str) -> String {
    let formula = text.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']);
    let text = if formula {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// Every leaf of `value` as a dotted key and its CSV field. Only text can
/// hold a formula: a number is written as it is.
fn flatten(key: &str, value: &Value, out: &mut Vec<(String, String)>) {
    let child = |name: &str| {
        if key.is_empty() {
            name.to_owned()
        } else {
            format!("{key}.{name}")
        }
    };
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                flatten(&child(name), value, out);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                flatten(&child(&index.to_string()), value, out);
            }
        }
        Value::Null => out.push((key.to_owned(), String::new())),
        Value::String(text) => out.push((key.to_owned(), csv_text(text))),
        other => out.push((key.to_owned(), other.to_string())),
    }
}

/// A number, or nothing when there is none. Never a formula.
fn number(value: Option<f64>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn csv(
    writer: &mut impl Write,
    report: &Report<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    let format = &report.request.format;
    // The metadata of the JSON report, one leaf in each record.
    let metadata = serde_json::to_value(Metadata::new(report))
        .map_err(|error| output::output(format!("Cannot write the metric report. {error}")))?;
    let mut leaves = Vec::new();
    flatten("", &metadata, &mut leaves);
    writeln!(writer, "key,value").map_err(write_failed)?;
    for (key, value) in leaves {
        writeln!(writer, "{key},{value}").map_err(write_failed)?;
    }
    let planes = plane_names(format);
    let mut header = "\na_output,b_output".to_owned();
    for measure in ["sse", "mse", "psnr_db"] {
        for plane in planes {
            let _ = write!(header, ",{measure}_{plane}");
        }
    }
    if report.request.structural.is_some() {
        for plane in planes {
            let _ = write!(header, ",structural_{plane}");
        }
    }
    if report.request.vmaf.is_some() {
        header.push_str(",vmaf");
    }
    writeln!(writer, "{header}").map_err(write_failed)?;
    for row in report.rows {
        check_cancelled(cancelled)?;
        let scores = Scores::of(std::slice::from_ref(row), format);
        let errors: Vec<&SampleError> = scores.planes[..format.planes()]
            .iter()
            .chain([&scores.all])
            .collect();
        let mut line = format!("{},{}", row.a, row.b);
        for error in &errors {
            let _ = write!(line, ",{}", error.sse);
        }
        for error in &errors {
            let _ = write!(line, ",{}", number(error.mse()));
        }
        for error in &errors {
            let psnr = match error.psnr(format.peak()) {
                Psnr::Infinite => "inf".to_owned(),
                other => number(other.decibels()),
            };
            let _ = write!(line, ",{psnr}");
        }
        if report.request.structural.is_some() {
            let scores = structural(row.structural, format);
            let values = [scores.y]
                .into_iter()
                .chain(scores.u)
                .chain(scores.v)
                .chain([scores.all]);
            for value in values {
                let _ = write!(line, ",{}", number(value.map(StructuralScore::value)));
            }
        }
        if report.request.vmaf.is_some() {
            let _ = write!(line, ",{}", number(row.vmaf.map(VmafScore::value)));
        }
        writeln!(writer, "{line}").map_err(write_failed)?;
    }
    Ok(())
}
