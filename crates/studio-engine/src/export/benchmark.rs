// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Repeat an authenticated memory workload. Report elapsed intervals, never CPU time.

mod profile;
mod results;
pub(crate) use results::read;

use std::io::Write;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use studio_domain::export::{
    BenchmarkResult, BenchmarkSettings, BenchmarkSink, BenchmarkStats, ExportArtifactKind,
    ExportProgress, ExportRange, ExportRequest, ExportStage,
};
use studio_domain::job::{FailureCode, WirePath};

use super::artifact::{self, Artifact, Verified};
use super::{Source, check_cancelled, input, samples, unsupported};
use crate::job::Stop;
use crate::output::ExportControl;
use crate::stream::{MAX_DOCUMENT_UNITS, document_limits, selected_settings};
use splot_decode::{Decoder, block_evidence::StageTimingReport};

pub(crate) const LIMIT: Duration = Duration::from_secs(300);

pub(crate) fn remaining(deadline: Instant) -> Result<Duration, Stop> {
    remaining_at(deadline, Instant::now())
}

fn remaining_at(deadline: Instant, now: Instant) -> Result<Duration, Stop> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return Err(Stop::failed(
            FailureCode::TooLarge,
            "The benchmark exceeded five minutes. No result was saved.",
        ));
    }
    Ok(remaining)
}

fn elapsed(end: Duration, start: Duration) -> Result<u64, Stop> {
    end.checked_sub(start)
        .map(ns)
        .ok_or_else(|| unsupported("The clock moved backwards. Run the benchmark again."))
}

fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Default, Debug, Serialize)]
struct Run {
    outputs: u64,
    setup_ns: u64,
    prerequisite_ns: u64,
    prerequisite_calls_ns: u64,
    selected_ns: u64,
    decoder_calls_ns: u64,
    sink_ns: u64,
    pass_wall_ns: u64,
}

struct Pass {
    timing: Run,
    backend: &'static str,
    digest: Option<String>,
    recording: Option<StageTimingReport>,
}

struct Workload<'a> {
    input: &'a [u8],
    request: &'a ExportRequest,
    threads: u8,
    control: &'a dyn ExportControl,
}

impl Workload<'_> {
    fn run(
        &self,
        sink: BenchmarkSink,
        record: bool,
        now: impl Fn() -> Result<Duration, Stop>,
    ) -> Result<Pass, Stop> {
        let request = self.request;
        let (first, last) = match request.range {
            ExportRange::All => (0, None),
            ExportRange::Inclusive { first, last } => (first, Some(last)),
        };
        let expected = request
            .expected
            .ok_or_else(|| unsupported("Select the sample format."))?;
        let mut digest = (sink == BenchmarkSink::Sha256).then(Sha256::new);
        let mut timing = Run::default();
        let start = now()?;
        let settings = selected_settings(
            usize::from(self.threads),
            document_limits(),
            request.grain,
            request.selection,
        )
        .map_err(|e| input::decode_failed(&e))?;
        let (decoder, capture) = if record {
            Decoder::new_with_stage_timing(settings, profile::EVENT_LIMIT)
                .map(|(decoder, capture)| (decoder, Some(capture)))
        } else {
            Decoder::new(settings).map(|decoder| (decoder, None))
        }
        .map_err(|e| input::decode_failed(&e))?;
        let backend = decoder.selected_backend().as_str();
        let ready = now()?;
        timing.setup_ns = elapsed(ready, start)?;
        let mut selected = ready;
        let count = input::decode_reader(
            self.input,
            request.source.framing,
            decoder,
            self.control,
            &now,
            |output, calls| {
                let at = output.ordinal;
                if at < first {
                    drop(output);
                    if at + 1 == first {
                        selected = now()?;
                        timing.prerequisite_ns = elapsed(selected, ready)?;
                        timing.prerequisite_calls_ns = ns(calls);
                    }
                    return Ok(false);
                }
                samples::check_format(&output.picture, expected)?;
                let frame = samples::frame(&output.picture)?;
                let before = now()?;
                if let Some(hash) = &mut digest {
                    let simd = output.picture.simd_backend();
                    frame.for_each_visible_byte_chunk(simd, |chunk| hash.update(chunk));
                }
                drop(output);
                let after = now()?;
                timing.sink_ns += elapsed(after, before)?;
                timing.selected_ns = elapsed(after, selected)?;
                timing.decoder_calls_ns = ns(calls) - timing.prerequisite_calls_ns;
                Ok(last == Some(at))
            },
        )?;
        if count <= first || last.is_some_and(|end| end >= count) {
            return Err(unsupported("The source ends before the selected output."));
        }
        timing.outputs = count - first;
        let digest = digest.map(|h| crate::artifact::hex(&h.finalize()));
        timing.pass_wall_ns = elapsed(now()?, start)?;
        if timing.selected_ns == 0 {
            return Err(unsupported(
                "The timer cannot resolve this interval. Select more outputs.",
            ));
        }
        Ok(Pass {
            timing,
            backend,
            digest,
            recording: capture.map(splot_decode::block_evidence::StageTimingCapture::finish),
        })
    }
}

