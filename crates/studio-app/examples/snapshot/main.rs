// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Renders the real window once and writes a renderer snapshot as PNG or PPM.
//!
//! ```text
//! cargo build --locked -p studio-engine && cargo run --locked -p studio-app --example snapshot -- --generate-candidates OUT_DIR
//! cargo run -p studio-app --example snapshot -- --headless OUT.png light|dark [about] [advanced] [jobs|jobs-pages] [updates] [validation-setup] [investigation] [investigation-result|report-preview] [experiment|curves] [decisions|trace-pair] [compact|narrow|hd|full-hd|large|tall] [long] [SCENARIO]
//! cargo run -p studio-app --example snapshot -- OUT.png light|dark [about] [advanced] [jobs|jobs-pages] [updates] [validation-setup] [investigation] [investigation-result|report-preview] [experiment|curves] [decisions|trace-pair] [compact|narrow|hd|full-hd|large|tall] [long] [SCENARIO]
//! ```
//!
//! This is Slint's own `Window::take_snapshot`, not an OS screenshot: no
//! window decorations and no compositor. No engine runs: each SCENARIO drives
//! the app's real `AppState` with the intents and engine events listed below
//! and draws it with `studio_app::render`. Advanced's engine line says so.
//!
//! Scenarios: `empty` (default), `engine-missing`, `probing`, `probed`, `unreadable`, `too-large`,
//! `running` (known frame count), `running-unknown`, `cancelling`,
//! `completed`, `change-settings` (Change Settings chosen after it), `cancelled`,
//! `failed`, `lost`; for ordinary files read with
//! `FFmpeg`: `ordinary` (audio, subtitles, chapters, two video tracks and cover
//! art), `confirm` (the video-only confirmation), `checking` (started, no
//! frame yet), `unsupported` (refused when opened), `unsupported-job`
//! (refused at Start), `changed` (the file changed before Start),
//! `tool-missing` (no `FFmpeg` in this build) and `tool-missing-file` (an MP4
//! opened without one). Several files: `list` (done, failed, converting,
//! waiting, refused; `list-advanced` selects the failed row), `running-list`
//! (the second of five converting), `summary` (a finished run; `summary-row`
//! selects its first file),
//! `batch-confirm` (the confirmation for seven files), `save-failed` (the
//! journal cannot be written), `many` (eight rows, the list scrolls) and
//! `restored` (the list after the app stopped mid-job). `already-open` is the
//! window a second instance shows. `gallery` and `gallery-dialog` render the
//! developer-only component gallery (`examples/gallery/gallery.slint`) with
//! deterministic frozen motion. The `analyze-*` scenarios show the Analyze
//! workspace with the real inspect engine; see `analyze.rs`. `jobs` opens
//! the Jobs list over any scenario; `analyze-jobs` lists the reads of
//! `analyze.rs` with the conversion of `running`.
//!
//! The picture area is drawn by the app's real `Preview`, its requests
//! answered with painted test pictures (a landscape, coarser on the result
//! side) instead of engine pictures; a converting file shows a live
//! picture. `preview-loading` leaves them unanswered; `preview-live`
//! (converting, as `running`),
//! `preview-compare` (held on a result), `preview-native` (actual pixels),
//! `preview-unavailable` (the output file is gone) and `preview-untimed` (no
//! frame timing) show its other states.

mod analyze;
mod compare;
mod headless;
mod png_codec;

#[allow(missing_docs, clippy::all, clippy::pedantic)]
mod gallery_ui {
    slint::slint! {
        #[edition = "1.19"]
        #[style = "native"]
        export { GalleryWindow, Palette } from "../gallery/gallery.slint";
    }
}

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use headless::{
    CANONICAL_CASES, ENV_STAGING_DIR, ENV_STAGING_TOKEN, HeadlessRuntime, ManifestCase, PinnedEnv,
    STAGING_OWNER_FILE, ensure_pinned_env_or_reexec, prepare_candidate_staging,
    reject_baseline_dir, validate_inherited_staging, write_image, write_manifest,
};
use png_codec::{RgbImage, sha256_hex, write_png, write_png_exclusive};
use slint::{ComponentHandle, LogicalSize, Model, Rgba8Pixel, SharedPixelBuffer};
use studio_app::activity::Input;
use studio_app::engine::Picture;
use studio_app::journal::{Journal, JournalCause, JournalItem, JournalPartial, JournalState};
use studio_app::preview::{self, Preview};
use studio_app::recovery::{Disk, Kind};
use studio_app::source::ProbeFailure;
use studio_app::state::{AppState, Effect, Intent, Startup};
use studio_app::{
    BookmarkRow, DecisionFact, DecisionRow, DecisionRows, EncoderDecisions, Experiment,
    Investigation, NoticeWindow, Palette, ResultSourceRow, TrialRow,
};
use studio_domain::job::{
    Check, CheckKind, CheckOutcome, ChromaLayout, Disclosure, Failure, FailureCode, JobReport,
    JobSpec, Omissions, Progress, Rational, SourceColor, SourceFacts, SourceFingerprint,
    SourceReader, Stage, VideoTrack, WirePath,
};
use studio_domain::preview::{
    ColorBasis, ColorMatrix, MediaTime, PictureBox, PictureFailure, PictureFrame, PictureHeader,
    PictureOrigin, PictureTarget, PictureView,
};
use studio_domain::protocol::{
    Capabilities, Command, Event, MediaTool, MediaToolOrigin, OptionsIdentity,
};
use studio_domain::settings::OutputKind;

const SOURCE: &str = "/home/user/Videos/park walk.y4m";
const LONG_SOURCE: &str = "/home/user/Videos/2026-11-20 family reunion at the lake house, drone pass over the jetty, take 3 (final).y4m";
const MP4: &str = "/home/user/Videos/harbour at dusk.mp4";

fn facts(frame_count: Option<u64>) -> SourceFacts {
    SourceFacts {
        file: None,
        reader: SourceReader::Y4m,
        fingerprint: SourceFingerprint {
            len: 1_866_247_800,
            modified: Some((1_779_000_000, 0)),
        },
        video_stream: 0,
        video_tracks: Vec::new(),
        omissions: Omissions::default(),
        width: 1920,
        height: 1080,
        frame_rate: Rational {
            num: 30000,
            den: 1001,
        },
        pixel_aspect: Some(Rational { num: 1, den: 1 }),
        color: SourceColor::default(),
        bit_depth: 10,
        chroma: ChromaLayout::Yuv420,
        frame_count,
        disclosures: vec![Disclosure::ColorUnspecified],
    }
}

fn track(stream: u32, codec: &str, width: u32, height: u32, attached_picture: bool) -> VideoTrack {
    VideoTrack {
        stream,
        codec: codec.into(),
        width: Some(width),
        height: Some(height),
        attached_picture,
    }
}

/// An MP4 from a phone editor: two H.264 renditions, cover art, two audio
/// tracks, three subtitle tracks and chapters; frame count unknown.
fn mp4_facts() -> SourceFacts {
    SourceFacts {
        reader: SourceReader::Ffmpeg,
        video_stream: 0,
        video_tracks: vec![
            track(0, "h264", 1920, 1080, false),
            track(1, "h264", 1280, 720, false),
            track(7, "mjpeg", 600, 600, true),
        ],
        omissions: Omissions {
            other_video: 2,
            audio: 2,
            subtitles: 3,
            chapters: 8,
            ..Omissions::default()
        },
        frame_rate: Rational { num: 25, den: 1 },
        bit_depth: 8,
        disclosures: vec![Disclosure::ColorNotCarried, Disclosure::LayoutRepacked],
        ..facts(None)
    }
}

/// What the engine says when it has `FFmpeg`: this machine's, as a
/// development build reports it.
fn capabilities(tool: bool) -> Capabilities {
    Capabilities {
        encode_outputs: OutputKind::ALL.to_vec(),
        media_tool: tool.then(|| MediaTool {
            version: "8.0.1-3ubuntu2".into(),
            origin: MediaToolOrigin::System,
        }),
        analysis_framings: Vec::new(),
        analysis_evidence: None,
        options: None,
        vmaf: None,
    }
}

/// The snapshots' disk: nothing exists, so no name is taken.
struct NoFiles;

impl Disk for NoFiles {
    fn kind(&self, _: &Path) -> Kind {
        Kind::Missing
    }
}

/// A state driven as the session drives it, with probes answered from a
/// table instead of an engine.
struct Driver {
    state: AppState,
    now: Instant,
}

impl Driver {
    fn apply(&mut self, intent: Intent) -> Vec<Effect> {
        self.apply_at(intent, self.now)
    }

    /// Applies `intent` at `at` and answers each destination check at
    /// once; returns the other effects.
    fn apply_at(&mut self, intent: Intent, at: Instant) -> Vec<Effect> {
        let mut effects = self.state.apply(intent, at).effects;
        while let Some(index) = effects
            .iter()
            .position(|e| matches!(e, Effect::CheckDestinations { .. }))
        {
            if let Effect::CheckDestinations { id, check } = effects.remove(index) {
                let answer = Intent::DestinationsChecked {
                    id,
                    result: Ok(check.run(&NoFiles)),
                };
                effects.extend(self.state.apply(answer, at).effects);
            }
        }
        effects
    }

