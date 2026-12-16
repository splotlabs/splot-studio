// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::path::Path;
use std::time::Instant;

use studio_domain::compare::metrics::{
    STRUCTURAL_METRICS_SCHEMA, StructuralScore, StructuralScores,
};
use studio_domain::job::{
    ChromaLayout, Failure, FailureCode, JobReport, SourceFingerprint, WirePath,
};
use studio_domain::options::{OptionRequest, OptionValue};
use studio_domain::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

use super::*;
use crate::queue::{Attempt, Interruption, ItemState, PartialFate};

const SOURCE: &str = "/media/clip.y4m";

thread_local! {
    /// The folder of the media of the experiments that a test makes.
    static ROOT: std::cell::RefCell<std::path::PathBuf> = std::cell::RefCell::new("/media".into());
}

fn media(name: &str) -> WirePath {
    WirePath::from_path(&ROOT.with(|root| root.borrow().join(name)))
}

fn source() -> SourceRef {
    SourceRef {
        path: media("clip.y4m"),
        fingerprint: SourceFingerprint {
            len: 1000,
            modified: Some((1_800_000_000, 0)),
        },
        video_stream: 0,
    }
}

fn codec() -> OptionsIdentity {
    OptionsIdentity {
        schema: 1,
        codec_revision: "658ace72".into(),
    }
}

fn job(crf: u8, preset: u8) -> JobSpec {
    let source = source();
    JobSpec {
        purpose: JobPurpose::Encode,
        source: source.path,
        fingerprint: source.fingerprint,
        video_stream: 0,
        omissions_acknowledged: false,
        destination: media(&format!("clip-crf{crf}-p{preset}.ivf")),
        settings: OptionRequest {
            base: EncoderSettings {
                output: OutputKind::Ivf,
                crf: Crf::new(crf).unwrap_or_else(|e| unreachable!("{e}")),
                preset: SpeedPreset::new(preset).unwrap_or_else(|e| unreachable!("{e}")),
            },
            values: std::collections::BTreeMap::new(),
        },
        identity: Some(codec()),
        pass_artifact: None,
        pass_digest: None,
        trace: None,
    }
}

fn report(job: &JobSpec, bytes: u64) -> JobReport {
    JobReport {
        destination: job.destination.clone(),
        pass_digest: None,
        frames: 4,
        bytes,
        published: None,
        checks: Vec::new(),
        disclosures: Vec::new(),
        trace: None,
        timing: Some(JobTiming {
            source_us: 1,
            encoder_us: 2,
            verifying_us: 3,
            trace_us: 0,
        }),
    }
}

/// An item of `job` whose attempt ended as `ending`, or that waits.
fn item(id: ItemId, job: &JobSpec, ending: Option<Ending>) -> Item {
    let mut item = Item::new(id, SOURCE.into(), "/media/out.ivf".into());
    item.source = source().path.to_path_buf().unwrap_or_default();
    item.state = if ending.is_some() {
        ItemState::Completed
    } else {
        ItemState::Waiting
    };
    item.attempt = ending.map(|ending| Attempt {
        job: job.clone(),
        policy: Vec::new(),
        request: 0,
        activity: None,
        partial: None,
        trace_partial: None,
        ending: Some(ending),
        unrecorded: None,
        unsaved: None,
    });
    item
}

fn experiment(trials: &[(u8, u8)]) -> Experiment {
    Experiment {
        source: source(),
        frame_rate: None,
        format: PictureFormat {
            width: 64,
            height: 64,
            bit_depth: 10,
            chroma: ChromaLayout::Yuv420,
        },
        codec: codec(),
        structural: None,
        vmaf: None,
        estimate: None,
        trials: trials
            .iter()
            .zip(1..)
            .map(|(&(crf, preset), id)| Trial {
                crf,
                preset,
                item: Some(id),
                job: job(crf, preset),
                outcome: None,
                metrics: None,
                lowest: None,
                unmeasured: None,
            })
            .collect(),
    }
}