fn verify(expected: &Pass, pass: &Pass, sink: BenchmarkSink) -> Result<(), Stop> {
    if pass.timing.outputs != expected.timing.outputs
        || pass.backend != expected.backend
        || sink == BenchmarkSink::Sha256
            && (pass.digest.is_none() || pass.digest != expected.digest)
    {
        return Err(Stop::failed(
            FailureCode::VerificationFailed,
            "The output count, native hash or decoder backend changed. Studio cannot verify this benchmark.",
        ));
    }
    Ok(())
}

fn median(sorted: &[u64]) -> u64 {
    let n = sorted.len();
    u64::midpoint(sorted[(n - 1) / 2], sorted[n / 2])
}

fn stats(runs: &[Run]) -> Result<BenchmarkStats, Stop> {
    if runs.is_empty() {
        return Err(unsupported("No timed run finished."));
    }
    Ok(distribution(
        runs.iter().map(|run| run.selected_ns).collect(),
    ))
}

fn distribution(mut times: Vec<u64>) -> BenchmarkStats {
    times.sort_unstable();
    let median_ns = median(&times);
    let p95_ns = times[(95 * times.len()).div_ceil(100) - 1];
    for time in &mut times {
        *time = time.abs_diff(median_ns);
    }
    times.sort_unstable();
    BenchmarkStats {
        median_ns,
        p95_ns,
        mad_ns: median(&times),
    }
}