    /// Answers the probes in `effects`, and those that follow, with
    /// `answer`; returns the other effects.
    fn answer(
        &mut self,
        mut effects: Vec<Effect>,
        answer: &dyn Fn(&Path) -> Result<SourceFacts, ProbeFailure>,
        size: u64,
    ) -> Vec<Effect> {
        let mut others = Vec::new();
        loop {
            let mut next = None;
            for effect in effects {
                match effect {
                    Effect::Probe { request } => next = Some(request),
                    other => others.push(other),
                }
            }
            let Some(request) = next else {
                return others;
            };
            // Plausible, different sizes for different files.
            let spread = request.path.as_os_str().len() as u64 % 7;
            self.apply(Intent::SourceSizeRead {
                id: request.id,
                size: Some(size / 7 * (spread + 3) / 4),
            });
            effects = self.apply(Intent::ProbeAnswered {
                id: request.id,
                result: answer(&request.path),
            });
        }
    }

    fn add(
        &mut self,
        paths: &[&str],
        answer: &dyn Fn(&Path) -> Result<SourceFacts, ProbeFailure>,
        size: u64,
    ) -> Vec<Effect> {
        let effects = self.apply(Intent::FilesOpened(
            paths.iter().map(PathBuf::from).collect(),
        ));
        self.answer(effects, answer, size)
    }

    /// The engine also describes its options, as Change Settings needs.
    fn describe_options(&mut self, tool: bool) {
        self.apply(Intent::EngineAnswered(Ok(Capabilities {
            options: Some(OptionsIdentity {
                schema: 1,
                codec_revision: "snapshot".into(),
            }),
            ..capabilities(tool)
        })));
    }

    fn job(&mut self, id: u64, input: Input) -> Vec<Effect> {
        self.apply(Intent::Job { id, input })
    }

    fn started(effects: &[Effect]) -> Option<u64> {
        effects.iter().find_map(|e| match e {
            Effect::Start { id, .. } => Some(*id),
            _ => None,
        })
    }

    /// Publishes and completes job `id` with a verified report.
    fn complete(&mut self, id: u64, destination: &str) -> Vec<Effect> {
        for stage in [Stage::Finalizing, Stage::Verifying, Stage::Publishing] {
            self.job(id, Input::Event(Event::Stage { stage }));
        }
        self.job(
            id,
            Input::Event(Event::Completed {
                report: report(destination),
            }),
        )
    }

    fn progress(&mut self, id: u64, encoded: u64) {
        self.job(
            id,
            Input::Event(Event::Stage {
                stage: Stage::Encoding,
            }),
        );
        self.job(
            id,
            Input::Event(Event::Progress {
                progress: Progress {
                    frames_read: encoded + 14,
                    frames_encoded: encoded,
                    bytes_written: 2_481_337,
                    frames_coded_milli: encoded * 1000,
                },
            }),
        );
    }
}

fn report(destination: &str) -> JobReport {
    JobReport {
        timing: None,
        trace: None,
        pass_digest: None,
        destination: WirePath::Utf8(destination.into()),
        frames: 300,
        bytes: 6_302_118,
        published: None,
        checks: vec![
            Check {
                kind: CheckKind::Structure,
                outcome: CheckOutcome::Passed,
            },
            Check {
                kind: CheckKind::SplotDecode,
                outcome: CheckOutcome::Passed,
            },
        ],
        disclosures: vec![Disclosure::ColorUnspecified],
    }
}

fn ok_y4m(frames: Option<u64>) -> impl Fn(&Path) -> Result<SourceFacts, ProbeFailure> {
    move |_| Ok(facts(frames))
}

/// Answers each file of the list scenarios: `.mp4` as the phone clip,
/// `.hdr.mov` as refused, everything else as the Y4M.
fn list_answer(path: &Path) -> Result<SourceFacts, ProbeFailure> {
    let name = path.to_string_lossy();
    if name.ends_with(".hdr.mov") {
        return Err(ProbeFailure {
            code: Some(FailureCode::UnsupportedSource),
            message: "The video is HDR (PQ transfer). Only SDR video is encoded".into(),
        });
    }
    if name.ends_with(".mp4") {
        Ok(mp4_facts())
    } else {
        Ok(SourceFacts {
            height: if name.contains("drone") { 2160 } else { 1080 },
            width: if name.contains("drone") { 3840 } else { 1920 },
            ..facts(Some(300))
        })
    }
}

const LIST: [&str; 5] = [
    "/home/user/Videos/park walk.y4m",
    "/home/user/Videos/drone over the jetty.y4m",
    "/home/user/Videos/harbour at dusk.mp4",
    "/home/user/Videos/kitchen timelapse.y4m",
    "/home/user/Videos/birthday candles.y4m",
];

/// The list scenarios: several files in one window.
#[allow(clippy::too_many_lines)]
fn list_scenario(name: &str, now: Instant) -> Result<AppState, String> {
    let start = now.checked_sub(Duration::from_secs(83)).unwrap_or(now);
    let mut d = Driver {
        state: AppState::default(),
        now: start,
    };
    d.apply(Intent::EngineAnswered(Ok(capabilities(true))));
    match name {
        "list" | "list-advanced" => {
            // A finished file, a failure, one converting with its run,
            // one waiting and one refused when it was read.
            let files = [
                LIST[0],
                LIST[3],
                LIST[1],
                LIST[4],
                "/home/user/Videos/sunset.hdr.mov",
            ];
            d.add(&files, &list_answer, 1_866_247_800);
            let a = Driver::started(&d.apply(Intent::ConvertRequested)).ok_or("no start")?;
            d.progress(a, 300);
            let b = Driver::started(&d.complete(a, "/home/user/Videos/park walk.ivf"))
                .ok_or("no second start")?;
            d.job(
                b,
                Input::Event(Event::Failed {
                    file: None,
                    failure: Failure {
                        code: FailureCode::Output,
                        message: "Writing the temporary file failed: No space left on device \
                                  (os error 28)"
                            .into(),
                    },
                }),
            );
            let c = d.state.items()[2]
                .attempt()
                .map(|a| a.request)
                .ok_or("no third")?;
            d.now = now;
            d.progress(c, 117);
            if name == "list-advanced" {
                d.apply(Intent::RowSelected(1));
            }
        }
        "running-list" => {
            d.add(&LIST, &list_answer, 1_866_247_800);
            d.apply(Intent::ConvertRequested);
            let a = Driver::started(&d.apply(Intent::OmissionsConfirmed)).ok_or("no start")?;
            d.progress(a, 300);
            let b = Driver::started(&d.complete(a, "/home/user/Videos/park walk.ivf"))
                .ok_or("no second start")?;
            d.now = now;
            d.progress(b, 117);
        }
        "summary" | "summary-row" => {
            d.add(&LIST, &list_answer, 412_733_901);
            d.apply(Intent::ConvertRequested);
            let mut id = Driver::started(&d.apply(Intent::OmissionsConfirmed));
            let mut n = 0;
            while let Some(job) = id {
                let effects = if n == 2 {
                    d.job(
                        job,
                        Input::Event(Event::Failed {
                            file: None,
                            failure: Failure {
                                code: FailureCode::UnsupportedSource,
                                message: "The video has a variable frame rate".into(),
                            },
                        }),
                    )
                } else {
                    let destination = d.state.items()[n].destination().path.display().to_string();
                    d.complete(job, &destination)
                };
                id = Driver::started(&effects);
                n += 1;
            }
            if name == "summary-row" {
                d.describe_options(true);
                d.apply(Intent::RowSelected(0));
            }
        }
        "batch-confirm" => {
            let files = [
                "/home/user/Videos/harbour at dusk.mp4",
                "/home/user/Videos/ferry crossing.mp4",
                "/home/user/Videos/park walk.y4m",
                "/home/user/Videos/market morning.mp4",
                "/home/user/Videos/street band.mp4",
                "/home/user/Videos/tram ride.mp4",
                "/home/user/Videos/rain on the window.mp4",
                "/home/user/Videos/night bus.mp4",
            ];
            d.add(&files, &list_answer, 412_733_901);
            d.apply(Intent::ConvertRequested);
        }
        "save-failed" => {
            d.add(&LIST[..3], &list_answer, 412_733_901);
            d.apply(Intent::JournalSaved(Err(
                "No space left on device (os error 28)".into(),
            )));
        }
        "many" => {
            let files: Vec<String> = (1..=8)
                .map(|n| format!("/home/user/Videos/lecture part {n}.y4m"))
                .collect();
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            d.add(&files, &ok_y4m(Some(300)), 1_866_247_800);
        }
        other => return Err(format!("unknown scenario {other:?}")),
    }
    d.now = now;
    Ok(d.state)
}