/// A complete measurement of four pairs of `trial` with an error of `sse`
/// in the luma plane.
fn measured(trial: &Trial, sse: u128) -> SavedMetrics {
    let output = trial.job.destination.to_path_buf().unwrap_or_default();
    let input = source().path.to_path_buf().unwrap_or_default();
    let mut saved = crate::metrics::tests::saved(&input, &output);
    saved.request.identity.a.input =
        studio_domain::compare::DescribeInput::Source { source: source() };
    saved.request.identity.a.fingerprint = source().fingerprint;
    let coverage = &mut saved.request.coverage;
    (coverage.rows, coverage.pairs, coverage.only_a) = (4, 4, 0);
    saved.request.runs[0].a = 0;
    saved.sse = [sse, 0, 0];
    saved
}

/// The experiment with each trial completed with output size `bytes` and
/// measured with error `sse`.
fn completed(sizes: &[(u64, u128)]) -> Experiment {
    let pairs: Vec<(u8, u8)> = (20..).zip(sizes).map(|(crf, _)| (crf, 10)).collect();
    let mut experiment = experiment(&pairs);
    let items: Vec<Item> = experiment
        .trials
        .iter()
        .zip(sizes)
        .map(|(trial, &(bytes, _))| {
            let ending = Ending::Completed(report(&trial.job, bytes));
            item(trial.item.unwrap_or_default(), &trial.job, Some(ending))
        })
        .collect();
    assert!(experiment.follow(&items, Instant::now()));
    for (trial, &(_, sse)) in experiment.trials.iter_mut().zip(sizes) {
        trial.metrics = Some(measured(trial, sse));
    }
    experiment
}

/// A completed experiment of two measured trials of `clip.y4m` in `root`.
pub(crate) fn sample(root: &Path) -> Experiment {
    ROOT.with(|cell| *cell.borrow_mut() = root.to_path_buf());
    let experiment = completed(&[(900, 10), (300, 400)]);
    ROOT.with(|cell| *cell.borrow_mut() = "/media".into());
    experiment
}

/// Two four-point series with the errors from the domain trial fixtures.
pub(crate) fn curves(root: &Path, test_bytes: u64) -> Experiment {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::job::PublishedFile;
    use studio_domain::options::OPTIONS_SCHEMA_VERSION;
    ROOT.with(|cell| *cell.borrow_mut() = root.to_path_buf());
    let pairs: Vec<_> = [10, 9]
        .into_iter()
        .flat_map(|preset| [22, 30, 38, 46].map(|crf| (crf, preset)))
        .collect();
    let mut e = experiment(&pairs);
    e.frame_rate = Some(Rational { num: 25, den: 1 });
    e.codec = OptionsIdentity {
        schema: OPTIONS_SCHEMA_VERSION,
        codec_revision: "ab".repeat(20),
    };
    for (i, t) in e.trials.iter_mut().enumerate() {
        t.job.identity = Some(e.codec.clone());
        let bytes = if i < 4 { 1000 } else { test_bytes } << (3 - i % 4);
        let mut report = report(&t.job, bytes);
        let file = PublishedFile {
            fingerprint: SourceFingerprint {
                len: bytes,
                modified: None,
            },
            file_id: None,
            digest: SourceDigest {
                bytes,
                sha256: format!("{i:064x}"),
            },
        };
        report.published = Some(Box::new(file.clone()));
        let ending = Ending::Completed(report);
        let job = item(t.item.unwrap_or_default(), &t.job, Some(ending.clone()));
        t.outcome = Some(outcome_of(&job, &ending, Instant::now()));
        let mut m = measured(t, 24576 * (8 << (i % 4)));
        let id = &mut m.request.identity;
        id.basis = AlignmentBasis::Provenance;
        id.codec_revision = e.codec.codec_revision.clone();
        id.a.digest = Some(SourceDigest {
            bytes: e.source.fingerprint.len,
            sha256: "ef".repeat(32),
        });
        id.b.fingerprint = file.fingerprint;
        id.b.digest = Some(file.digest);
        t.metrics = Some(m);
    }
    ROOT.with(|cell| *cell.borrow_mut() = "/media".into());
    assert_eq!(e.validate(), Ok(()));
    e
}

/// A completed experiment that measures SSIM for each trial.
pub(crate) fn ssim_sample(root: &Path) -> Experiment {
    let mut experiment = sample(root);
    experiment.structural = Some(StructuralMetric::SsimWang2004Gaussian11V1);
    for trial in &mut experiment.trials {
        trial.metrics = trial.metrics.take().map(crate::metrics::tests::with_ssim);
    }
    experiment
}