pub(super) fn write(
    source: &mut Source<'_>,
    request: &ExportRequest,
    path: &WirePath,
    settings: &BenchmarkSettings,
    control: &dyn ExportControl,
    deadline: Instant,
) -> Result<(Verified, u64, BenchmarkResult), Stop> {
    if matches!(request.range,ExportRange::Inclusive{last,..} if last >= MAX_DOCUMENT_UNITS as u64)
    {
        return Err(unsupported("Select an output within the document limit."));
    }
    remaining(deadline)?;
    let mut file = Artifact::create(control, ExportArtifactKind::Benchmark, path, source.id())?;
    control.await_prepared()?;
    let cpu = cpu_name();
    let engine = results::engine_digest(control);
    let start = Instant::now();
    let now = || {
        let current = Instant::now();
        remaining_at(deadline, current)?;
        Ok(current.duration_since(start))
    };
    let input = source.extraction_bytes(&|| control.cancelled() || now().is_err());
    let read = now()?;
    let input = input?;
    let workload = Workload {
        input: &input,
        request,
        threads: settings.threads,
        control,
    };
    control.stage(ExportStage::Decoding);
    let warmup = workload.run(BenchmarkSink::Sha256, false, now)?;
    let prerequisites = match request.range {
        ExportRange::All => 0,
        ExportRange::Inclusive { first, .. } => first,
    };
    let per_pass = prerequisites + warmup.timing.outputs;
    let mut runs = Vec::with_capacity(settings.repetitions.into());
    for i in 1..=settings.repetitions {
        check_cancelled(control)?;
        let pass = workload.run(settings.sink, false, now)?;
        verify(&warmup, &pass, settings.sink)?;
        runs.push(pass.timing);
        control.progress(ExportProgress {
            decoded: per_pass * (1 + u64::from(i)),
            exported: u64::from(i),
            bytes_written: 0,
        });
    }
    control.stage(ExportStage::Verifying);
    let observations = if settings.profile.is_some() {
        Some(profile::measure(&workload, &warmup, now)?)
    } else {
        None
    };
    let final_pass = workload.run(BenchmarkSink::Sha256, false, now)?;
    verify(&warmup, &final_pass, BenchmarkSink::Sha256)?;
    let elapsed = now()?;
    let summary = stats(&runs)?;
    let mut report = json!({
        "schema": if observations.is_some() { "splot-decode-benchmark-v2" } else { "splot-decode-benchmark-v1" }, "status":"complete",
        "source": request.source.digest, "framing": request.source.framing,
        "range":request.range, "operating_point": request.selection, "grain":request.grain,
        "format":request.expected, "settings":settings, "frame_delay":1,
        "host":{"cpu":cpu, "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "available_threads":std::thread::available_parallelism().ok(), "backend":warmup.backend},
        "build":{"studio":env!("CARGO_PKG_VERSION"),"engine_sha256":engine,"commit":option_env!("SPLOT_STUDIO_BUILD_COMMIT").filter(|s| s.len()==40 && s.bytes().all(|b|b.is_ascii_hexdigit())),
            "codec":env!("SPLOT_CODEC_REVISION"), "compiler":env!("STUDIO_RUSTC"), "target":env!("STUDIO_TARGET"),
            "profile":env!("STUDIO_PROFILE"), "engine_opt_level":env!("STUDIO_OPT_LEVEL")},
        "outputs":warmup.timing.outputs, "prerequisite_outputs":prerequisites,
        "samples_sha256":warmup.digest, "sample_order":"visible Y U V in display order, 8-bit bytes or 10-bit little-endian words",
        "policy":"One hash warmup and one final hash verification. Each pass uses a fresh decoder and the same memory input. Null runs check counts without hashing.",
        "scope":"Selected wall time includes memory demux, decoder calls and output work through the last selected picture. The start follows setup or the preceding picture. Parallel decoder work can cross both boundaries.",
        "intervals":"Decoder calls count send, receive and drain inside the selected interval. Sink time includes sample hashing when enabled and picture release. Pass wall time includes setup, prerequisites, teardown and hash finalization.",
        "limits":{"source_bytes":64<<20,"seconds":LIMIT.as_secs()},
        "source_read_and_hash_ns":ns(read),"read_through_verification_ns":ns(elapsed),
        "warmup":warmup.timing,"runs":runs,"verification":final_pass.timing,"selected_wall":summary,
    });
    if let Some(observations) = observations {
        report["stage_profile"] = observations;
    }
    let bytes = serde_json::to_vec_pretty(&report).map_err(|e| unsupported(e.to_string()))?;
    file.write_all(&bytes)
        .map_err(|e| artifact::failed(control, e))?;
    let verified = file.verify()?;
    now()?;
    let result = BenchmarkResult {
        stats: summary,
        report_sha256: Some(verified.sha256.clone()),
    };
    Ok((verified, warmup.timing.outputs, result))
}

fn cpu_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    let name = {
        use std::io::Read;
        let mut info = String::new();
        std::fs::File::open("/proc/cpuinfo")
            .ok()?
            .take(65536)
            .read_to_string(&mut info)
            .ok()?;
        info.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_owned())
        })?
    };
    #[cfg(target_os = "macos")]
    let name = {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()?.trim().to_owned()
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let name = std::env::var("PROCESSOR_IDENTIFIER").ok()?;
    (!name.is_empty()
        && name.len() <= 160
        && !name.contains(['/', '\\', ':'])
        && !name.contains(char::is_control))
    .then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::Path;
    use studio_domain::analysis::Framing;
    use studio_domain::export::{ExportFormat, ExportSampleFormat, ExportSource};
    use studio_domain::job::{ChromaLayout, SourceFingerprint};
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::GrainPolicy;

    #[test]
    fn fake_clock_separates_setup_prerequisite_and_output_and_rejects_a_wrong_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inspect/fixtures/c16-closure-8.ivf");
        let bytes = std::fs::read(&path)?;
        let request = ExportRequest {
            source: ExportSource {
                path: WirePath::from_path(&path),
                fingerprint: SourceFingerprint::of(&std::fs::metadata(&path)?),
                digest: studio_domain::analysis::SourceDigest {
                    bytes: bytes.len() as u64,
                    sha256: crate::artifact::hex(&Sha256::digest(&bytes)),
                },
                framing: Framing::Ivf,
            },
            range: ExportRange::Inclusive { first: 1, last: 2 },
            selection: LayerDecodeSelection::Default,
            grain: GrainPolicy::Skip,
            layer: None,
            frame_rate: None,
            expected: Some(ExportSampleFormat {
                bit_depth: 8,
                chroma: ChromaLayout::Yuv420,
            }),
            format: ExportFormat::Benchmark {
                path: WirePath::from_path(&path.with_extension("json")),
                settings: BenchmarkSettings {
                    profile: None,
                    sink: BenchmarkSink::Sha256,
                    repetitions: 5,
                    threads: 1,
                },
            },
        };
        let work = Workload {
            input: &bytes,
            request: &request,
            threads: 1,
            control: &artifact::tests::Control,
        };
        let clock = Cell::new(500);
        let tick = || {
            clock.set(clock.get() + 10);
            Ok(Duration::from_nanos(clock.get()))
        };
        let pass = work
            .run(BenchmarkSink::Sha256, false, tick)
            .map_err(|e| format!("{e:?}"))?;
        let timing = &pass.timing;
        assert_eq!(timing.setup_ns, 10);
        assert!(
            timing.prerequisite_calls_ns > 0
                && timing.prerequisite_ns >= timing.prerequisite_calls_ns
        );
        assert_eq!(timing.outputs, 2);
        assert_eq!(timing.sink_ns, 20);
        assert_eq!(
            timing.pass_wall_ns,
            timing.setup_ns + timing.prerequisite_ns + timing.selected_ns + 10
        );
        let mut wrong = work
            .run(BenchmarkSink::Sha256, false, tick)
            .map_err(|e| format!("{e:?}"))?;
        wrong.digest = Some("0".repeat(64));
        assert!(
            matches!(verify(&pass,&wrong,BenchmarkSink::Sha256), Err(Stop::Failed(f)) if f.code==FailureCode::VerificationFailed)
        );
        Ok(())
    }

    #[test]
    fn distribution_keeps_the_tail_and_uses_median_absolute_deviation() -> Result<(), Stop> {
        let runs = [200, 3, 5, 1, 4].map(|selected_ns| Run {
            selected_ns,
            ..Run::default()
        });
        assert_eq!(
            stats(&runs)?,
            BenchmarkStats {
                median_ns: 4,
                p95_ns: 200,
                mad_ns: 1
            }
        );
        assert_eq!(stats(&runs[1..])?.median_ns, 3);
        assert!(stats(&[]).is_err());
        Ok(())
    }
}