/// A queue restored after the app stopped mid-job: the job that was
/// converting is interrupted (its temporary file removed), the rest wait.
fn restored_scenario(now: Instant) -> AppState {
    let item = |id: u64, source: &str, state: JournalState| JournalItem {
        id,
        source: WirePath::Utf8(source.into()),
        size: Some(1_866_247_800),
        video_stream: None,
        facts: Some(facts(Some(300))),
        destination: WirePath::Utf8(source.replace(".y4m", ".ivf")),
        destination_chosen: false,
        acknowledgement: None,
        submitted: None,
        attempt_policy: Vec::new(),
        state,
    };
    let job = |source: &str| JobSpec {
        trace: None,
        source: WirePath::Utf8(source.into()),
        fingerprint: facts(None).fingerprint,
        video_stream: 0,
        omissions_acknowledged: false,
        destination: WirePath::Utf8(source.replace(".y4m", ".ivf")),
        settings: studio_app::state::INITIAL_SETTINGS.into(),
        identity: None,
        purpose: studio_domain::job::JobPurpose::Encode,
        pass_digest: None,
        pass_artifact: None,
    };
    let journal = Journal {
        exports: studio_app::export_jobs::ExportJobs::default(),
        earlier_metrics: Vec::new(),
        staged: Vec::new(),
        workbench: None,
        reduce_motion: None,
        view: studio_app::journal::JournalView::default(),
        version: studio_app::journal::VERSION,
        next_id: 4,
        settings: studio_app::state::INITIAL_SETTINGS.into(),
        items: vec![
            item(
                1,
                LIST[0],
                JournalState::Interrupted {
                    job: job(LIST[0]),
                    publishing: false,
                    cause: JournalCause::AppStopped,
                    destination_present: false,
                    partial: JournalPartial::Removed {
                        path: WirePath::Utf8(
                            "/home/user/Videos/.park walk.ivf.Hq3xZ1.partial".into(),
                        ),
                    },
                    trace_partial: JournalPartial::None,
                },
            ),
            item(2, LIST[3], JournalState::Waiting),
            item(3, LIST[4], JournalState::Waiting),
        ],
    };
    let recovered = studio_app::recovery::recover(journal, &NoFiles);
    let mut state = AppState::new(Startup {
        recovered: Some(recovered),
        problem: None,
        graphics: None,
    });
    state.apply(Intent::EngineAnswered(Ok(capabilities(true))), now);
    state
}

/// Plays `scenario` into a fresh state, as the controller would. `long`
/// uses a long file name, a long failure message and long check details.
#[allow(clippy::too_many_lines)]
fn scenario(name: &str, long: bool, now: Instant) -> Result<AppState, String> {
    if matches!(
        name,
        "list"
            | "list-advanced"
            | "running-list"
            | "summary"
            | "summary-row"
            | "batch-confirm"
            | "save-failed"
            | "many"
    ) {
        return list_scenario(name, now);
    }
    if name == "restored" {
        return Ok(restored_scenario(now));
    }
    let mut d = Driver {
        state: AppState::default(),
        now,
    };
    if name == "engine-missing" {
        d.apply(Intent::EngineAnswered(Err(
            "The encoding engine is missing (/opt/splot-studio/splot-studio-engine). \
             Reinstall Splot Studio."
                .into(),
        )));
        return Ok(d.state);
    }
    let tool = !name.starts_with("tool-missing");
    d.apply(Intent::EngineAnswered(Ok(capabilities(tool))));
    if matches!(name, "empty" | "tool-missing") {
        return Ok(d.state);
    }
    let ordinary = matches!(
        name,
        "ordinary"
            | "confirm"
            | "checking"
            | "unsupported"
            | "unsupported-job"
            | "changed"
            | "tool-missing-file"
    );
    let source = match (ordinary, long) {
        (true, _) => MP4,
        (false, true) => LONG_SOURCE,
        (false, false) => SOURCE,
    };
    let effects = d.apply(Intent::FilesOpened(vec![source.into()]));
    let Some(request) = effects.iter().find_map(|e| match e {
        Effect::Probe { request } => Some(request.clone()),
        _ => None,
    }) else {
        return Err("picking did not probe".into());
    };
    // 300 frames of 1920x1080 10-bit 4:2:0 Y4M, or a phone clip.
    d.apply(Intent::SourceSizeRead {
        id: request.id,
        size: Some(if ordinary { 412_733_901 } else { 1_866_247_800 }),
    });
    let total = if name == "running-unknown" {
        None
    } else {
        Some(300)
    };
    let refused = |code, message: &str| {
        Err(ProbeFailure {
            code: Some(code),
            message: message.to_owned(),
        })
    };
    let result = match name {
        "probing" => return Ok(d.state),
        "unreadable" => refused(
            FailureCode::UnsupportedSource,
            "Unsupported Y4M: interlaced content (Itop) is not encoded by this build.",
        ),
        "too-large" => refused(
            FailureCode::TooLarge,
            "a 4160x2160 job needs about 8226 MiB, over the 8192 MiB budget",
        ),
        "unsupported" => refused(
            FailureCode::UnsupportedSource,
            "The video is HDR (PQ transfer). Only SDR video is encoded",
        ),
        "tool-missing-file" => refused(
            FailureCode::MediaToolMissing,
            "Reading this file needs FFmpeg, and this engine has none.",
        ),
        _ if ordinary => Ok(mp4_facts()),
        _ => Ok(facts(total)),
    };
    d.apply(Intent::ProbeAnswered {
        id: request.id,
        result,
    });
    if matches!(
        name,
        "probed" | "unreadable" | "too-large" | "ordinary" | "unsupported" | "tool-missing-file"
    ) {
        return Ok(d.state);
    }

    // The checking scenario is two seconds in; the others 1:23.
    let ago = if name == "checking" { 2 } else { 83 };
    let start = now.checked_sub(Duration::from_secs(ago)).unwrap_or(now);
    let effects = d.apply_at(Intent::ConvertRequested, start);
    let id = match Driver::started(&effects) {
        Some(id) => id,
        None if d.state.confirmation().is_some() => {
            if name == "confirm" {
                return Ok(d.state);
            }
            Driver::started(&d.apply_at(Intent::OmissionsConfirmed, start))
                .ok_or("confirming did not start")?
        }
        None => return Err("encode did not start".into()),
    };
    if ordinary {
        match name {
            // No stage and no counts yet: the engine is checking timestamps.
            "checking" => {}
            "unsupported-job" => {
                d.job(
                    id,
                    Input::Event(Event::Failed {
                        file: None,
                        failure: Failure {
                            code: FailureCode::UnsupportedSource,
                            message: "The video has a variable frame rate: frame 412 lasts \
                                      1/30 s after frames of 1/25 s"
                                .into(),
                        },
                    }),
                );
            }
            "changed" => {
                let failed = Input::Event(Event::Failed {
                    file: None,
                    failure: Failure {
                        code: FailureCode::SourceChanged,
                        message: "harbour at dusk.mp4 changed since it was read".into(),
                    },
                });
                // The app reads the file again by itself; show it read.
                let effects = d.job(id, failed);
                d.answer(effects, &|_| Ok(mp4_facts()), 412_733_901);
            }
            other => return Err(format!("unknown scenario {other:?}")),
        }
        return Ok(d.state);
    }
    d.progress(id, 117);
    match name {
        "running" | "running-unknown" => {}
        "cancelling" => {
            d.apply(Intent::CancelRequested);
            d.job(id, Input::Event(Event::CancelRequested));
        }
        "completed" | "change-settings" => {
            let destination = source.replace(".y4m", ".ivf");
            d.complete(id, &destination);
            d.describe_options(tool);
            if name == "change-settings" {
                let item = d.state.items()[0].id();
                let effects = d.apply(Intent::ChangeSettings(item));
                d.answer(effects, &ok_y4m(Some(300)), 1_866_247_800);
            }
        }
        "cancelled" => {
            d.apply(Intent::CancelRequested);
            d.job(id, Input::Event(Event::CancelRequested));
            d.job(id, Input::Event(Event::Cancelled));
        }
        "failed" => {
            d.job(
                id,
                Input::Event(Event::Failed {
file: None,
                    failure: Failure {
                        code: FailureCode::Output,
                        message: if long {
                            "Writing the temporary file /home/user/Videos/.park walk.ivf.splot-tmp-4f1c \
                             failed after 2.48 GB: No space left on device (os error 28). The partial \
                             temporary file was removed"
                                .into()
                        } else {
                            "Writing the temporary file failed: No space left on device (os error 28)"
                                .into()
                        },
                    },
                }),
            );
        }
        "lost" => {
            d.job(
                id,
                Input::WorkerEnded {
                    detail: "signal: 9 (SIGKILL)".into(),
                },
            );
        }
        other => return Err(format!("unknown scenario {other:?}")),
    }
    Ok(d.state)
}

fn populate_updates(window: &studio_app::AppWindow, long: bool) {
    window.set_update_available(true);
    window.set_update_check_enabled(false);
    window.set_update_restart_enabled(true);
    window.set_update_defer_enabled(true);
    window.set_automatic_updates(true);
    window.set_update_notes_url(
        "https://github.com/splotlabs/splot-studio/releases/tag/v0.3.0".into(),
    );
    window.set_update_status(
        if long {
            "Studio 0.3.0 is ready to install. Close open dialogs. Finish active work before restarting."
        } else {
            "Studio 0.3.0 is ready to install."
        }
        .into(),
    );
    window.invoke_show_updates();
}

fn populate_validation_setup(window: &studio_app::AppWindow, long: bool) {
    window.set_validation_strict(true);
    window.set_validation_buffer(true);
    window.set_validation_busy(false);
    window.set_validation_context(
        if long {
            "/home/user/Videos/2026-11-20-av2-sequence-headers/external-context-sequence-header-01.obu"
        } else {
            "/home/user/Videos/context.obu"
        }
        .into(),
    );
    window.set_validation_notice(
        if long {
            "Context file must be an Annex B stream under 1 MB. Choose another file or clear the context."
        } else {
            ""
        }
        .into(),
    );
    window.invoke_show_validation_setup();
}