#[test]
fn legacy_experiments_open_without_inventing_a_clock() -> Result<(), Box<dyn std::error::Error>> {
    let original = experiment(&[(20, 10)]);
    let data = serde_json::to_value(&original)?;
    assert!(data.get("frame_rate").is_none());
    let mut legacy: Experiment = serde_json::from_value(data)?;
    legacy.validate()?;
    assert_eq!(legacy, original);
    assert_eq!(legacy.rd_points(10), Err(rd::Refusal::Timing));
    for (num, den) in [(0, 1), (1, 0)] {
        legacy.frame_rate = Some(Rational { num, den });
        assert!(legacy.validate().is_err());
    }
    Ok(())
}

#[test]
fn a_matrix_is_whole_numbers_in_range_sorted_once_each_and_bounded() {
    let crf = |text| parse_values(text, "rate factor", 1..=63, MAX_CRF_VALUES);
    assert_eq!(crf("40, 24 32,24"), Ok(vec![24, 32, 40]));
    assert!(crf("").is_err_and(|e| e.contains("at least one")));
    assert!(crf("1 2 3 4 5").is_err_and(|e| e.contains("at most 4")));
    for bad in ["0", "64", "-1", "2.5", "x"] {
        assert!(crf(bad).is_err_and(|e| e.contains("from 1 to 63")), "{bad}");
    }
    // A long word is not repeated whole.
    let long = "9".repeat(100);
    assert!(crf(&long).is_err_and(|e| e.len() < 80));
}

#[test]
fn the_estimate_is_the_uncompressed_pictures_and_the_trace_file_of_each_trial() {
    let format = |bit_depth| PictureFormat {
        width: 64,
        height: 36,
        bit_depth,
        chroma: ChromaLayout::Yuv420,
    };
    // 64 x 36 luma and two 32 x 18 chroma planes.
    let picture = 64 * 36 + 2 * 32 * 18;
    let mut jobs = vec![job(24, 10), job(32, 10), job(40, 10)];
    assert_eq!(
        estimate(&format(8), Some(24), &jobs),
        Some(picture * 24 * 3)
    );
    assert_eq!(
        estimate(&format(10), Some(24), &jobs),
        Some(2 * picture * 24 * 3)
    );
    assert_eq!(estimate(&format(8), None, &jobs), None);
    // A traced trial also publishes its trace file, bounded by its request.
    let request = studio_domain::trace::TraceRequest {
        max_events: 2000,
        ..studio_domain::trace::TraceRequest::default()
    };
    jobs[1].trace = Some(Box::new(request));
    assert_eq!(
        estimate(&format(8), Some(24), &jobs),
        Some(picture * 24 * 3 + request.max_sidecar_bytes())
    );
}

#[test]
fn outcomes_follow_the_jobs_once_and_completed_results_keep_their_timing() {
    let mut experiment = experiment(&[(24, 10), (32, 10), (40, 10), (48, 10)]);
    let jobs: Vec<JobSpec> = experiment.trials.iter().map(|t| t.job.clone()).collect();
    let failure = Failure {
        code: FailureCode::Output,
        message: "No space left on the disk.".into(),
    };
    let items = vec![
        item(1, &jobs[0], Some(Ending::Completed(report(&jobs[0], 500)))),
        item(2, &jobs[1], Some(Ending::Failed(failure))),
        item(3, &jobs[2], None),
        // Item 4 left the list.
    ];
    assert!(experiment.follow(&items, Instant::now()));
    let [one, two, three, four] = &experiment.trials[..] else {
        unreachable!();
    };
    assert!(matches!(
        &one.outcome,
        Some(TrialOutcome::Completed { timing: Some(t), wall_us: None, .. }) if t.encoder_us == 2
    ));
    assert_eq!(one.bytes(), Some(500));
    assert!(
        matches!(&two.outcome, Some(TrialOutcome::Failed { message }) if message.contains("space"))
    );
    assert_eq!(three.outcome, None);
    assert!(matches!(four.outcome, Some(TrialOutcome::NotRun { .. })));
    assert_eq!(experiment.pending(), [3]);
    assert!(!experiment.ended());

    // A later ending of the same item is not part of the experiment.
    let before = experiment.clone();
    let retried = vec![
        item(2, &jobs[1], Some(Ending::Completed(report(&jobs[1], 9)))),
        item(3, &jobs[2], None),
    ];
    assert!(!experiment.follow(&retried, Instant::now()));
    assert_eq!(experiment, before);

    // Interrupted at a restart. The completed trial is measured first.
    let interrupted = Ending::Interrupted(Interruption {
        publishing: false,
        cause: crate::queue::Cause::AppStopped,
        destination_present: false,
        partial: PartialFate::None,
        trace_partial: PartialFate::None,
    });
    assert!(experiment.follow(&[item(3, &jobs[2], Some(interrupted))], Instant::now()));
    assert_eq!(
        experiment.trials[2].outcome,
        Some(TrialOutcome::Interrupted)
    );
    assert!(experiment.ended());
    assert_eq!(experiment.next_to_measure(), Some(0));
}

