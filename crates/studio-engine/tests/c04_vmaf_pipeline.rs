// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! End-to-end C04.2 VMAF pipeline qualification through the real
//! `splot-studio-engine inspect` process (#291).
//!
//! Runs `c04-vmaf-reference` (#290) through the framed inspect protocol at both
//! 8-bit and 10-bit depths, verifies numerical agreement against pinned scalar
//! and SIMD oracle outputs, checks report export agreement (JSON and CSV), and
//! tests model corruption, wrong model identity, missing models, HDR refusal,
//! geometry limits, source replacement, cancellation and worker death.

mod common;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRefusal, MetricReportFormat, MetricRequest, MetricRow,
    StructuralMetric, VMAF_SCALAR_CPUMASK, VmafModel, VmafPooledScores, VmafRequest,
    VmafRuntimeIdentity,
};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, DescribeInput, ExternalReference,
    RawReferenceLayout, Reference, ReferenceFormat, Side, SideFacts, StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::options::OptionValue;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{
    BuildIdentity, Capabilities, Command, Envelope, Event, read_event, write_command, write_message,
};
use studio_domain::settings::OutputKind;
use studio_ipc::Memory;

use self::common::{TestResult, run_job, spec};

const ENGINE: &str = env!("CARGO_BIN_EXE_splot-studio-engine");

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/c04-vmaf-reference")
}

fn preview_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/preview/fixtures")
        .join(name)
}

const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

struct InspectProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<Result<Option<Envelope<Event>>, String>>,
    reader: Option<JoinHandle<()>>,
    next_id: u64,
    capabilities: Capabilities,
}

type MeasureResult = (u64, Vec<MetricRow>, MetricEnd, Option<VmafRuntimeIdentity>);

impl InspectProcess {
    fn spawn(models_dir_override: Option<&Path>) -> Result<Self, Box<dyn Error>> {
        let memory = Memory::create()?;
        let mut cmd = Process::new(ENGINE);
        memory
            .share_with(&mut cmd)
            .arg("inspect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(dir) = models_dir_override {
            cmd.env("SPLOT_STUDIO_VMAF_MODELS_DIR", dir);
        } else {
            cmd.env_remove("SPLOT_STUDIO_VMAF_MODELS_DIR");
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or("missing stdin")?;
        let mut stdout = memory.receiver(child.stdout.take().ok_or("missing stdout")?);
        let (tx, events) = mpsc::channel();
        let reader = thread::spawn(move || {
            loop {
                match read_event(&mut stdout) {
                    Ok(Some((env, _))) => {
                        if tx.send(Ok(Some(env))).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = tx.send(Ok(None));
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error.to_string()));
                        break;
                    }
                }
            }
        });
        let mut proc = Self {
            child,
            stdin: Some(stdin),
            events,
            reader: Some(reader),
            next_id: 1,
            capabilities: Capabilities::default(),
        };
        let hello_id = proc.send(Command::Hello {
            client: BuildIdentity {
                name: "c04-vmaf-pipeline-test".into(),
                version: "0.2.0".into(),
            },
        })?;
        let reply = proc.next_event()?;
        assert_eq!(reply.request_id, hello_id);
        let Event::Hello { capabilities, .. } = reply.body else {
            return Err(format!("expected Hello, got {:?}", reply.body).into());
        };
        proc.capabilities = capabilities;
        Ok(proc)
    }

    fn send(&mut self, command: Command) -> Result<u64, Box<dyn Error>> {
        let id = self.next_id;
        self.next_id += 1;
        let stdin = self.stdin.as_mut().ok_or("stdin closed")?;
        write_command(stdin, id, command)?;
        stdin.flush()?;
        Ok(id)
    }

    fn next_event(&mut self) -> Result<Envelope<Event>, Box<dyn Error>> {
        match self.next_event_or_eof()? {
            Some(env) => Ok(env),
            None => Err("inspect process closed stdout unexpectedly".into()),
        }
    }

    fn next_event_or_eof(&mut self) -> Result<Option<Envelope<Event>>, Box<dyn Error>> {
        match self.events.recv_timeout(REPLY_TIMEOUT) {
            Ok(Ok(item)) => Ok(item),
            Ok(Err(error)) => Err(format!("inspect read error: {error}").into()),
            Err(_) => {
                let _ = self.child.kill();
                Err(format!(
                    "inspect process timed out after {}s waiting for reply (next_id={})",
                    REPLY_TIMEOUT.as_secs(),
                    self.next_id
                )
                .into())
            }
        }
    }

    fn describe(&mut self, input: DescribeInput) -> Result<(String, SideFacts), Box<dyn Error>> {
        let id = self.send(Command::CompareDescribe { input })?;
        loop {
            let env = self.next_event()?;
            assert_eq!(env.request_id, id);
            match env.body {
                Event::CompareProgress { .. } => {}
                Event::CompareDescribed {
                    codec_revision,
                    facts,
                } => return Ok((codec_revision, *facts)),
                other => return Err(format!("describe failed: {other:?}").into()),
            }
        }
    }

    fn measure(&mut self, request: &MetricRequest) -> Result<MeasureResult, Box<dyn Error>> {
        let id = self.send(Command::CompareMeasure {
            request: Box::new(request.clone()),
            y4m_header_proof: None,
        })?;
        let mut rows = Vec::new();
        loop {
            let env = self.next_event()?;
            assert_eq!(env.request_id, id);
            match env.body {
                Event::CompareMetricRows { first, rows: page } => {
                    assert_eq!(usize::try_from(first).ok(), Some(rows.len()));
                    assert!(page.iter().all(|row| request.accepts_row(row)));
                    rows.extend(page);
                }
                Event::CompareMeasured {
                    measured,
                    end,
                    vmaf_runtime,
                    ..
                } => {
                    assert_eq!(rows.len() as u64, measured);
                    return Ok((id, rows, end, vmaf_runtime.map(|r| *r)));
                }
                other => return Err(format!("unexpected measure event: {other:?}").into()),
            }
        }
    }

    fn export_report(
        &mut self,
        measurement: u64,
        destination: &Path,
        format: MetricReportFormat,
    ) -> Result<u64, Box<dyn Error>> {
        let id = self.send(Command::CompareMetricsExport {
            measurement,
            destination: WirePath::from_path(destination),
            format,
        })?;
        loop {
            let env = self.next_event()?;
            assert_eq!(env.request_id, id);
            match env.body {
                Event::CompareMetricsExportPrepared { partial, .. } => {
                    let stdin = self.stdin.as_mut().ok_or("stdin closed")?;
                    write_message(
                        stdin,
                        &Envelope::new(
                            id,
                            Command::TempRecorded {
                                partial,
                                failure: None,
                            },
                        ),
                    )?;
                    stdin.flush()?;
                }
                Event::CompareMetricsExported { bytes, .. } => return Ok(bytes),
                other => return Err(format!("export failed: {other:?}").into()),
            }
        }
    }
}