fn populate_investigation(window: &studio_app::AppWindow, cli_result: bool, long: bool) {
    let inv = window.global::<Investigation>();
    inv.set_notes("Checked output #1 chroma residual at block (64, 32).".into());
    inv.set_can_bookmark(true);
    let mut bookmarks = vec![
        BookmarkRow {
            title: "baseline-8bit.ivf · Output #1 · Block (0, 0) 16×16".into(),
            state: "Verified file".into(),
            note: "First coding block in frame 0".into(),
            workspace: "Analyze".into(),
            usable: true,
        },
        BookmarkRow {
            title: if long {
                "2026-11-20-family-reunion-lake-house-drone-pass-take-3.ivf · Output #14 · trailing-bits/missing-one-bit"
            } else {
                "candidate-8bit.ivf · Output #2 · Sample (12, 8)"
            }
            .into(),
            state: if long {
                "File changed since bookmark was saved"
            } else {
                "Verified file"
            }
            .into(),
            note: "Compare delta +4 on Y plane".into(),
            workspace: "Compare".into(),
            usable: !long,
        },
    ];
    if long {
        bookmarks.push(BookmarkRow {
            title: "baseline-8bit.ivf · Output #3 · Sample (12, 8)".into(),
            state: "Verified file".into(),
            note: "Check the bottom edge of this block against the reference before you export the report.".into(),
            workspace: "Analyze".into(),
            usable: true,
        });
        inv.set_bookmark_after(147);
    }
    inv.set_label(format!("Investigation · {}", bookmarks.len()).into());
    inv.set_bookmarks(std::rc::Rc::new(slint::VecModel::from(bookmarks)).into());
    if cli_result {
        inv.set_result_verdict("FAIL — 1 regression above threshold".into());
        inv.set_result_trust("Saved CLI regression report · SHA-256 verified".into());
        inv.set_result_record("baseline-8bit.ivf vs candidate-8bit.ivf".into());
        inv.set_result_detail("All-plane PSNR delta −1.42 dB (threshold −0.50 dB)".into());
        inv.set_result_position("Record 1 of 2".into());
        inv.set_result_previous(false);
        inv.set_result_next(true);
        inv.set_result_summary("2 compared pairs · 8-bit 4:2:0 native planes".into());
        inv.set_result_policy(
            "Native-plane MSE/PSNR before film grain; aggregate over matched outputs.".into(),
        );
        inv.set_result_build("splot-studio-engine 0.2.0 · splot v0.3.0".into());
        let sources = vec![ResultSourceRow {
            label: "Side A · baseline-8bit.ivf".into(),
            identity: "sha256:c5a084eb6abdad5fa89c76d359e55147".into(),
            state: "Missing at recorded path — relink to inspect locally".into(),
            can_relink: true,
        }];
        inv.set_result_sources(std::rc::Rc::new(slint::VecModel::from(sources)).into());
    }
    window.invoke_show_investigation();
}

fn populate_experiment(window: &studio_app::AppWindow) {
    let exp = window.global::<Experiment>();
    exp.set_source("Source: park walk.y4m (1920×1080, 10-bit 4:2:0, 300 frames)".into());
    exp.set_crfs("28, 34, 40".into());
    exp.set_presets("6, 8".into());
    exp.set_metric_choices(
        std::rc::Rc::new(slint::VecModel::from(vec![
            slint::SharedString::from("MSE / PSNR"),
            slint::SharedString::from("SSIM"),
            slint::SharedString::from("MS-SSIM"),
        ]))
        .into(),
    );
    exp.set_metric_choice(0);
    exp.set_quality_name("PSNR".into());
    exp.set_plan(
        std::rc::Rc::new(slint::VecModel::from(vec![slint::SharedString::from(
            "6 trials: CRF 28, 34, 40 × preset 6, 8 · output IVF",
        )]))
        .into(),
    );
    exp.set_space("Output folder free space: 48.2 GB".into());
    exp.set_can_queue(true);
    exp.set_summary("3 of 4 completed trials ranked by all-plane PSNR.".into());
    exp.set_policy_name("Native 10-bit 4:2:0 MSE/PSNR before film grain".into());
    let rows = vec![
        TrialRow {
            index: 0,
            trial: "#1".into(),
            crf: "28".into(),
            preset: "6".into(),
            status: "Done".into(),
            size: "8.42 MB".into(),
            quality: "43.81".into(),
            coverage: "300 / 300".into(),
            timing: "14.2 s".into(),
            rank: "".into(),
            ranked: true,
            label: "Trial 1, CRF 28, preset 6, 43.81 dB".into(),
        },
        TrialRow {
            index: 1,
            trial: "#2".into(),
            crf: "34".into(),
            preset: "6".into(),
            status: "Done".into(),
            size: "5.18 MB".into(),
            quality: "40.94".into(),
            coverage: "300 / 300".into(),
            timing: "11.8 s".into(),
            rank: "".into(),
            ranked: true,
            label: "Trial 2, CRF 34, preset 6, 40.94 dB".into(),
        },
        TrialRow {
            index: 2,
            trial: "#3".into(),
            crf: "40".into(),
            preset: "8".into(),
            status: "Done".into(),
            size: "2.94 MB".into(),
            quality: "37.62".into(),
            coverage: "300 / 300".into(),
            timing: "6.1 s".into(),
            rank: "".into(),
            ranked: true,
            label: "Trial 3, CRF 40, preset 8, 37.62 dB".into(),
        },
        TrialRow {
            index: 3,
            trial: "#4".into(),
            crf: "28".into(),
            preset: "8".into(),
            status: "Cancelled".into(),
            size: "—".into(),
            quality: "—".into(),
            coverage: "112 / 300".into(),
            timing: "3.4 s".into(),
            rank: "Unranked: partial coverage (112 / 300 frames)".into(),
            ranked: false,
            label: "Trial 4, cancelled, not ranked".into(),
        },
    ];
    exp.set_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    exp.set_selected(1);
    exp.set_can_open(true);
    exp.set_can_change_settings(true);
    exp.set_can_trace(true);
    exp.set_can_pair(true);
    exp.set_detail("park walk.crf34.p6.ivf · encode 11.8 s · verify 0.4 s".into());
    exp.set_plot_commands("M 24 132 L 170 72 L 336 28".into());
    exp.set_plot_caption("Size (MB) vs all-plane PSNR (dB) for ranked trials".into());
    exp.set_plot_x(0.47);
    exp.set_plot_y(0.45);
    exp.set_shown(true);
}

fn populate_curves(window: &studio_app::AppWindow) {
    use studio_app::{CurvePlot, CurveRow, Curves};
    populate_experiment(window);
    let panel = window.global::<Curves>();
    let choices = || {
        std::rc::Rc::new(slint::VecModel::from(vec![
            "Preset 9".into(),
            "Reference · Preset 10".into(),
        ]))
        .into()
    };
    panel.set_anchors(choices());
    panel.set_tests(choices());
    panel.set_can_export(true);
    panel.set_anchor_index(1);
    panel.set_test_index(0);
    panel.set_reference("Reference · Preset 10 · 4ef84379cf · AV2 IVF".into());
    panel.set_source("three.y4m · Track 0 · 64 × 36 · 8-bit · 25/1 fps".into());
    panel
        .set_result("BD-rate -20.00% · Test relative to anchor · 30.00–36.00 dB · 3 frames".into());
    panel.set_method("Native PSNR across all samples and frames. Count all file bytes. PCHIP fits log rate to PSNR. The shaded interval must cover at least half of each range. Negative means fewer bits for the test. Method studio-bd-rate-psnr-all-pchip-4-v1.\nAnchor · Preset 10 · 4ef84379cf · AV2 IVF\nTest · Preset 9 · 4ef84379cf · AV2 IVF".into());
    let mut rows = vec![];
    for (anchor, first) in [(true, 100_000), (false, 80_000)] {
        for i in 0_u8..4 {
            let rate: i32 = first << i;
            let quality = 30 + 2 * i;
            let crf = 46 - 8 * i;
            let series = if anchor { "Anchor" } else { "Test" };
            let ratio = if anchor { 1.25_f32 } else { 1.0_f32 };
            rows.push(CurveRow {
                anchor,
                crf: crf.to_string().into(),
                rate: rate.to_string().into(),
                quality: format!("{quality}.00").into(),
                label: format!("{series}, CRF {crf}, {rate} bit/s, {quality} dB").into(),
                x_share: (ratio * 2.0_f32.powi(i32::from(i))).log10(),
                y_share: 1.0 - f32::from(i) / 3.0,
                ..CurveRow::default()
            });
        }
    }
    panel.set_plot(CurvePlot {
        anchor: "M 96.91 1000 L 1000 0".into(),
        test: "M 0 1000 L 903.09 0".into(),
        left: "80000".into(),
        right: "800000".into(),
        bottom: "30.00".into(),
        top: "36.00".into(),
        band_start: 0.0,
        band_end: 1.0,
    });
    panel.set_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    panel.set_selected(6);
    panel.set_can_open(true);
    panel.set_detail(
        "Test · Preset 9 · CRF 30 · three-crf30-p9.ivf · 3 of 3 pairs · 4800 bytes".into(),
    );
    panel.set_active(true);
}

