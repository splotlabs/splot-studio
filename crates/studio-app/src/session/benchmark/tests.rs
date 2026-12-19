// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A comparison needs the same measured workload, independent of file names.

use super::*;
use studio_domain::analysis::{Framing, SourceDigest};
use studio_domain::benchmark::{Build, Host};
use studio_domain::export::{
    BenchmarkResult, BenchmarkSettings, BenchmarkSink, BenchmarkStats, ExportRange, ExportRequest,
    ExportSampleFormat, ExportSource,
};
use studio_domain::job::{ChromaLayout, SourceFingerprint, WirePath};

fn record(id: u64) -> Record {
    let path = |name: &str| WirePath::from_path(&crate::testing::abs(&format!("/{id}-{name}")));
    let stats = BenchmarkStats {
        median_ns: 15,
        p95_ns: 22,
        mad_ns: 2,
    };
    let digest = "d".repeat(64);
    Record {
        id,
        job: ReadBenchmark {
            request: ExportRequest {
                source: ExportSource {
                    path: path("source.ivf"),
                    fingerprint: SourceFingerprint {
                        len: 32,
                        modified: None,
                    },
                    digest: SourceDigest {
                        bytes: 32,
                        sha256: "a".repeat(64),
                    },
                    framing: Framing::Ivf,
                },
                range: ExportRange::All,
                layer: None,
                selection: studio_domain::layers::LayerDecodeSelection::Default,
                grain: studio_domain::preview::GrainPolicy::Apply,
                frame_rate: None,
                expected: Some(ExportSampleFormat {
                    bit_depth: 8,
                    chroma: ChromaLayout::Yuv420,
                }),
                format: ExportFormat::Benchmark {
                    path: path("run.json"),
                    settings: BenchmarkSettings {
                        profile: None,
                        threads: 1,
                        sink: BenchmarkSink::Null,
                        repetitions: 3,
                    },
                },
            },
            bytes: 512,
            outputs: 1,
            result: BenchmarkResult {
                stats,
                report_sha256: Some(digest.clone()),
            },
            visit: None,
        },
        data: Box::new(Measurement {
            digest,
            samples: "b".repeat(64),
            runs: vec![13, 15, 22],
            profile: None,
            host: Host {
                cpu: Some("CPU A".into()),
                os: "linux".into(),
                arch: "aarch64".into(),
                available_threads: Some(8),
                backend: "neon".into(),
            },
            build: Build {
                studio: "1".into(),
                commit: None,
                engine_sha256: Some("a".repeat(64)),
                codec: "b".repeat(40),
                compiler: "rustc".into(),
                target: "aarch64-unknown-linux-gnu".into(),
                profile: "release".into(),
                engine_opt_level: "3".into(),
            },
        }),
    }
}

#[test]
fn matching_source_and_output_do_not_override_changed_policy() {
    use studio_domain::preview::GrainPolicy;
    let baseline = record(1);
    assert_eq!(compatible(&baseline, &record(2)), Ok(()));
    let changes: [fn(&mut Record); 8] = [
        |r| r.data.host.cpu = Some("CPU B".into()),
        |r| r.data.host.cpu = None,
        |r| r.data.host.backend = "scalar".into(),
        |r| r.data.build.engine_sha256 = None,
        |r| r.data.samples = "c".repeat(64),
        |r| r.job.request.grain = GrainPolicy::Skip,
        |r| {
            if let ExportFormat::Benchmark { settings, .. } = &mut r.job.request.format {
                settings.threads = 4;
            }
        },
        |r| {
            if let ExportFormat::Benchmark { settings, .. } = &mut r.job.request.format {
                settings.sink = BenchmarkSink::Sha256;
            }
        },
    ];
    for change in changes {
        let mut other = record(2);
        change(&mut other);
        assert!(compatible(&baseline, &other).is_err());
    }
}