impl Drop for InspectProcess {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn encode_y4m_lossless(y4m_path: &Path, ivf_path: &Path) {
    let mut job = spec(y4m_path, ivf_path, OutputKind::Ivf);
    job.settings.values.insert(
        "rate_control".into(),
        OptionValue::Record(BTreeMap::from([
            ("mode".into(), OptionValue::Choice("constant_qp".into())),
            ("qp".into(), OptionValue::Integer(0)),
        ])),
    );
    let (_, end) = run_job(job, |_, _| {});
    assert!(
        matches!(end, Event::Completed { .. }),
        "lossless encode failed for {}: {end:?}",
        ivf_path.display()
    );
}

/// Wraps a raw 64 x 48 4:2:0 planar `.yuv` stream as Y4M and encodes it
/// losslessly into AV2 IVF so decoded Side B planes are bit-exact to the fixture.
fn encode_lossless_ivf_from_yuv(
    yuv_path: &Path,
    width: u32,
    height: u32,
    bit_depth: u8,
    frames: usize,
    out_dir: &Path,
    stem: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    let raw = fs::read(yuv_path)?;
    let y4m_path = out_dir.join(format!("{stem}.y4m"));
    let colour = if bit_depth == 8 { "C420" } else { "C420p10" };
    let sample_bytes = if bit_depth == 8 { 1 } else { 2 };
    let frame_bytes = ((width * height) + 2 * (width / 2) * (height / 2)) as usize * sample_bytes;
    assert_eq!(raw.len(), frame_bytes * frames);
    let mut y4m = Vec::with_capacity(raw.len() + 64 + frames * 6);
    writeln!(y4m, "YUV4MPEG2 W{width} H{height} F24:1 Ip A1:1 {colour}")?;
    for idx in 0..frames {
        y4m.extend_from_slice(b"FRAME\n");
        y4m.extend_from_slice(&raw[idx * frame_bytes..(idx + 1) * frame_bytes]);
    }
    fs::write(&y4m_path, &y4m)?;
    let ivf_path = out_dir.join(format!("{stem}.ivf"));
    encode_y4m_lossless(&y4m_path, &ivf_path);
    Ok(ivf_path)
}

/// Encodes a synthetic SDR monochrome or 4:2:0 Y4M clip with explicit dimensions.
fn encode_synthetic_ivf(
    out_dir: &Path,
    stem: &str,
    width: u32,
    height: u32,
    bit_depth: u8,
    monochrome: bool,
    frames: usize,
) -> Result<PathBuf, Box<dyn Error>> {
    let y4m_path = out_dir.join(format!("{stem}.y4m"));
    let colour = match (monochrome, bit_depth) {
        (true, 8) => "Cmono",
        (true, 10) => "Cmono10",
        (false, 8) => "C420",
        _ => "C420p10",
    };
    let scale = if bit_depth == 8 { 1_u16 } else { 4_u16 };
    let mut y4m = Vec::new();
    writeln!(y4m, "YUV4MPEG2 W{width} H{height} F24:1 Ip A1:1 {colour}")?;
    for f in 0..frames {
        y4m.extend_from_slice(b"FRAME\n");
        for y in 0..height {
            for x in 0..width {
                let f_u32 = u32::try_from(f)?;
                let sample = u16::try_from(((x * 5 + y * 3 + f_u32 * 7) % 180) + 32)? * scale;
                if bit_depth == 8 {
                    y4m.push(u8::try_from(sample)?);
                } else {
                    y4m.extend_from_slice(&sample.to_le_bytes());
                }
            }
        }
        if !monochrome {
            let cw = width.div_ceil(2) as usize;
            let ch = height.div_ceil(2) as usize;
            let chroma = 128 * scale;
            for _ in 0..(cw * ch * 2) {
                if bit_depth == 8 {
                    y4m.push(u8::try_from(chroma)?);
                } else {
                    y4m.extend_from_slice(&chroma.to_le_bytes());
                }
            }
        }
    }
    fs::write(&y4m_path, &y4m)?;
    let ivf_path = out_dir.join(format!("{stem}.ivf"));
    encode_y4m_lossless(&y4m_path, &ivf_path);
    Ok(ivf_path)
}

fn raw_vs_stream_session(
    inspect: &mut InspectProcess,
    ref_yuv: &Path,
    layout_path: &Path,
    dist_ivf: &Path,
) -> Result<ComparisonSession, Box<dyn Error>> {
    let layout: RawReferenceLayout = serde_json::from_str(&fs::read_to_string(layout_path)?)?;
    let setup = ComparisonSetup {
        a: Reference::External(ExternalReference {
            path: WirePath::from_path(ref_yuv),
            format: ReferenceFormat::Raw(layout),
            grain: GrainPolicy::Skip,
        }),
        b: StreamInput {
            path: WirePath::from_path(dist_ivf),
            selection: LayerDecodeSelection::Default,
            encode: None,
        },
        grain: GrainPolicy::Skip,
        basis: AlignmentBasis::AssumedOffset { offset: 0 },
    };
    let (rev_a, facts_a) = inspect.describe(setup.describe(Side::A)?)?;
    let (rev_b, facts_b) = inspect.describe(setup.describe(Side::B)?)?;
    assert_eq!(rev_a, rev_b);
    Ok(ComparisonSession::resolve(setup, rev_a, facts_a, facts_b)?)
}

fn stream_pair_session(
    inspect: &mut InspectProcess,
    a: &Path,
    b: &Path,
) -> Result<ComparisonSession, Box<dyn Error>> {
    let stream = |path: &Path| StreamInput {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let mut setup = ComparisonSetup::new(Reference::Stream(stream(a)), stream(b));
    setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    setup.grain = GrainPolicy::Skip;
    let (rev_a, facts_a) = inspect.describe(setup.describe(Side::A)?)?;
    let (rev_b, facts_b) = inspect.describe(setup.describe(Side::B)?)?;
    assert_eq!(rev_a, rev_b);
    Ok(ComparisonSession::resolve(setup, rev_a, facts_a, facts_b)?)
}

fn model_from_id(id: &str) -> Result<VmafModel, Box<dyn Error>> {
    match id {
        "vmaf_v0.6.1" => Ok(VmafModel::VmafV061),
        "vmaf_v0.6.1neg" => Ok(VmafModel::VmafV061Neg),
        "vmaf_4k_v0.6.1" => Ok(VmafModel::Vmaf4kV061),
        "vmaf_4k_v0.6.1neg" => Ok(VmafModel::Vmaf4kV061Neg),
        other => Err(format!("unknown model id {other}").into()),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn c04_reference_vector_matches_pinned_outputs_and_exports_reports() -> TestResult {
    let mut inspect = InspectProcess::spawn(None)?;
    let vmaf_cap = inspect
        .capabilities
        .vmaf
        .clone()
        .ok_or("inspect Hello must advertise vmaf capability")?;

    if !cfg!(vmaf_linked) {
        assert!(!vmaf_cap.available);
        assert!(vmaf_cap.unavailable_reason.is_some());
        return Ok(());
    }

    assert!(
        vmaf_cap.available,
        "expected linked VMAF with dev models: {vmaf_cap:?}"
    );
    assert_eq!(vmaf_cap.available_models, VmafModel::ALL);
    let build = vmaf_cap
        .runtime
        .as_ref()
        .ok_or("missing VMAF runtime build")?;
    assert_eq!(build.source_tag, "v3.2.1");
    assert_eq!(
        build.source_archive_sha256,
        "5df7386911bc15fd1ca783132528748d219768ae4fc5f8e0b61184f041648092"
    );
    assert_eq!(build.library_sha256.len(), 64);

    let dir = tempfile::tempdir()?;
    let fixtures = fixture_dir();
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(fixtures.join("manifest.json"))?)?;
    let cases = manifest["reference_cases"]
        .as_array()
        .ok_or("missing reference_cases")?;

    // Losslessly encode every distinct distorted YUV fixture once.
    let mut ivfs: BTreeMap<(u8, String), PathBuf> = BTreeMap::new();
    for depth in [8_u8, 10_u8] {
        let suffix = if depth == 8 { "8bit" } else { "10bit-le" };
        for variant in ["ref", "blurred-edge", "ringing", "one-bad-frame"] {
            let file = format!("{variant}-{suffix}.yuv");
            let ivf = encode_lossless_ivf_from_yuv(
                &fixtures.join(&file),
                64,
                48,
                depth,
                4,
                dir.path(),
                &format!("{variant}-{depth}bit"),
            )?;
            ivfs.insert((depth, file), ivf);
        }
    }

    let mut exported_once = false;
    for case in cases {
        let id = case["id"].as_str().ok_or("missing id")?;
        let depth = u8::try_from(case["bit_depth"].as_u64().ok_or("missing depth")?)?;
        let model = model_from_id(case["model"].as_str().ok_or("missing model")?)?;
        let ref_file = case["reference"].as_str().ok_or("missing reference")?;
        let dist_file = case["distorted"].as_str().ok_or("missing distorted")?;
        let layout_file = case["layout"].as_str().ok_or("missing layout")?;

        let dist_ivf = ivfs
            .get(&(depth, dist_file.to_owned()))
            .ok_or("missing encoded ivf")?;
        let session = raw_vs_stream_session(
            &mut inspect,
            &fixtures.join(ref_file),
            &fixtures.join(layout_file),
            dist_ivf,
        )?;

        // 1. Scalar reference run (`cpumask = 63`, `threads = 2`): must match <= 1e-6.
        let scalar_req = MetricRequest::of_with_vmaf(
            &session,
            MetricRange::All,
            Some(VmafRequest {
                model,
                cpumask: VMAF_SCALAR_CPUMASK,
                threads: 2,
            }),
        )?;
        let (measurement_id, rows, end, runtime) = inspect.measure(&scalar_req)?;
        assert_eq!(end, MetricEnd::Complete, "{id}");
        let runtime = runtime.ok_or("missing vmaf_runtime on complete run")?;
        assert_eq!(runtime.model, model);
        assert_eq!(runtime.model_sha256, model.sha256());
        assert_eq!(runtime.cpumask, VMAF_SCALAR_CPUMASK);
        assert_eq!(runtime.build.source_tag, "v3.2.1");

        let expected_frames = case["scalar_reference"]["per_frame"]
            .as_array()
            .ok_or("missing per_frame")?;
        assert_eq!(rows.len(), expected_frames.len(), "{id}");
        for (idx, (row, want)) in rows.iter().zip(expected_frames).enumerate() {
            let actual = row.vmaf.ok_or("missing row vmaf")?.value();
            let expected = want.as_f64().ok_or("non-numeric expected")?;
            assert!(
                (actual - expected).abs() <= 1e-6,
                "{id} scalar frame {idx}: actual={actual} expected={expected}"
            );
        }
        let pooled = VmafPooledScores::of(&rows).ok_or("missing pooled scores")?;
        let exp_pooled = &case["scalar_reference"]["pooled"];
        for (label, actual, want) in [
            ("min", pooled.min.value(), exp_pooled["min"].as_f64()),
            ("max", pooled.max.value(), exp_pooled["max"].as_f64()),
            ("mean", pooled.mean.value(), exp_pooled["mean"].as_f64()),
            (
                "harmonic_mean",
                pooled.harmonic_mean.value(),
                exp_pooled["harmonic_mean"].as_f64(),
            ),
        ] {
            let expected = want.ok_or("missing pooled expected")?;
            assert!(
                (actual - expected).abs() <= 1e-6,
                "{id} scalar {label}: actual={actual} expected={expected}"
            );
        }

        // Export JSON and CSV on one complete case and confirm exact identity/score parity.
        if !exported_once && id == "one-bad-frame-10bit-vmaf_v0.6.1" {
            let json_path = dir.path().join("vmaf-report.json");
            let csv_path = dir.path().join("vmaf-report.csv");
            inspect.export_report(measurement_id, &json_path, MetricReportFormat::Json)?;
            inspect.export_report(measurement_id, &csv_path, MetricReportFormat::Csv)?;

            let report_json: Value = serde_json::from_str(&fs::read_to_string(&json_path)?)?;
            assert_eq!(report_json["metadata"]["schema"], 3);
            assert_eq!(
                report_json["metadata"]["metric"]["vmaf"]["model_id"],
                "vmaf_v0.6.1"
            );
            assert_eq!(
                report_json["metadata"]["metric"]["vmaf"]["model_sha256"],
                VmafModel::VmafV061.sha256()
            );
            assert_eq!(
                report_json["metadata"]["metric"]["vmaf_runtime"]["build"]["source_tag"],
                "v3.2.1"
            );
            assert_eq!(
                report_json["metadata"]["metric"]["vmaf_runtime"]["model_sha256"],
                VmafModel::VmafV061.sha256()
            );
            let agg_hmean = report_json["metadata"]["aggregate"]["vmaf"]["harmonic_mean"]
                .as_f64()
                .ok_or("missing json aggregate harmonic_mean")?;
            assert!((agg_hmean - pooled.harmonic_mean.value()).abs() <= 1e-9);

            let csv = fs::read_to_string(&csv_path)?;
            assert!(csv.contains("metric.vmaf.model_id,vmaf_v0.6.1"));
            assert!(csv.contains(&format!(
                "metric.vmaf_runtime.model_sha256,{}",
                VmafModel::VmafV061.sha256()
            )));
            assert!(csv.contains(",vmaf\n"));
            exported_once = true;
        }

        // 2. Host SIMD run (`cpumask = 0`): must agree within declared cross-ISA tolerance.
        let simd_tol = if depth == 8 { 0.15 } else { 1e-6 };
        let simd_req = MetricRequest::of_with_vmaf(
            &session,
            MetricRange::All,
            Some(VmafRequest {
                model,
                cpumask: 0,
                threads: 2,
            }),
        )?;
        let (_, simd_rows, simd_end, _) = inspect.measure(&simd_req)?;
        assert_eq!(simd_end, MetricEnd::Complete, "{id} simd");
        for (idx, (row, want)) in simd_rows.iter().zip(expected_frames).enumerate() {
            let actual = row.vmaf.ok_or("missing simd vmaf")?.value();
            let expected = want.as_f64().ok_or("non-numeric expected")?;
            assert!(
                (actual - expected).abs() <= simd_tol,
                "{id} simd frame {idx}: actual={actual} expected={expected} tol={simd_tol}"
            );
        }
    }
    assert!(exported_once, "expected to export VMAF report");

    // 3. Distinct 4K model check on 8-bit blurred-edge.
    let blur8_session = raw_vs_stream_session(
        &mut inspect,
        &fixtures.join("ref-8bit.yuv"),
        &fixtures.join("layout-8bit.json"),
        ivfs.get(&(8, "blurred-edge-8bit.yuv".to_owned()))
            .ok_or("missing blur8 ivf")?,
    )?;
    let req_4k = MetricRequest::of_with_vmaf(
        &blur8_session,
        MetricRange::All,
        Some(VmafRequest {
            model: VmafModel::Vmaf4kV061,
            cpumask: VMAF_SCALAR_CPUMASK,
            threads: 1,
        }),
    )?;
    let (_, rows_4k, end_4k, runtime_4k) = inspect.measure(&req_4k)?;
    assert_eq!(end_4k, MetricEnd::Complete);
    assert_eq!(
        runtime_4k.map(|r| r.model_sha256),
        Some(VmafModel::Vmaf4kV061.sha256().to_owned())
    );
    let pooled_4k = VmafPooledScores::of(&rows_4k).ok_or("missing 4k pooled")?;
    assert!((pooled_4k.mean.value() - 68.815_517).abs() <= 1e-6);

    // 4. Monochrome odd-dimension 63x47 native AV2 stream works cleanly under Option 1 C API.
    let mono_ivf = encode_synthetic_ivf(dir.path(), "mono-63x47", 63, 47, 8, true, 4)?;
    let mono_session = stream_pair_session(&mut inspect, &mono_ivf, &mono_ivf)?;
    let mono_req = MetricRequest::of_with_vmaf(
        &mono_session,
        MetricRange::All,
        Some(VmafRequest {
            model: VmafModel::VmafV061,
            cpumask: VMAF_SCALAR_CPUMASK,
            threads: 1,
        }),
    )?;
    let (_, mono_rows, mono_end, _) = inspect.measure(&mono_req)?;
    assert_eq!(mono_end, MetricEnd::Complete);
    assert_eq!(mono_rows.len(), 4);
    assert!(mono_rows.iter().all(|row| row.vmaf.is_some()));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn missing_corrupt_and_wrong_identity_models_fail_cleanly_while_mse_psnr_ssim_stay_usable()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let fixtures = fixture_dir();
    let ivf = encode_lossless_ivf_from_yuv(
        &fixtures.join("ref-8bit.yuv"),
        64,
        48,
        8,
        4,
        dir.path(),
        "ref8",
    )?;

    // 1. Missing models directory (empty dir).
    let empty_models = dir.path().join("empty-models");
    fs::create_dir(&empty_models)?;
    let mut inspect_missing = InspectProcess::spawn(Some(&empty_models))?;
    let cap = inspect_missing
        .capabilities
        .vmaf
        .clone()
        .ok_or("missing vmaf cap")?;
    assert!(!cap.available);
    assert_eq!(cap.available_models, []);
    assert!(cap.unavailable_reason.is_some());

    let session = stream_pair_session(&mut inspect_missing, &ivf, &ivf)?;
    let vmaf_req = MetricRequest::of_with_vmaf(
        &session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    let (_, rows, end, runtime) = inspect_missing.measure(&vmaf_req)?;
    assert_eq!(rows, []);
    assert!(runtime.is_none());
    if cfg!(vmaf_linked) {
        assert!(
            matches!(
                end,
                MetricEnd::Failed {
                    code: AnalysisFailure::Missing,
                    ..
                }
            ),
            "expected Missing, got {end:?}"
        );
    } else {
        assert!(matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ));
    }

    // MSE/PSNR + SSIM still work on the exact same inspect process.
    let ssim_req = MetricRequest::of_with_structural(
        &session,
        MetricRange::All,
        Some(StructuralMetric::SsimWang2004Gaussian11V1),
    )?;
    let (_, ssim_rows, ssim_end, _) = inspect_missing.measure(&ssim_req)?;
    assert_eq!(ssim_end, MetricEnd::Complete);
    assert_eq!(ssim_rows.len(), 4);

    if !cfg!(vmaf_linked) {
        return Ok(());
    }

    // 2. Corrupt model JSON copied into vmaf_v0.6.1.json.
    let corrupt_models = dir.path().join("corrupt-models");
    fs::create_dir(&corrupt_models)?;
    fs::copy(
        fixtures.join("corrupt-model.json"),
        corrupt_models.join(VmafModel::VmafV061.filename()),
    )?;
    let mut inspect_corrupt = InspectProcess::spawn(Some(&corrupt_models))?;
    let session = stream_pair_session(&mut inspect_corrupt, &ivf, &ivf)?;
    let req = MetricRequest::of_with_vmaf(
        &session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    let (_, rows, end, runtime) = inspect_corrupt.measure(&req)?;
    assert!(rows.is_empty() && runtime.is_none());
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ),
        "expected Unsupported for corrupt model, got {end:?}"
    );

    // 3. Structurally valid wrong-identity model (vmaf_v0.6.1neg.json placed at vmaf_v0.6.1.json).
    let wrong_models = dir.path().join("wrong-models");
    fs::create_dir(&wrong_models)?;
    let models_root = std::env::var_os("SPLOT_STUDIO_VMAF_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../native/vmaf/out")
                    .join(option_env!("SPLOT_VMAF_TARGET").unwrap_or("macos-arm64"))
            },
            PathBuf::from,
        );
    let dev_neg = models_root
        .join("models")
        .join(VmafModel::VmafV061Neg.filename());
    fs::copy(&dev_neg, wrong_models.join(VmafModel::VmafV061.filename()))?;
    let mut inspect_wrong = InspectProcess::spawn(Some(&wrong_models))?;
    assert!(
        !inspect_wrong
            .capabilities
            .vmaf
            .as_ref()
            .is_some_and(|c| c.available_models.contains(&VmafModel::VmafV061))
    );
    let session = stream_pair_session(&mut inspect_wrong, &ivf, &ivf)?;
    let req = MetricRequest::of_with_vmaf(
        &session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    let (_, rows, end, runtime) = inspect_wrong.measure(&req)?;
    assert!(rows.is_empty() && runtime.is_none());
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ),
        "expected SHA-256 refusal for substituted valid model, got {end:?}"
    );
    Ok(())
}