fn populate_decisions(window: &studio_app::AppWindow) {
    let dec = window.global::<EncoderDecisions>();
    dec.set_attached(true);
    dec.set_title("Encoder Decisions — park walk.ivf".into());
    dec.set_status("Attached trace verified against published output SHA-256.".into());
    let list = |total: i32, label: &dyn Fn(i32) -> (String, String)| DecisionRows {
        total,
        selected: 0,
        position: format!("Row 1 of {total}").into(),
        first: 0,
        rows: slint::ModelRc::new(slint::VecModel::from_iter((0..total).map(|at| {
            let (label, detail) = label(at);
            DecisionRow {
                label: label.into(),
                detail: detail.into(),
            }
        }))),
    };
    dec.set_codings(list(2, &|at| {
        (
            format!("Input frame {0} · coding {0} · attempt 0", at + 1),
            format!("Attempt 0 · {} bits", 384_960 - 265_728 * at),
        )
    }));
    dec.set_superblocks(list(120, &|at| {
        (
            format!("64 × 64 at {}, {}", at % 15 * 64, at / 15 * 64),
            format!("qindex {}", 88 + at % 7),
        )
    }));
    dec.set_events(list(48, &|at| {
        let kind = match at % 3 {
            0 => "Partition trial · SPLIT",
            1 => "Mode trial · intra",
            _ => "Committed",
        };
        (
            format!("{kind} · {0} × {0}", 64 >> (at % 4)),
            format!("cost {}", 42_110 + 97 * at),
        )
    }));
    let fact = |label: &str, value: &str, exact: bool| DecisionFact {
        label: label.into(),
        value: value.into(),
        exact,
    };
    dec.set_coding_facts(
        std::rc::Rc::new(slint::VecModel::from(vec![
            fact(
                "Measured bits",
                "384,960 bits: the measured size of this coding",
                true,
            ),
            fact("Most bits allowed", "412,000 bits", true),
        ]))
        .into(),
    );
    dec.set_event_facts(
        std::rc::Rc::new(slint::VecModel::from(vec![
            fact("Node", "(0, 0) 64×64", false),
            fact("Kind", "Partition trial (SPLIT)", false),
            fact("RD cost", "42,110", true),
        ]))
        .into(),
    );
    dec.set_identity(
        std::rc::Rc::new(slint::VecModel::from(vec![
            fact("Output SHA-256", "c5a084eb6abdad5fa89c76d359e55147", true),
            fact(
                "Identity",
                &format!(
                    "Splot 4ef84379cf · {}",
                    studio_app::trace::schema_label(studio_domain::trace::TRACE_SCHEMA_VERSION)
                ),
                true,
            ),
        ]))
        .into(),
    );
    dec.set_can_show_bytes(true);
    dec.set_can_bookmark(true);
    dec.set_explanation("Frame 0, SB (0,0), Partition trial SPLIT, RD cost 42,110.".into());
    dec.set_shown(true);
}

type Viewport = (u16, u16);

fn apply_viewport<T: ComponentHandle>(component: &T, viewport: Option<Viewport>) {
    if let Some((width, height)) = viewport {
        component
            .window()
            .set_size(LogicalSize::new(width.into(), height.into()));
    }
}

fn viewport_dimensions(name: &str, viewport: Option<Viewport>) -> (u32, u32) {
    let (width, height) = viewport.unwrap_or(match name {
        "already-open" | "entropy-saved" => (420, 220),
        "gallery" | "gallery-dialog" => (1180, 1080),
        _ => (1320, 840),
    });
    (width.into(), height.into())
}

fn parse_scenario_flags(
    rest: &[String],
) -> Result<(bool, Option<Viewport>, &str), Box<dyn std::error::Error>> {
    let long = rest.iter().any(|a| a == "long");
    let mut viewport = None;
    let mut name = "empty";
    for arg in rest {
        let size = match arg.as_str() {
            "compact" => (460, 540),
            "narrow" => (760, 600),
            // Representative content areas after desktop and window trim.
            "hd" => (1216, 624),
            "full-hd" => (1856, 984),
            "large" => (1920, 1080),
            "tall" => (1320, 1900),
            "about"
            | "advanced"
            | "jobs"
            | "jobs-pages"
            | "updates"
            | "validation-setup"
            | "investigation"
            | "investigation-result"
            | "report-preview"
            | "experiment"
            | "curves"
            | "decisions"
            | "trace-pair"
            | "trace-jobs"
            | "trace-investigation"
            | "file-drag"
            | "long" => continue,
            _ => {
                name = arg;
                continue;
            }
        };
        if viewport.replace(size).is_some() {
            return Err("Choose one viewport size.".into());
        }
    }
    if name == "analyze-compact" {
        viewport = Some((460, 540));
    }
    Ok((long, viewport, name))
}

fn apply_overlays(window: &studio_app::AppWindow, rest: &[String], long: bool) {
    if rest.iter().any(|a| a == "file-drag") {
        window.set_file_drag_active(true);
    }
    let jobs = rest.iter().any(|a| a == "jobs");
    if rest.iter().any(|a| a == "updates") {
        populate_updates(window, long);
    } else if rest.iter().any(|a| a == "validation-setup") {
        populate_validation_setup(window, long);
    } else if rest.iter().any(|a| a == "jobs-pages") {
        populate_jobs_pages(window);
    } else if rest.iter().any(|a| a == "report-preview") {
        populate_report_preview(window);
    } else if rest.iter().any(|a| a == "trace-jobs") {
        populate_trace_jobs(window);
    } else if rest.iter().any(|a| a == "trace-investigation") {
        window.global::<Investigation>().set_has_pair(true);
        populate_investigation(window, false, long);
    } else if rest.iter().any(|a| a == "investigation-result") {
        populate_investigation(window, true, long);
    } else if rest.iter().any(|a| a == "investigation") {
        populate_investigation(window, false, long);
    } else if rest.iter().any(|a| a == "curves") {
        populate_curves(window);
    } else if rest.iter().any(|a| a == "experiment") {
        populate_experiment(window);
    } else if rest.iter().any(|a| a == "trace-pair") {
        populate_pair(window);
    } else if rest.iter().any(|a| a == "decisions") {
        populate_decisions(window);
    } else if jobs {
        window.invoke_show_jobs();
    }
}

fn notice_window(
    name: &str,
    resized: bool,
    scheme: slint::language::ColorScheme,
) -> Result<Option<NoticeWindow>, Box<dyn std::error::Error>> {
    let (heading, message) = match name {
        "already-open" => studio_app::ALREADY_OPEN,
        "entropy-saved" => ("Entropy trace", "Studio saved the entropy trace."),
        _ => return Ok(None),
    };
    if resized {
        return Err(format!("{name} uses the fixed notice window size.").into());
    }
    let window = NoticeWindow::new()?;
    window.set_heading(heading.into());
    window.set_message(message.into());
    window.global::<Palette>().set_color_scheme(scheme);
    Ok(Some(window))
}

#[allow(clippy::too_many_lines)]
fn render_headless_case(
    runtime: &HeadlessRuntime,
    scheme: slint::language::ColorScheme,
    rest: &[String],
) -> Result<RgbImage, Box<dyn std::error::Error>> {
    let (long, viewport, name) = parse_scenario_flags(rest)?;
    let (width, height) = viewport_dimensions(name, viewport);
    runtime.begin_case();

    if let Some(window) = notice_window(name, viewport.is_some(), scheme)? {
        let adapter = runtime.prepare_window(&window, width, height)?;
        return Ok(runtime.capture_rgb(&adapter, width, height)?);
    }

    if matches!(name, "gallery" | "gallery-dialog") {
        let window = gallery_ui::GalleryWindow::new()?;
        window
            .global::<gallery_ui::Palette>()
            .set_color_scheme(scheme);
        window.set_freeze_motion(true);
        let adapter = runtime.prepare_window(&window, width, height)?;
        if name == "gallery-dialog" {
            window.invoke_open_dialog();
        } else {
            window.invoke_focus_action();
        }
        return Ok(runtime.capture_rgb(&adapter, width, height)?);
    }

    let window = studio_app::new_window()?;
    window.global::<Palette>().set_color_scheme(scheme);
    window.global::<studio_app::Motion>().set_freeze(true);
    let adapter = runtime.prepare_window(&window, width, height)?;
    let now = Instant::now();
    for arg in rest {
        match arg.as_str() {
            "about" => window.invoke_show_about(),
            "advanced" => window.set_advanced_open(true),
            _ => {}
        }
    }
    let base = match name {
        "preview-loading" | "preview-native" | "preview-untimed" => "probed",
        "preview-live" => "running",
        "preview-compare" | "preview-unavailable" => "completed",
        other => other,
    };

    if let Some(mut compared) = compare::scenario(name, long)? {
        compared.render(&window);
        runtime.capture_rgb(&adapter, width, height)?;
        compare::fill_view(&mut compared, &window);
        window.set_engine_identity("renderer snapshot, real inspect engine".into());
        apply_overlays(&window, rest, long);
        return Ok(runtime.capture_rgb(&adapter, width, height)?);
    }

    if let Some(mut analyze) = analyze::scenario(name)? {
        let encode = if name == "analyze-jobs" {
            scenario("running", long, now)?
        } else {
            analyze.session.state().clone()
        };
        analyze.bind(&window);
        studio_app::render(&window, analyze.session.state(), now);
        analyze.render_picture(&window, name, long)?;
        studio_app::render_analysis(&window, analyze.session.analysis());
        analyze::Scenario::apply_post_render(&window, name, long);
        studio_app::render_filmstrip(&window, analyze.session.preview());
        if analyze::zoom_scenario(name) {
            runtime.capture_rgb(&adapter, width, height)?;
            analyze.zoom_viewer(&window, name)?;
        }
        runtime.capture_rgb(&adapter, width, height)?;
        analyze.fill_views(&window, name)?;
        if matches!(name, "analyze-blocks-8bit" | "analyze-blocks-10bit") {
            let blocks = window.global::<studio_app::Blocks>();
            if blocks.get_rows().row_count() == 0 {
                return Err(format!("No decoded block records. {}", blocks.get_status()).into());
            }
        }
        studio_app::render_jobs(
            &window,
            &studio_app::jobs::list(&encode, analyze.session.analysis()),
        );
        if name.starts_with("analyze-results") {
            analyze.results(&window, name)?;
        } else if matches!(name, "analyze-export-setup" | "analyze-benchmark") {
            window.invoke_show_export_setup();
        } else {
            apply_overlays(&window, rest, long);
        }
        return Ok(runtime.capture_rgb(&adapter, width, height)?);
    }

    let state = scenario(base, long, now)?;
    studio_app::render(&window, &state, now);
    studio_app::render_jobs(
        &window,
        &studio_app::jobs::list(&state, &studio_app::analysis::Analysis::new()),
    );
    let preview = picture_area(&window, &state, name);
    let all = preview::Dirty {
        picture: true,
        view: true,
        thumbs: true,
    };
    studio_app::render_preview(&window, &state, &preview, all);
    if window.get_advanced_open() {
        populate_common_settings(&window, long);
    }
    if name == "list-advanced" {
        populate_advanced_snapshot(&window, long);
    }
    window.set_engine_identity("renderer snapshot, no engine ran".into());
    apply_overlays(&window, rest, long);
    Ok(runtime.capture_rgb(&adapter, width, height)?)
}