#[test]
fn a_stop_ends_the_waiting_trials_and_keeps_the_completed_ones() {
    let mut experiment = experiment(&[(24, 10), (32, 10), (40, 10)]);
    let jobs: Vec<JobSpec> = experiment.trials.iter().map(|t| t.job.clone()).collect();
    let done = item(1, &jobs[0], Some(Ending::Completed(report(&jobs[0], 500))));
    let running = item(2, &jobs[1], None);
    let waiting = item(3, &jobs[2], None);
    experiment.follow(&[done, running, waiting], Instant::now());
    let before = experiment.trials[0].clone();
    assert_eq!(experiment.stop(&[3]), [3]);
    assert_eq!(experiment.trials[0].outcome, before.outcome);
    assert!(experiment.trials[0].unmeasured.is_some());
    assert_eq!(experiment.trials[1].outcome, None);
    assert!(matches!(
        experiment.trials[2].outcome,
        Some(TrialOutcome::NotRun { .. })
    ));
    assert_eq!(experiment.next_to_measure(), None);
}

fn order(experiment: &Experiment, sort: Sort) -> Vec<usize> {
    let rows = experiment.rows(sort);
    assert!(rows.iter().all(|r| r.rank.is_ok()), "{rows:?}");
    rows.iter().map(|r| r.index).collect()
}