#[test]
fn hdr_small_geometry_and_domain_mismatches_are_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = InspectProcess::spawn(None)?;

    // 1. Real HDR PQ AV2 stream (transfer 16) is refused by VMAF SDR policy.
    let pq_ivf = preview_fixture("syn-pq-420-10bit-64x64.ivf");
    let pq_session = stream_pair_session(&mut inspect, &pq_ivf, &pq_ivf)?;
    assert_eq!(
        MetricRequest::of_with_vmaf(
            &pq_session,
            MetricRange::All,
            Some(VmafRequest::new(VmafModel::VmafV061)),
        ),
        Err(MetricRefusal::VmafUnsupportedTransfer { transfer: 16 })
    );

    // 2. Too-small geometry (16 x 16, where libvmaf crashes with SIGBUS).
    let tiny_ivf = encode_synthetic_ivf(dir.path(), "tiny16", 16, 16, 8, false, 2)?;
    let tiny_session = stream_pair_session(&mut inspect, &tiny_ivf, &tiny_ivf)?;
    assert_eq!(
        MetricRequest::of_with_vmaf(
            &tiny_session,
            MetricRange::All,
            Some(VmafRequest::new(VmafModel::VmafV061)),
        ),
        Err(MetricRefusal::VmafSize { minimum: 34 })
    );

    // 3. Mismatched bit depth (8-bit vs 10-bit) and mismatched geometry (64x48 vs 62x48).
    let s8 = encode_synthetic_ivf(dir.path(), "s8", 64, 48, 8, false, 2)?;
    let s10 = encode_synthetic_ivf(dir.path(), "s10", 64, 48, 10, false, 2)?;
    let s62 = encode_synthetic_ivf(dir.path(), "s62", 62, 48, 8, false, 2)?;
    let depth_mismatch = stream_pair_session(&mut inspect, &s8, &s10)?;
    assert_eq!(
        MetricRequest::of_with_vmaf(
            &depth_mismatch,
            MetricRange::All,
            Some(VmafRequest::new(VmafModel::VmafV061)),
        ),
        Err(MetricRefusal::Incompatible)
    );
    let geom_mismatch = stream_pair_session(&mut inspect, &s8, &s62)?;
    assert_eq!(
        MetricRequest::of_with_vmaf(
            &geom_mismatch,
            MetricRange::All,
            Some(VmafRequest::new(VmafModel::VmafV061)),
        ),
        Err(MetricRefusal::Incompatible)
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn source_replacement_cancellation_and_worker_death_yield_no_complete_result() -> TestResult {
    if !cfg!(vmaf_linked) {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let fixtures = fixture_dir();

    // 1. Source replacement before measurement invalidates the run with zero rows.
    let ivf_a = encode_lossless_ivf_from_yuv(
        &fixtures.join("ref-8bit.yuv"),
        64,
        48,
        8,
        4,
        dir.path(),
        "replace-a",
    )?;
    let ivf_b = encode_lossless_ivf_from_yuv(
        &fixtures.join("blurred-edge-8bit.yuv"),
        64,
        48,
        8,
        4,
        dir.path(),
        "replace-b",
    )?;
    let mut inspect = InspectProcess::spawn(None)?;
    let session = stream_pair_session(&mut inspect, &ivf_a, &ivf_b)?;
    let req = MetricRequest::of_with_vmaf(
        &session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    // Replace Side B with Side A bytes after describing.
    fs::copy(&ivf_a, &ivf_b)?;
    let (_, rows, end, runtime) = inspect.measure(&req)?;
    assert!(rows.is_empty() && runtime.is_none());
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ),
        "expected SourceChanged, got {end:?}"
    );

    // 2. Cancellation during a larger VMAF measurement stops cleanly and keeps worker healthy.
    let big = encode_synthetic_ivf(dir.path(), "cancel-256", 256, 192, 8, false, 40)?;
    let big_session = stream_pair_session(&mut inspect, &big, &big)?;
    let big_req = MetricRequest::of_with_vmaf(
        &big_session,
        MetricRange::All,
        Some(VmafRequest {
            model: VmafModel::VmafV061,
            cpumask: VMAF_SCALAR_CPUMASK,
            threads: 1,
        }),
    )?;
    let measure_id = inspect.send(Command::CompareMeasure {
        request: Box::new(big_req),
        y4m_header_proof: None,
    })?;
    let cancel_id = inspect.send(Command::CompareMeasureCancel {
        measurement: measure_id,
    })?;
    let mut saw_cancel_ack = false;
    let mut saw_end = None;
    loop {
        let env = inspect.next_event()?;
        if env.request_id == cancel_id {
            assert_eq!(env.body, Event::CancelRequested);
            saw_cancel_ack = true;
        } else if env.request_id == measure_id {
            match env.body {
                Event::CompareMetricRows { .. } => {}
                Event::CompareMeasured {
                    measured,
                    end,
                    vmaf_runtime,
                    ..
                } => {
                    assert_eq!(end, MetricEnd::Cancelled);
                    assert_eq!(measured, 0);
                    assert!(vmaf_runtime.is_none());
                    saw_end = Some(end);
                }
                other => return Err(format!("unexpected cancel event: {other:?}").into()),
            }
        }
        if saw_cancel_ack && saw_end.is_some() {
            break;
        }
    }

    // Worker must remain responsive after cancellation.
    let small_session = stream_pair_session(&mut inspect, &ivf_a, &ivf_a)?;
    let small_req = MetricRequest::of_with_vmaf(
        &small_session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    let (_, ok_rows, ok_end, ok_runtime) = inspect.measure(&small_req)?;
    assert_eq!(ok_end, MetricEnd::Complete);
    assert_eq!(ok_rows.len(), 4);
    assert!(ok_runtime.is_some());

    // 3. Service-level pool exhaustion: 8192 x 8192 8-bit requires 5 * 64 MiB = 320 MiB > 256 MiB cap.
    let mut huge_req = small_req.clone();
    huge_req.format.width = 8192;
    huge_req.format.height = 8192;
    if let Some([a, b]) = huge_req.native_domains.as_mut() {
        a.width = 8192;
        a.height = 8192;
        b.width = 8192;
        b.height = 8192;
    }
    let (_, huge_rows, huge_end, huge_runtime) = inspect.measure(&huge_req)?;
    assert_eq!(huge_rows, []);
    assert!(huge_runtime.is_none());
    assert!(
        matches!(
            huge_end,
            MetricEnd::Failed {
                code: AnalysisFailure::LimitReached,
                ..
            }
        ),
        "expected LimitReached for pool exhaustion, got {huge_end:?}"
    );
    // Worker stays healthy after pool exhaustion refusal.
    let (_, after_rows, after_end, after_runtime) = inspect.measure(&small_req)?;
    assert_eq!(after_end, MetricEnd::Complete);
    assert_eq!(after_rows.len(), 4);
    assert!(after_runtime.is_some());

    // 4. SourceChanged takes precedence over missing VMAF models even when
    // length and mtime stay unchanged (so VMAF setup runs before digest verification).
    let empty_dir = dir.path().join("precedence-empty-models");
    fs::create_dir(&empty_dir)?;
    let mut inspect_precedence = InspectProcess::spawn(Some(&empty_dir))?;
    let ivf_prec = encode_lossless_ivf_from_yuv(
        &fixtures.join("blurred-edge-8bit.yuv"),
        64,
        48,
        8,
        4,
        dir.path(),
        "prec-b",
    )?;
    let prec_session = stream_pair_session(&mut inspect_precedence, &ivf_a, &ivf_prec)?;
    let prec_req = MetricRequest::of_with_vmaf(
        &prec_session,
        MetricRange::All,
        Some(VmafRequest::new(VmafModel::VmafV061)),
    )?;
    // Unchanged file first hits Missing model.
    let (_, _, missing_end, _) = inspect_precedence.measure(&prec_req)?;
    assert!(
        matches!(
            missing_end,
            MetricEnd::Failed {
                code: AnalysisFailure::Missing,
                ..
            }
        ),
        "unchanged file should fail with Missing, got {missing_end:?}"
    );
    // Flip a byte in-place and restore mtime so VerifiedFile::open passes and
    // digest verification overrides Missing with SourceChanged.
    let orig_mtime = fs::metadata(&ivf_prec)?.modified()?;
    let mut altered = fs::read(&ivf_prec)?;
    let last_byte = altered.last_mut().ok_or("empty ivf")?;
    *last_byte ^= 0x01;
    let file = fs::OpenOptions::new().write(true).open(&ivf_prec)?;
    fs::write(&ivf_prec, &altered)?;
    file.set_modified(orig_mtime)?;
    drop(file);
    let (_, prec_rows, prec_end, prec_runtime) = inspect_precedence.measure(&prec_req)?;
    assert_eq!(prec_rows, []);
    assert!(prec_runtime.is_none());
    assert!(
        matches!(
            prec_end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ),
        "SourceChanged must beat Missing model, got {prec_end:?}"
    );

    // 5. Worker death mid-measurement yields EOF and no complete result.
    let mut doomed = InspectProcess::spawn(None)?;
    let doomed_session = stream_pair_session(&mut doomed, &big, &big)?;
    let doomed_req = MetricRequest::of_with_vmaf(
        &doomed_session,
        MetricRange::All,
        Some(VmafRequest {
            model: VmafModel::VmafV061,
            cpumask: VMAF_SCALAR_CPUMASK,
            threads: 1,
        }),
    )?;
    let _ = doomed.send(Command::CompareMeasure {
        request: Box::new(doomed_req),
        y4m_header_proof: None,
    })?;
    doomed.child.kill()?;
    let _ = doomed.child.wait()?;
    let mut saw_complete = false;
    while let Some(env) = doomed.next_event_or_eof()? {
        if matches!(
            env.body,
            Event::CompareMeasured {
                end: MetricEnd::Complete,
                ..
            }
        ) {
            saw_complete = true;
        }
    }
    assert!(!saw_complete, "killed worker must never yield Complete");
    Ok(())
}