/// The common settings after two changes: a bitrate mode and an output size.
fn populate_common_settings(window: &studio_app::AppWindow, long: bool) {
    const ON_OFF: &[&str] = &["Off", "On"];
    let row = |section: &str, label: &str, choices: &[&str], text: &str| {
        let choice = choices.iter().position(|choice| *choice == text);
        studio_app::CommonRow {
            section: section.into(),
            field: studio_app::FieldRow {
                id: "value".into(),
                label: label.into(),
                kind: if choices.is_empty() { "text" } else { "choice" }.into(),
                text: text.into(),
                choices: slint::ModelRc::new(slint::VecModel::from(
                    choices
                        .iter()
                        .map(|choice| slint::SharedString::from(*choice))
                        .collect::<Vec<_>>(),
                )),
                choice_index: choice.and_then(|at| i32::try_from(at).ok()).unwrap_or(-1),
                help: slint::SharedString::new(),
            },
            ..Default::default()
        }
    };
    let (rate, video, performance) = ("RATE AND QUALITY", "VIDEO", "PERFORMANCE");
    let modes = &[
        "Constant quality",
        "Quality with a limit",
        "Average bitrate",
        "Constant bitrate",
    ];
    let mut mode = row(rate, "Rate control", modes, "Average bitrate");
    mode.modified = true;
    let mut bitrate = row(rate, "Bitrate", &[], if long { "abc" } else { "5000" });
    bitrate.nested = true;
    bitrate.unit = "kb/s".into();
    if long {
        bitrate.error = "Enter a whole number from 1 through 1000000.".into();
    }
    let mut keyint = row(video, "Keyframe interval", &[], "120");
    keyint.unit = "frames".into();
    keyint.hint = "Shorter makes seeking easier. Longer makes a smaller file.".into();
    let sizes = &["Same as the source", "80%", "67%", "50%"];
    let mut size = row(video, "Output size", sizes, "67%");
    size.modified = true;
    let mut grain = row(video, "Film grain", ON_OFF, "Off");
    grain.hint = "The player adds grain that matches the source.".into();
    let mut decode = row(performance, "Easy to decode", ON_OFF, "Off");
    decode.hint = "Uses fewer coding tools, so slower devices can play the file.".into();
    let common = window.global::<studio_app::Advanced>();
    common.set_changed(2);
    common.set_total(229);
    common.set_settings(slint::ModelRc::new(slint::VecModel::from(vec![
        mode,
        bitrate,
        row(rate, "Optimize for", &["PSNR", "SSIM", "Visual"], "PSNR"),
        keyint,
        size,
        grain,
        row(performance, "Threads", &["Automatic", "Fixed"], "Automatic"),
        row(performance, "Tiles", &["Automatic", "Grid"], "Automatic"),
        decode,
    ])));
    window.set_advanced_preset_files_ready(true);
    window.set_advanced_can_undo(true);
}

fn populate_advanced_snapshot(window: &studio_app::AppWindow, long: bool) {
    window.set_advanced_expert_enabled(true);
    let rows = vec![
        studio_app::AdvancedOptionRow {
            key: "keyint".into(),
            label: "Keyframe interval".into(),
            group: "Keyframes & structure".into(),
            modified: true,
        },
        studio_app::AdvancedOptionRow {
            key: "tune".into(),
            label: "Tuning metric".into(),
            group: "Rate control".into(),
            modified: false,
        },
        studio_app::AdvancedOptionRow {
            key: "enable_cdef".into(),
            label: "Constrained directional enhancement".into(),
            group: "Filtering".into(),
            modified: false,
        },
    ];
    window.set_advanced_options(slint::ModelRc::new(slint::VecModel::from(rows)));
    window.set_advanced_selected("keyint".into());
    window.set_advanced_selected_visible(true);
    window.set_advanced_label("Keyframe interval".into());
    window.set_advanced_help(
        "Maximum distance in frames between random-access keyframes. Lower improves seeking; higher improves compression."
            .into(),
    );
    window.set_advanced_effective("120 frames".into());
    window.set_advanced_origin("explicit override".into());
    window.set_advanced_status("Resolving settings…".into());
    window.set_advanced_preset_file_status("Preset imported. 3 settings changed.".into());
    window.set_advanced_fields(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::FieldRow {
            id: "value".into(),
            label: "Frames".into(),
            kind: "text".into(),
            text: if long { "0".into() } else { "120".into() },
            choices: slint::ModelRc::default(),
            choice_index: -1,
            help: "Integer between 1 and 9999.".into(),
        },
    ])));
    if long {
        window.set_advanced_error(
            "Keyframe interval must be at least 1 frame. Your previous valid override remains active until corrected."
                .into(),
        );
    }
}