#[test]
fn only_complete_comparable_measurements_are_ranked_and_sorted() {
    // Trial 1 is the largest, trial 2 the smallest with the lowest PSNR.
    let mut experiment = completed(&[(900, 10), (300, 400), (600, 40), (700, 20)]);
    assert_eq!(order(&experiment, Sort::Trial), [0, 1, 2, 3]);
    assert_eq!(order(&experiment, Sort::Size), [1, 2, 3, 0]);
    assert_eq!(order(&experiment, Sort::Quality), [0, 3, 2, 1]);

    // A partial measurement, another policy and a failed trial are not
    // ranked, and they say why. They stay in trial order after the others.
    if let Some(m) = &mut experiment.trials[1].metrics {
        m.end = MetricEnd::Cancelled;
        m.measured = 2;
    }
    if let Some(m) = &mut experiment.trials[2].metrics {
        m.request.identity.grain = GrainPolicy::Apply;
    }
    experiment.trials[3].outcome = Some(TrialOutcome::Failed {
        message: "x".into(),
    });
    let rows = experiment.rows(Sort::Size);
    assert_eq!(
        rows.iter().map(|r| r.index).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert!(rows[0].rank.is_ok());
    let why = |at: usize| rows[at].rank.clone().err().unwrap_or_default();
    assert!(why(1).contains("2 of 4 pairs"), "{}", why(1));
    assert!(why(2).contains("not comparable"), "{}", why(2));
    assert!(why(3).contains("did not complete"), "{}", why(3));

    // Another metric version or encoder never ranks.
    let mut other = completed(&[(900, 10), (300, 400)]);
    if let Some(m) = &mut other.trials[0].metrics {
        m.request.schema += 1;
    }
    other.trials[1].job.identity = None;
    assert!(other.rows(Sort::Trial).iter().all(|r| r.rank.is_err()));
}

#[test]
fn the_pair_with_the_largest_error_is_the_lowest_psnr() {
    let request = measured(&experiment(&[(24, 10)]).trials[0], 0).request;
    let rows = [
        MetricRow {
            a: 0,
            b: 0,
            sse: [1, 1, 1],
            structural: None,
            vmaf: None,
        },
        MetricRow {
            a: 1,
            b: 1,
            sse: [0, 9, 0],
            structural: None,
            vmaf: None,
        },
        MetricRow {
            a: 2,
            b: 2,
            sse: [5, 0, 0],
            structural: None,
            vmaf: None,
        },
    ];
    assert_eq!(
        lowest(&rows, &request),
        Some(Position {
            a: Some(1),
            b: Some(1)
        })
    );
    assert_eq!(lowest(&[], &request), None);
}

fn structural_scores(
    metric: StructuralMetric,
    format: &PictureFormat,
    score: f64,
) -> StructuralScores {
    let plane = StructuralScore::try_from(score).ok();
    StructuralScores::from_planes(metric, [plane; 3], format).unwrap_or_else(|| unreachable!())
}

#[test]
fn structural_rankings_keep_different_policies_and_coverage_out_of_the_series() {
    let ssim = StructuralMetric::SsimWang2004Gaussian11V1;
    let ms_ssim = StructuralMetric::MsSsimWang2003Gaussian11V1;
    let mut experiment = completed(&[(900, 0), (700, 45), (500, 60), (300, 10), (200, 8)]);
    experiment.structural = Some(ssim);
    experiment.format.width = 352;
    experiment.format.height = 352;
    let domain = SampleDomain {
        width: 352,
        height: 352,
        bit_depth: 10,
        chroma: ChromaLayout::Yuv420,
        primaries: None,
        transfer: None,
        matrix: None,
        full_range: None,
        chroma_position: None,
        film_grain: false,
    };
    for (trial, (metric, score)) in experiment.trials.iter_mut().zip([
        (ssim, 0.5),
        (ssim, 0.75),
        (ms_ssim, 1.0),
        (ssim, 1.0),
        (ssim, 1.0),
    ]) {
        let metrics = trial.metrics.as_mut().unwrap_or_else(|| unreachable!());
        metrics.request.schema = STRUCTURAL_METRICS_SCHEMA;
        metrics.request.structural = Some(metric);
        metrics.request.format = experiment.format;
        metrics.request.native_domains = Some([domain; 2]);
        metrics.structural = Some(structural_scores(metric, &experiment.format, score));
    }
    let partial = experiment.trials[3]
        .metrics
        .as_mut()
        .unwrap_or_else(|| unreachable!());
    partial.measured = 2;
    partial.end = MetricEnd::Cancelled;
    // Both results say Complete, but their denominators differ.
    let short = experiment.trials[4]
        .metrics
        .as_mut()
        .unwrap_or_else(|| unreachable!());
    short.request.runs[0].count = 3;
    short.request.coverage.rows = 3;
    short.request.coverage.pairs = 3;
    short.measured = 3;

    assert_eq!(experiment.validate(), Ok(()));
    let rows = experiment.rows(Sort::Quality);
    assert_eq!(
        rows.iter().map(|row| row.index).collect::<Vec<_>>(),
        [1, 0, 2, 3, 4]
    );
    assert_eq!(rows[0].rank.as_ref().ok().map(|r| r.quality), Some(0.75));
    let why = |at: usize| rows[at].rank.as_ref().err().map_or("", String::as_str);
    assert!(why(2).contains("metric policy"), "{}", why(2));
    assert!(why(3).contains("2 of 4 pairs"), "{}", why(3));
    assert!(why(4).contains("every picture"), "{}", why(4));

    let json = serde_json::to_string(&experiment).unwrap_or_default();
    assert!(json.contains(ssim.id()));
    assert!(json.contains(ms_ssim.id()));
    assert_eq!(
        serde_json::from_str::<Experiment>(&json).ok(),
        Some(experiment)
    );
}

#[test]
fn structural_worst_pair_uses_its_score_with_actual_output_ordinals() {
    let ssim = StructuralMetric::SsimWang2004Gaussian11V1;
    let mut request = measured(&experiment(&[(24, 10)]).trials[0], 0).request;
    let row = |a, b, error, score| MetricRow {
        a,
        b,
        sse: [error, 0, 0],
        structural: Some(structural_scores(ssim, &request.format, score)),
        vmaf: None,
    };
    let rows = [row(3, 7, 45, 0.75), row(4, 8, 1, -0.5), row(5, 9, 0, 1.0)];
    assert_eq!(
        lowest(&rows, &request),
        Some(Position {
            a: Some(3),
            b: Some(7)
        })
    );
    request.structural = Some(ssim);
    assert_eq!(
        lowest(&rows, &request),
        Some(Position {
            a: Some(4),
            b: Some(8)
        })
    );
}

#[test]
fn an_experiment_from_a_file_must_be_a_matrix_of_trials_of_its_source() {
    let good = completed(&[(900, 10), (300, 400)]);
    assert_eq!(good.validate(), Ok(()));
    let refused = |edit: &dyn Fn(&mut Experiment)| {
        let mut experiment = good.clone();
        edit(&mut experiment);
        experiment.validate().is_err()
    };
    assert!(refused(&|e| e.trials.clear()));
    assert!(refused(&|e| {
        let trial = e.trials[0].clone();
        e.trials = vec![trial; MAX_TRIALS + 1];
    }));
    assert!(refused(&|e| e.trials[0].crf = 63));
    assert!(refused(&|e| {
        e.trials[0].job.source = WirePath::Utf8("/other.y4m".into());
    }));
    assert!(refused(&|e| e.trials[0].job.purpose = JobPurpose::FirstPass));
    assert!(refused(&|e| e.format.bit_depth = 12));
    assert!(refused(&|e| {
        if let Some(TrialOutcome::Completed { result, .. }) = &mut e.trials[0].outcome {
            result.path = WirePath::Utf8("/media/elsewhere.ivf".into());
        }
    }));
    assert!(refused(&|e| {
        e.trials[1].unmeasured = Some("x".repeat(MAX_MESSAGE + 1));
    }));
    assert!(refused(&|e| e.trials[1].outcome = None));
    // A measurement of another file, and a pair that names no picture.
    assert!(refused(&|e| {
        let other = e.trials[0].metrics.clone();
        e.trials[1].metrics = other;
    }));
    assert!(refused(&|e| {
        e.trials[0].lowest = Some(Position { a: None, b: None });
    }));
    assert!(refused(&|e| {
        e.trials[0].lowest = Some(Position {
            a: Some(1),
            b: Some(2),
        });
    }));
    // A matrix: each trial once, and no other setting changes between trials.
    let why = |edit: &dyn Fn(&mut Experiment)| {
        let mut experiment = good.clone();
        edit(&mut experiment);
        experiment.validate().err().unwrap_or_default()
    };
    assert!(
        why(&|e| e.trials[1] = e.trials[0].clone()).contains("same rate factor"),
        "a trial twice"
    );
    assert!(
        why(&|e| {
            let job = &mut e.trials[1].job;
            job.settings
                .values
                .insert("film_grain".into(), OptionValue::Integer(4));
        })
        .contains("differ in a setting")
    );
    assert!(
        why(&|e| e.trials[1].job.settings.base.output = OutputKind::Av2AnnexB).contains("differ")
    );
    // A result names the settings and the codec of its own trial.
    let result = |edit: fn(&mut EncodeProvenance)| {
        why(&|e| {
            if let Some(TrialOutcome::Completed { result, .. }) = &mut e.trials[0].outcome
                && let Some(job) = result.encode.as_deref_mut()
            {
                edit(job);
            }
        })
    };
    assert!(
        result(|job| job.requested.base.crf = Crf::new(50).unwrap_or_else(|e| unreachable!("{e}")))
            .contains("other settings than its trial")
    );
    assert!(result(|job| job.codec = None).contains("other settings than its trial"));
    // The serde form round-trips.
    let text = serde_json::to_string(&good).unwrap_or_default();
    assert!(!text.contains("\"structural\""));
    let back: Result<Experiment, _> = serde_json::from_str(&text);
    assert_eq!(back.ok(), Some(good));
    // An unknown field is refused.
    let extra = text.replacen("\"codec\"", "\"extra\":1,\"codec\"", 1);
    assert!(serde_json::from_str::<Experiment>(&extra).is_err());
}

#[test]
fn vmaf_experiment_ranks_only_comparable_verified_trials() {
    use studio_domain::compare::metrics::{
        VMAF_METRICS_SCHEMA, VmafBuildIdentity, VmafModel, VmafPooledScores, VmafRequest,
        VmafRuntimeIdentity, VmafScore,
    };

    let score = |v: f64| VmafScore::try_from(v).unwrap_or_else(|e| unreachable!("{e}"));
    let pooled = |mean: f64| VmafPooledScores {
        min: score(mean - 1.0),
        max: score(mean + 1.0),
        mean: score(mean),
        harmonic_mean: score(mean - 0.1),
    };
    let runtime = |model: VmafModel, threads: u32| VmafRuntimeIdentity {
        build: VmafBuildIdentity {
            source_tag: "v3.2.1".into(),
            source_archive_sha256: "a".repeat(64),
            library_sha256: "b".repeat(64),
            library_version: "3.2.0".into(),
        },
        model,
        model_sha256: model.sha256().into(),
        cpumask: 0,
        threads,
    };

    let mut exp = completed(&[(900, 10), (300, 400)]);
    let req = VmafRequest::new(VmafModel::VmafV061);
    exp.vmaf = Some(req);
    let domain = SampleDomain {
        width: 64,
        height: 64,
        bit_depth: 10,
        chroma: ChromaLayout::Yuv420,
        full_range: Some(false),
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        chroma_position: None,
        film_grain: false,
    };
    for (trial, mean) in exp.trials.iter_mut().zip([88.5, 94.25]) {
        let m = trial.metrics.as_mut().unwrap_or_else(|| unreachable!());
        m.request.schema = VMAF_METRICS_SCHEMA;
        m.request.vmaf = Some(req);
        m.request.native_domains = Some([domain, domain]);
        m.vmaf = Some(pooled(mean));
        m.vmaf_runtime = Some(runtime(VmafModel::VmafV061, 1));
    }
    assert_eq!(exp.validate(), Ok(()));

    // Higher VMAF mean ranks first under Sort::Quality.
    let rows = exp.rows(Sort::Quality);
    assert_eq!(rows[0].index, 1);
    assert_eq!(rows[1].index, 0);
    assert!(rows[0].rank.is_ok() && rows[1].rank.is_ok());

    // Different verified runtime library hash makes trial 1 incomparable with trial 0.
    let mut mixed_runtime = exp.clone();
    mixed_runtime.trials[1]
        .metrics
        .as_mut()
        .unwrap_or_else(|| unreachable!())
        .vmaf_runtime
        .as_mut()
        .unwrap_or_else(|| unreachable!())
        .build
        .library_sha256 = "c".repeat(64);
    let rows = mixed_runtime.rows(Sort::Quality);
    assert!(rows[0].rank.is_ok());
    assert!(rows[1].rank.is_err());

    // Different model policy is refused for ranking.
    let mut mixed_model = exp.clone();
    let neg_req = VmafRequest::new(VmafModel::VmafV061Neg);
    let m1 = mixed_model.trials[1]
        .metrics
        .as_mut()
        .unwrap_or_else(|| unreachable!());
    m1.request.vmaf = Some(neg_req);
    m1.vmaf_runtime = Some(runtime(VmafModel::VmafV061Neg, 1));
    let rows = mixed_model.rows(Sort::Quality);
    assert!(rows[0].rank.is_ok());
    assert!(rows[1].rank.is_err());

    // Setting both structural and VMAF is rejected by validation.
    let mut both = exp;
    both.structural = Some(StructuralMetric::SsimWang2004Gaussian11V1);
    assert!(both.validate().is_err());
}

#[test]
fn a_trial_keeps_the_name_that_the_destination_check_chose() {
    let mut experiment = experiment(&[(24, 10)]);
    let mut job = experiment.trials[0].job.clone();
    job.destination = media("clip (2).ivf");
    let mut waiting = item(1, &job, None);
    waiting.submitted = Some(crate::queue::Submission {
        job: job.clone(),
        policy: Vec::new(),
    });
    assert!(experiment.follow(&[waiting], Instant::now()));
    assert_eq!(experiment.trials[0].job.destination, job.destination);
    assert_eq!(experiment.trials[0].outcome, None);
    let done = item(1, &job, Some(Ending::Completed(report(&job, 500))));
    assert!(experiment.follow(&[done], Instant::now()));
    assert_eq!(experiment.trials[0].job.destination, job.destination);
    assert!(experiment.validate().is_ok(), "{:?}", experiment.validate());
}