fn generate_candidates(out_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // Only the process that exclusively created the staging directory owns recursive cleanup.
    let (mut owned_guard, inherited_dir) = if let Some(raw) = std::env::var_os(ENV_STAGING_DIR) {
        let path = PathBuf::from(raw);
        let token = std::env::var(ENV_STAGING_TOKEN).map_err(|_| {
            format!(
                "refusing unowned {ENV_STAGING_DIR} {}: {ENV_STAGING_TOKEN} is not set",
                path.display()
            )
        })?;
        validate_inherited_staging(&path, &token, out_dir)?;
        (None, Some(path))
    } else {
        (Some(prepare_candidate_staging(out_dir)?), None)
    };
    let staging_path = owned_guard
        .as_ref()
        .map(|g| g.path().to_path_buf())
        .or_else(|| inherited_dir.clone())
        .ok_or("missing candidate staging directory")?;

    let runtime = HeadlessRuntime::install()?;
    let mut entries = Vec::with_capacity(CANONICAL_CASES.len());

    for case in CANONICAL_CASES {
        let rest: Vec<String> = case.args.iter().map(|&arg| arg.to_owned()).collect();
        let image = render_headless_case(&runtime, case.scheme, &rest)?;
        if image.width != case.width || image.height != case.height {
            return Err(format!(
                "case {} rendered as {}x{}, expected {}x{}",
                case.id, image.width, image.height, case.width, case.height
            )
            .into());
        }
        let file = format!("{}.png", case.id);
        let bytes = write_png_exclusive(&staging_path.join(&file), &image)?;
        let byte_len = u64::try_from(bytes.len())?;
        let mut args = Vec::with_capacity(1 + case.args.len());
        args.push(case.scheme_name.to_owned());
        args.extend(rest);
        entries.push(ManifestCase {
            id: case.id,
            file,
            scenario: case.scenario,
            scheme: case.scheme_name,
            width: image.width,
            height: image.height,
            fixture: case.fixture,
            args,
            sha256: sha256_hex(&bytes),
            bytes: byte_len,
        });
    }

    write_manifest(&staging_path, entries)?;

    if inherited_dir.is_some() {
        // Remove the supervisor handoff marker right before atomic publication.
        std::fs::remove_file(staging_path.join(STAGING_OWNER_FILE))?;
    }

    // Re-check baseline guard and destination non-existence right before atomic directory publication.
    reject_baseline_dir(out_dir)?;
    match std::fs::symlink_metadata(out_dir) {
        Ok(_) => {
            return Err(format!(
                "refusing to overwrite existing candidate destination {}: pass a new directory path outside visual_baselines so publication is atomic",
                out_dir.display()
            )
            .into());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("cannot inspect {}: {err}", out_dir.display()).into());
        }
    }
    std::fs::rename(&staging_path, out_dir)?;
    if let Some(guard) = owned_guard.as_mut() {
        let _ = guard.disarm();
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, out_dir] = args.as_slice()
        && flag == "--generate-candidates"
    {
        match ensure_pinned_env_or_reexec(Some(Path::new(out_dir)))? {
            PinnedEnv::Active => return generate_candidates(Path::new(out_dir)),
            PinnedEnv::ReexecExited(status) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("headless candidate generation failed ({status})").into());
            }
        }
    }
    if let Some((first, tail)) = args.split_first()
        && first == "--headless"
    {
        match ensure_pinned_env_or_reexec(None)? {
            PinnedEnv::Active => {
                let [out, scheme, rest @ ..] = tail else {
                    return Err(
                        "usage: snapshot --headless OUT.png light|dark [flags] [SCENARIO]".into(),
                    );
                };
                let scheme = match scheme.as_str() {
                    "light" => slint::language::ColorScheme::Light,
                    "dark" => slint::language::ColorScheme::Dark,
                    other => return Err(format!("unknown scheme {other:?}").into()),
                };
                let runtime = HeadlessRuntime::install()?;
                let image = render_headless_case(&runtime, scheme, rest)?;
                let _ = write_image(Path::new(out), &image)?;
                return Ok(());
            }
            PinnedEnv::ReexecExited(status) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("headless snapshot failed ({status})").into());
            }
        }
    }

    let [out, scheme, rest @ ..] = args.as_slice() else {
        return Err(
            "usage: snapshot [--generate-candidates OUT_DIR | [--headless] OUT.png light|dark [about] [advanced] [jobs|jobs-pages] [updates] [validation-setup] [investigation] [investigation-result|report-preview] [experiment|curves] [decisions|trace-pair] [compact|narrow|hd|full-hd|large|tall] [long] [SCENARIO]]"
                .into(),
        );
    };
    let scheme = match scheme.as_str() {
        "light" => slint::language::ColorScheme::Light,
        "dark" => slint::language::ColorScheme::Dark,
        other => return Err(format!("unknown scheme {other:?}").into()),
    };

    let (long, viewport, name) = parse_scenario_flags(rest)?;
    if let Some(window) = notice_window(name, viewport.is_some(), scheme)? {
        window.show()?;
        return capture(&window, out);
    }
    if matches!(name, "gallery" | "gallery-dialog") {
        let window = gallery_ui::GalleryWindow::new()?;
        window
            .global::<gallery_ui::Palette>()
            .set_color_scheme(scheme);
        window.set_freeze_motion(true);
        apply_viewport(&window, viewport);
        window.show()?;
        if name == "gallery-dialog" {
            window.invoke_open_dialog();
        } else {
            window.invoke_focus_action();
        }
        return capture(&window, out);
    }
    let window = studio_app::new_window()?;
    window.global::<Palette>().set_color_scheme(scheme);
    window.global::<studio_app::Motion>().set_freeze(true);
    apply_viewport(&window, viewport);
    let now = Instant::now();
    for arg in rest {
        match arg.as_str() {
            "about" => window.invoke_show_about(),
            "advanced" => window.set_advanced_open(true),
            _ => {}
        }
    }
    let base = match name {
        "preview-loading" | "preview-native" | "preview-untimed" => "probed",
        "preview-live" => "running",
        "preview-compare" | "preview-unavailable" => "completed",
        other => other,
    };
    if let Some(mut compared) = compare::scenario(name, long)? {
        compared.render(&window);
        window.set_engine_identity("renderer snapshot, real inspect engine".into());
        window.show()?;
        window.window().take_snapshot()?;
        compare::fill_view(&mut compared, &window);
        apply_overlays(&window, rest, long);
        return capture(&window, out);
    }
    if let Some(mut analyze) = analyze::scenario(name)? {
        let encode = if name == "analyze-jobs" {
            scenario("running", long, now)?
        } else {
            analyze.session.state().clone()
        };
        analyze.bind(&window);
        studio_app::render(&window, analyze.session.state(), now);
        analyze.render_picture(&window, name, long)?;
        studio_app::render_analysis(&window, analyze.session.analysis());
        analyze::Scenario::apply_post_render(&window, name, long);
        studio_app::render_filmstrip(&window, analyze.session.preview());
        if analyze::zoom_scenario(name) {
            window.window().take_snapshot()?;
            analyze.zoom_viewer(&window, name)?;
        }
        if matches!(name, "analyze-blocks-8bit" | "analyze-blocks-10bit") {
            let blocks = window.global::<studio_app::Blocks>();
            if blocks.get_rows().row_count() == 0 {
                return Err(format!("No decoded block records. {}", blocks.get_status()).into());
            }
        }
        studio_app::render_jobs(
            &window,
            &studio_app::jobs::list(&encode, analyze.session.analysis()),
        );
        window.show()?;
        window.window().take_snapshot()?;
        analyze.fill_views(&window, name)?;
        if name.starts_with("analyze-results") {
            analyze.results(&window, name)?;
        } else if matches!(name, "analyze-export-setup" | "analyze-benchmark") {
            window.invoke_show_export_setup();
        } else {
            apply_overlays(&window, rest, long);
        }
        return capture(&window, out);
    }
    let state = scenario(base, long, now)?;
    studio_app::render(&window, &state, now);
    studio_app::render_jobs(
        &window,
        &studio_app::jobs::list(&state, &studio_app::analysis::Analysis::new()),
    );
    let preview = picture_area(&window, &state, name);
    let all = preview::Dirty {
        picture: true,
        view: true,
        thumbs: true,
    };
    studio_app::render_preview(&window, &state, &preview, all);
    if window.get_advanced_open() {
        populate_common_settings(&window, long);
    }
    if name == "list-advanced" {
        populate_advanced_snapshot(&window, long);
    }
    window.set_engine_identity("renderer snapshot, no engine ran".into());
    window.show()?;
    apply_overlays(&window, rest, long);
    capture(&window, out)
}

/// The picture area for `state`, its requests answered with painted
/// pictures as `name` says.
fn picture_area(window: &studio_app::AppWindow, state: &AppState, name: &str) -> Preview {
    let mut preview = Preview::new();
    let size = |w: i32, h: i32| {
        PictureBox::clamped(u32::try_from(w).unwrap_or(1), u32::try_from(h).unwrap_or(1))
    };
    let mut effects = preview.sync(preview::scene(state));
    effects.extend(preview.input(preview::Input::Resized {
        stage: size(window.get_stage_px_width(), window.get_stage_px_height()),
        thumb: size(window.get_thumb_px_width(), window.get_thumb_px_height()),
    }));
    match name {
        "preview-loading" => return preview,
        // The output file was moved away.
        "preview-unavailable" => {
            for effect in effects {
                if let Command::Picture { generation, .. } = effect.command {
                    preview.unavailable(
                        generation,
                        PictureFailure::Unreadable,
                        "No such file or directory (os error 2)",
                        None,
                    );
                }
            }
            return preview;
        }
        _ => {}
    }
    let timed = name != "preview-untimed";
    answer(&mut preview, effects, timed);
    // A converting file shows its newest live picture.
    if let Some(preview::Subject::Live { job, .. }) = preview::scene(state).stage {
        let size = preview.live_box();
        preview.live(
            job,
            paint(0, PictureOrigin::Live, 116, PictureView::Fit, size, timed),
        );
    }
    match name {
        "preview-compare" => {
            let effects = preview.input(preview::Input::Compare(true));
            answer(&mut preview, effects, timed);
        }
        "preview-native" => {
            let effects = preview.input(preview::Input::ToggleNative);
            answer(&mut preview, effects, timed);
        }
        _ => {}
    }
    preview
}

/// Answers every picture request, and those that follow, with a painted
/// picture of the frame asked for (the poster is frame 42).
fn answer(preview: &mut Preview, mut effects: Vec<preview::Effect>, timed: bool) {
    while let Some(effect) = effects.pop() {
        if let Command::Picture {
            generation,
            target,
            frame,
            view,
            size,
            ..
        } = effect.command
        {
            let origin = match target {
                PictureTarget::Source { .. } => PictureOrigin::Source,
                PictureTarget::Result { .. } => PictureOrigin::Result,
                PictureTarget::Document { .. } | PictureTarget::Reference { .. } => continue,
            };
            let index = match frame {
                PictureFrame::Poster => 42,
                PictureFrame::Canvas { .. } => continue,
                PictureFrame::Index { index }
                | PictureFrame::Filmstrip { index }
                | PictureFrame::SavedThumbnail { index } => index,
            };
            effects.extend(preview.picture(paint(generation, origin, index, view, size, timed)));
        }
    }
}

/// The painted test frame is 1920x1080.
const FRAME: (u32, u32) = (1920, 1080);

/// A landscape at `frame`, as the engine would send it for `view` in
/// `size`: fitted (never enlarged) or a one-to-one crop. The result side is
/// coarser, as a lossy encode can be.
// A test picture: every value is bounded by the frame size or 0..=255.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn paint(
    generation: u64,
    origin: PictureOrigin,
    frame: u64,
    view: PictureView,
    size: PictureBox,
    timed: bool,
) -> Picture {
    let (fw, fh) = FRAME;
    let (width, height, x0, y0, step) = match view {
        PictureView::Fit => {
            let scale = (f64::from(size.width) / f64::from(fw))
                .min(f64::from(size.height) / f64::from(fh))
                .min(1.0);
            let w = (f64::from(fw) * scale).round().max(1.0);
            let h = (f64::from(fh) * scale).round().max(1.0);
            (w as u16, h as u16, 0, 0, 1.0 / scale)
        }
        PictureView::Native { x, y } => {
            let w = size.width.min(fw as u16);
            let h = size.height.min(fh as u16);
            let x = x.min(fw - u32::from(w));
            let y = y.min(fh - u32::from(h));
            (w, h, x, y, 1.0)
        }
        PictureView::Zoom { .. } => unreachable!("The Encode snapshot offers Fit and 1:1."),
    };
    let coarse = origin != PictureOrigin::Source;
    let shift = frame as f64 * 3.0;
    let mut bytes = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for row in 0..height {
        for col in 0..width {
            let mut fx = f64::from(x0) + f64::from(col) * step;
            let mut fy = f64::from(y0) + f64::from(row) * step;
            if coarse {
                fx = (fx / 6.0).floor() * 6.0;
                fy = (fy / 6.0).floor() * 6.0;
            }
            bytes.extend_from_slice(&landscape(fx, fy, shift, coarse));
        }
    }
    let header = PictureHeader {
        planar: false,
        generation,
        origin,
        frame,
        time: timed.then_some(MediaTime {
            num: frame * 1001,
            den: 30000,
        }),
        frame_count: Some(300),
        output: None,
        options: studio_domain::preview::PictureOptions::default(),
        document_info: None,
        width,
        height,
        frame_width: fw,
        frame_height: fh,
        view: match view {
            PictureView::Fit => PictureView::Fit,
            PictureView::Native { .. } => PictureView::Native { x: x0, y: y0 },
            PictureView::Zoom { .. } => unreachable!("The Encode snapshot offers Fit and 1:1."),
        },
        basis: ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: true,
        },
    };
    Picture::new(generation, header, &bytes).unwrap_or_else(|| unreachable!("painted to size"))
}

/// One pixel of the landscape at frame coordinates `x`, `y`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]
fn landscape(x: f64, y: f64, shift: f64, coarse: bool) -> [u8; 3] {
    let (w, h) = (f64::from(FRAME.0), f64::from(FRAME.1));
    let mix = |a: [f64; 3], b: [f64; 3], t: f64| {
        let t = t.clamp(0.0, 1.0);
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };
    let horizon = h * 0.58;
    // Sky to haze, with a low sun.
    let mut c = mix([46.0, 92.0, 158.0], [244.0, 196.0, 150.0], y / horizon);
    let (sx, sy) = (w * 0.68, h * 0.47);
    let d = ((x - sx).powi(2) + (y - sy).powi(2)).sqrt();
    if d < 70.0 {
        c = [255.0, 236.0, 196.0];
    } else if d < 260.0 {
        c = mix([255.0, 222.0, 170.0], c, (d - 70.0) / 190.0);
    }
    // Far hills, near hills, then water with the sun's reflection.
    let far = horizon - 60.0 - 50.0 * ((x + shift) / 260.0).sin() - 25.0 * (x / 97.0).cos();
    let near = horizon + 40.0 - 70.0 * ((x - shift * 2.0) / 410.0).sin().abs();
    if y > far {
        c = mix([96.0, 112.0, 150.0], [70.0, 84.0, 110.0], (y - far) / 120.0);
    }
    if y > near {
        c = mix([52.0, 88.0, 60.0], [24.0, 46.0, 34.0], (y - near) / 200.0);
    }
    if y > h * 0.8 {
        let ripple = 0.5 + 0.5 * ((y * 0.35) + (x / 40.0).sin() * 2.0).sin();
        c = mix([30.0, 58.0, 92.0], [70.0, 110.0, 150.0], ripple * 0.6);
        if (x - sx).abs() < 60.0 + (y - h * 0.8) * 0.4 && ripple > 0.55 {
            c = mix(c, [255.0, 220.0, 170.0], 0.7);
        }
    }
    if coarse {
        // Fewer levels, as banding in a low-rate encode.
        c = c.map(|v| (v / 12.0).round() * 12.0);
    }
    c.map(|v| v.clamp(0.0, 255.0) as u8)
}

/// Waits for the first frames, then writes `component`'s pixels to `out`.
fn capture<T: ComponentHandle + 'static>(
    component: &T,
    out: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let weak = component.as_weak();
    let out = out.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    // Long enough for the first frames to land.
    slint::Timer::single_shot(Duration::from_millis(800), move || {
        let result = weak
            .upgrade()
            .ok_or_else(|| "window closed".to_owned())
            .and_then(|w| w.window().take_snapshot().map_err(|e| e.to_string()))
            .and_then(|pixels| write_snapshot_file(&out, &pixels));
        let _ = tx.send(result);
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop()?;
    rx.recv()??;
    Ok(())
}

fn write_snapshot_file(path: &str, pixels: &SharedPixelBuffer<Rgba8Pixel>) -> Result<(), String> {
    let out_path = Path::new(path);
    if out_path.extension().and_then(OsStr::to_str) == Some("ppm") {
        write_ppm(path, pixels).map_err(|e| e.to_string())
    } else {
        let image = RgbImage::from_rgba8_buffer(pixels)?;
        let _ = write_png(out_path, &image)?;
        Ok(())
    }
}

fn write_ppm(path: &str, pixels: &SharedPixelBuffer<Rgba8Pixel>) -> std::io::Result<()> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(file, "P6\n{} {}\n255\n", pixels.width(), pixels.height())?;
    for p in pixels.as_slice() {
        file.write_all(&[p.r, p.g, p.b])?;
    }
    file.flush()
}

fn populate_jobs_pages(window: &studio_app::AppWindow) {
    let rows: Vec<_> = (201..=300)
        .map(|at| studio_app::JobRow {
            key: format!("validate:{at}").into(),
            name: format!("stream-{at}.obu").into(),
            kind: "Validate".into(),
            state: "Done".into(),
            detail: "Read-only syntax validation. Default policy passed. 0 errors, 0 warnings."
                .into(),
            can_show: true,
            can_export: true,
            can_remove: true,
            ..Default::default()
        })
        .collect();
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(rows)));
    window.set_jobs_first(200);
    window.set_jobs_after(47);
    window.set_can_clear_validations(true);
    window.invoke_show_jobs();
}

fn populate_report_preview(window: &studio_app::AppWindow) {
    let inv = window.global::<Investigation>();
    let text: Vec<_> = (501..=1000)
        .map(|line| format!("{line}. stream.obu · Output #{line} · Sample (12, 8)\n"))
        .collect();
    inv.set_preview_text(text.concat().into());
    inv.set_preview_first(500);
    inv.set_preview_shown(500);
    inv.set_preview_after(212);
    inv.set_html_fits(true);
    window.invoke_show_investigation();
}

fn populate_trace_jobs(window: &studio_app::AppWindow) {
    let rows = [22, 44].map(|crf| studio_app::JobRow {
        key: format!("convert:{crf}").into(),
        name: format!("park walk-crf{crf}-p9.ivf").into(),
        kind: "Encode".into(),
        state: "Completed".into(),
        detail: format!("CRF {crf} · preset 9 · 300 frames").into(),
        can_show: true,
        can_remove: true,
        can_trace: true,
        can_open_result: true,
        can_change_settings: true,
        ..Default::default()
    });
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(Vec::from(rows))));
    window
        .global::<EncoderDecisions>()
        .set_trace_anchor("convert:22".into());
    window.invoke_show_jobs();
}

fn populate_pair(window: &studio_app::AppWindow) {
    use slint::{ModelRc, VecModel};
    let dec = window.global::<EncoderDecisions>();
    dec.set_paired(true);
    dec.set_can_filter_node(true);
    dec.set_identity(ModelRc::new(VecModel::from(vec![
        DecisionFact {
            label: "Source".into(),
            value: "b0b26bd730ea742d5006c24213ad05fe15b2549bd0a079fec7f14205f592a963".into(),
            exact: true,
        },
        DecisionFact {
            label: "Codec".into(),
            value: "4ef84379cfdfb2388ad42973e0adfdd86470f740".into(),
            exact: true,
        },
    ])));
    dec.set_attached(true);
    dec.set_title("Decision A/B · Browse A".into());
    dec.set_status("Two complete captures · A CRF 22 · B CRF 44".into());
    dec.set_match_range("Match 3 of 3".into());
    dec.set_previous_match(true);
    dec.set_can_analyze_a(true);
    dec.set_can_analyze_b(true);
    dec.set_can_compare_pair(true);
    let list = |label: &str, detail: &str| DecisionRows {
        total: 1,
        selected: 0,
        position: "Row 1 of 1".into(),
        first: 0,
        rows: ModelRc::new(VecModel::from(vec![DecisionRow {
            label: label.into(),
            detail: detail.into(),
        }])),
    };
    dec.set_codings(list("Input frame 0 · coding 0", "Attempt 0 · 28016 bits"));
    dec.set_superblocks(list("64 × 64 at 0, 0", "qindex 88"));
    dec.set_events(list(
        "Mode trial · intra · 8 × 8 at 16, 0",
        "Selected · deadzone Y",
    ));
    let facts = [
        ("Basis", "B minus A · Same frame, node, stage and planes"),
        ("Decision", "Selected → Rejected · Same recorded choice"),
        ("Stage", "Approximate deadzone · Y"),
        (
            "Rate change",
            "−275.00 (−70400 in units of 2^-8) bits, estimated",
        ),
        ("Distortion", "+50962 squared sample errors, estimated"),
        (
            "Total cost",
            "+129797.10 (+2177634133842 in units of 2^-24), estimated",
        ),
        (
            "Lambda",
            "+1102.41 (+72247607 in units of 2^-16) squared sample errors per bit",
        ),
        ("A", "Event 59 · D67_PRED · 8 × 8 at x 16, y 0"),
        ("B", "Event 60 · D67_PRED · 8 × 8 at x 16, y 0"),
        ("Final A", "Event 1065 · D67_PRED · 32 × 32 at x 0, y 0"),
        ("Final B", "Event 1157 · DC_PRED · 32 × 32 at x 0, y 0"),
    ];
    dec.set_differences(ModelRc::new(VecModel::from(
        facts
            .into_iter()
            .map(|(label, value)| DecisionFact {
                label: label.into(),
                value: value.into(),
                exact: false,
            })
            .collect::<Vec<_>>(),
    )));
    dec.set_explanation("B minus A · D67_PRED · Selected → Rejected".into());
    dec.set_shown(true);
}
