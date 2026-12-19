// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;
use studio_app::analysis::{Document, Input, KEPT_ROWS};
use studio_app::preview;
use studio_domain::analysis::{DocumentSummary, ProblemKind, ScanOutcome};
use studio_domain::compare::MAX_DISPLAY_QUEUE_PAIRS;
use studio_domain::preview::PictureBox;

const DENSE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
);
const IVF: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-hrect-intra-64x64-q120.ivf");

fn analyze(rig: &mut Rig, input: Input) {
    rig.session.analysis_input(input);
    rig.settle("analysis reply", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
}

// Closing the last document and clearing with no open document each
// release the inspector. Only the worker that answered can release its locks.
fn release_inspector(rig: &mut Rig, input: Input) {
    let document = rig.session.analysis().shown().map(Document::id);
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    rig.session.analysis_input(input);
    let mut releasing = None;
    loop {
        let (route, delivery, _ack) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| unreachable!("waiting for inspector {releasing:?} to exit: {e}"));
        let closed = matches!(&delivery, Delivery::Event(reply)
            if matches!(reply.body, Event::AnalysisClosed { document: id } if Some(id) == document));
        let clearing = rig.session.analysis().clearing_cache();
        let ended = Some(route) == releasing && matches!(delivery, Delivery::Ended(_));
        rig.session.deliver(route, delivery, Instant::now());
        if ended {
            break;
        }
        let cleared = clearing && !rig.session.analysis().clearing_cache();
        if matches!(route, Route::Inspect(_)) && (closed || cleared) {
            releasing = Some(route);
        }
    }
    assert!(!rig.session.inspecting());
    assert!(!rig.session.analysis().waiting());
    rig.pump_once();
}

fn summary(rig: &Rig) -> &DocumentSummary {
    rig.session
        .analysis()
        .shown()
        .and_then(|doc| doc.summary())
        .unwrap_or_else(|| {
            unreachable!(
                "missing analysis result: {:?}",
                rig.session.analysis().notice_line()
            )
        })
}

fn close(rig: &mut Rig) {
    release_inspector(rig, Input::Close);
    assert_eq!(rig.session.analysis().documents().len(), 0);
}

fn digest(rig: &Rig) -> String {
    let doc = summary(rig);
    let digest = doc
        .digest
        .as_ref()
        .unwrap_or_else(|| unreachable!("missing digest"));
    assert_eq!(digest.bytes, doc.fingerprint.len);
    digest.sha256.clone()
}

fn inspect(rig: &mut Rig, path: &Path, truncated: bool) -> String {
    analyze(rig, Input::Open(vec![path.to_owned()]));
    let doc = summary(rig);
    if truncated {
        assert!(matches!(
            &doc.outcome,
            ScanOutcome::Damaged { first: problem } | ScanOutcome::Stopped { problem }
                if problem.kind == ProblemKind::Malformed
        ));
        assert_eq!((doc.obus, doc.unparsed), (0, 1));
    } else {
        assert_eq!(doc.outcome, ScanOutcome::Complete);
        assert!(doc.obus > 0);
    }
    let sha = digest(rig);
    close(rig);
    sha
}

fn dense_frame(rig: &mut Rig, path: &Path) -> (String, Duration) {
    rig.session.preview_input(preview::Input::Resized {
        stage: PictureBox::clamped(512, 256),
        thumb: PictureBox::clamped(64, 36),
    });
    let start = Instant::now();
    analyze(rig, Input::Open(vec![path.to_owned()]));
    rig.settle("dense frame", ANSWER_TIMEOUT, |s| {
        let view = s.preview().view();
        view.state == preview::StageState::Picture && view.viewer.can_sample
    });
    studio_app::render_preview(
        &rig.window,
        rig.session.state(),
        rig.session.preview(),
        preview::Dirty {
            picture: true,
            view: true,
            thumbs: true,
        },
    );
    rig.frame();
    let elapsed = start.elapsed();
    let picture = rig
        .session
        .preview()
        .view()
        .picture
        .unwrap_or_else(|| unreachable!("no dense frame"));
    assert_eq!(
        (picture.header.frame_width, picture.header.frame_height),
        (512, 256)
    );
    assert_eq!(summary(rig).outcome, ScanOutcome::Complete);
    assert!(rig.session.preview().cached_bytes() <= preview::CACHE_BYTES);
    let sha = digest(rig);
    close(rig);
    (sha, elapsed)
}

// Stop at the first useful reply, even if a fast worker has already queued the next one.
fn prefix(rig: &mut Rig, path: &Path) -> Instant {
    let start = Instant::now();
    rig.session
        .analysis_input(Input::Open(vec![path.to_owned()]));
    while rig
        .session
        .analysis()
        .shown()
        .is_none_or(|doc| doc.summary().is_none())
    {
        let (route, delivery, _ack) = rig
            .rx
            .recv_timeout(ANSWER_TIMEOUT.saturating_sub(start.elapsed()))
            .unwrap_or_else(|e| unreachable!("waiting for prefix: {e}"));
        rig.session.deliver(route, delivery, Instant::now());
    }
    let doc = summary(rig);
    assert_eq!(doc.outcome, ScanOutcome::Scanning);
    assert!(
        doc.obus > 0
            && doc
                .digest
                .as_ref()
                .is_some_and(|d| d.bytes < doc.fingerprint.len)
    );
    start
}

// A Unix publisher links the final name before removing its staging name.
fn cache_bytes(dir: &Path) -> Option<u64> {
    let mut total = 0;
    for file in fs::read_dir(dir).unwrap_or_else(|e| unreachable!("{e}")) {
        let file = file.unwrap_or_else(|e| unreachable!("{e}"));
        let name = file.file_name();
        if name == "cache.lock" {
            continue;
        }
        let name = name.to_string_lossy();
        if name.starts_with(".stage-") {
            return None;
        }
        assert!(name.starts_with("index-"), "unexpected cache file {name}");
        let len = file
            .metadata()
            .unwrap_or_else(|e| unreachable!("{e}"))
            .len();
        assert!(len > 0, "empty index {name}");
        total += len;
    }
    assert!(total <= 512 << 20);
    Some(total)
}

// The scan publishes its index asynchronously. Closing the document can cancel publication.
fn wait_for_index(dir: &Path) -> u64 {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        if let Some(bytes @ 1..) = cache_bytes(dir) {
            return bytes;
        }
        assert!(Instant::now() < deadline, "no published index");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn index(
    rig: &mut Rig,
    path: &Path,
    count: u64,
    expected: &str,
    warm: bool,
) -> (Duration, Duration) {
    let start = prefix(rig, path);
    rig.render_all();
    let first = start.elapsed();
    rig.settle("index completed", JOB_TIMEOUT, |s| !s.analysis().waiting());
    let full = start.elapsed();
    assert_eq!(summary(rig).outcome, ScanOutcome::Complete);
    assert_eq!(summary(rig).obus, count + 1);
    assert_eq!(digest(rig), expected);
    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    assert!(doc.selected().is_none_or(|s| s.row.index == 0));
    analyze(
        rig,
        Input::GoTo((summary(rig).fingerprint.len - 1).to_string()),
    );
    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(doc.selected().map(|s| s.row.index), Some(count));
    assert!(doc.kept_rows() as u64 <= KEPT_ROWS);
    if warm {
        // Only a verified warm document holds a lease on the published index.
        analyze(rig, Input::ClearCache);
        let notice = rig.session.analysis().notice();
        assert!(
            notice.is_some_and(|s| s.contains("Close the documents")),
            "{notice:?}"
        );
    }
    (first, full)
}

fn clear(rig: &mut Rig, dir: &Path) {
    release_inspector(rig, Input::ClearCache);
    assert_eq!(
        rig.session.analysis().notice(),
        Some("Studio cleared the index cache.")
    );
    assert_eq!(cache_bytes(dir), Some(0));
}

fn scrub(rig: &mut Rig, index: usize) -> [Duration; 20] {
    let mut times = [Duration::ZERO; 20];
    for (n, duration) in times.iter_mut().enumerate() {
        assert!(load::progress(&rig.session, index).is_some());
        let target = if n % 2 == 0 { 8 } else { 1 };
        let start = Instant::now();
        for row in [4, 9, 0, 7, 2, 6, 3, 5, target] {
            rig.session.compare_pictures_input(PictureInput::Seek(row));
        }
        let generation = rig.session.compare_pictures().requests();
        // Keep the first slot occupied while checking the rest of the mailbox.
        loop {
            let (route, delivery, _ack) = rig
                .rx
                .recv_timeout(PLAY_TIMEOUT.saturating_sub(start.elapsed()))
                .unwrap_or_else(|e| unreachable!("waiting for pair: {e}"));
            if matches!(delivery, Delivery::Pairs(_)) {
                let pending: Vec<_> = rig.rx.try_iter().collect();
                let more = pending
                    .iter()
                    .filter(|(_, d, _)| matches!(d, Delivery::Pairs(_)))
                    .count();
                assert!(more < MAX_DISPLAY_QUEUE_PAIRS);
                rig.session.deliver(route, delivery, Instant::now());
                for (route, delivery, _ack) in pending {
                    rig.session.deliver(route, delivery, Instant::now());
                }
                break;
            }
            rig.session.deliver(route, delivery, Instant::now());
        }
        let position = controls::paired(target);
        rig.settle("latest seek", PLAY_TIMEOUT, |s| {
            s.compare_position() == Some(position)
                && pictures::view(s.compare_pictures()).presented == Some((generation, position))
        });
        *duration = start.elapsed();
        assert!(
            (1..=MAX_PAIR_BYTES as usize).contains(&rig.session.compare_pictures().picture_bytes())
        );
        assert_eq!(rig.area().get_state(), StageState::Picture);
    }
    times.sort_unstable();
    times
}

fn cancel_scan(rig: &mut Rig, path: &Path, dir: &Path, expected: &str) -> Duration {
    // The first prefix can wait in the UI mailbox until the scan has finished.
    // Retry that race once. Only an interrupted read can supply a cancellation time.
    for attempt in 0..2 {
        prefix(rig, path);
        let now = Instant::now();
        analyze(rig, Input::Cancel);
        let elapsed = now.elapsed();
        let doc = summary(rig);
        match &doc.outcome {
            ScanOutcome::Stopped { problem } if problem.kind == ProblemKind::Cancelled => {
                assert!(
                    doc.digest
                        .as_ref()
                        .is_some_and(|d| d.bytes < doc.fingerprint.len)
                );
                return elapsed;
            }
            ScanOutcome::Complete if attempt == 0 => {
                assert_eq!(digest(rig), expected);
                wait_for_index(dir);
                close(rig);
                clear(rig, dir);
            }
            other => unreachable!("expected a cancelled scan, got {other:?}"),
        }
    }
    unreachable!()
}

fn concurrent(
    rig: &mut Rig,
    scratch: &Scratch,
    path: &Path,
    dir: &Path,
    expected: &str,
) -> ([Duration; 20], Duration) {
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    let job = load::start_encode(rig, scratch.media("c18-load.y4m"));
    let start = load::progress(&rig.session, job).unwrap_or_else(|| unreachable!("no encode"));
    prefix(rig, path);
    let seeks = scrub(rig, job);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    rig.settle("background index", JOB_TIMEOUT, |s| !s.analysis().waiting());
    assert_eq!(digest(rig), expected);
    assert_eq!(summary(rig).outcome, ScanOutcome::Complete);
    wait_for_index(dir);
    close(rig);
    clear(rig, dir);

    let cancel = cancel_scan(rig, path, dir, expected);
    assert!(load::progress(&rig.session, job) > Some(start));
    close(rig);
    load::cancel_encode(rig, job);
    assert!(!scratch.media("c18-load.ivf").exists());
    (seeks, cancel)
}

fn source_hash(path: PathBuf) -> String {
    use std::fmt::Write;
    use std::io::Read;
    let mut file = fs::File::open(path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 8192];
    loop {
        let n = file
            .read(&mut buffer)
            .unwrap_or_else(|e| unreachable!("{e}"));
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let mut text = String::new();
    for byte in hash.finish().as_ref() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

pub(super) fn run(rig: &mut Rig, scratch: &Scratch, outputs: [&Path; 2]) {
    let (count, expected) = match std::env::var("SPLOT_C18_LOAD").as_deref() {
        Ok("32") => (
            32,
            "37eede5bc4a9d625ced6c1b3c680bb4a3cf48bbcd0fa4c6b9fb6eb63048b0017",
        ),
        Ok("2048") => (
            2048,
            "80e04bda1d42d5376bd71c5a184339f548c5759ef2198d65b6656c26941da940",
        ),
        Err(std::env::VarError::NotPresent) => return,
        _ => unreachable!("Set SPLOT_C18_LOAD to 32 or 2048."),
    };
    let (stop, receiver) = mpsc::channel();
    let root = scratch.0.clone();
    let sampler = std::thread::spawn(move || resources::sample(&root, &receiver));
    let path = scratch.media("load.obu");
    long_stream::write(&path, count);
    let dir = scratch.0.join("data/analysis-index");
    let dense = scratch.media("dense.ivf");
    let truncated = scratch.media("truncated.ivf");
    fs::write(&dense, DENSE).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&truncated, &IVF[..IVF.len() - 1]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    let before = outputs.map(|p| inspect(rig, p, false));
    let (dense_sha, dense_time) = dense_frame(rig, &dense);
    let truncated_sha = inspect(rig, &truncated, true);
    assert_eq!(
        truncated_sha,
        "400bc3ac2f5533f7e07bd0698771c82ba2bcdff22e70443192f183098944439a"
    );
    clear(rig, &dir);
    let (seeks, cancel) = concurrent(rig, scratch, &path, &dir, expected);
    // Reopen the cancelled file without clearing away evidence of a partial publication.
    assert_eq!(cache_bytes(&dir), Some(0));
    let cold = index(rig, &path, count, expected, false);
    let disk = wait_for_index(&dir);
    close(rig);
    let warm = index(rig, &path, count, expected, true);
    close(rig);
    clear(rig, &dir);

    assert_eq!(outputs.map(|p| inspect(rig, p, false)), before);
    clear(rig, &dir);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.settle("Compare resumed", ANSWER_TIMEOUT, |s| {
        pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
    });
    drop(stop);
    let peaks = sampler
        .join()
        .unwrap_or_else(|_| unreachable!("resource sampler failed"));
    #[cfg(unix)]
    let idle = {
        let (cpu, elapsed) = load::idle_cpu(rig);
        serde_json::json!({"cpu":cpu.as_micros(),"elapsed":elapsed.as_micros()})
    };
    #[cfg(not(unix))]
    let idle = serde_json::Value::Null;
    let sources = [
        outputs[0].with_extension("y4m"),
        outputs[1].with_extension("y4m"),
        scratch.media("c18-load.y4m"),
    ]
    .map(source_hash);
    let codec = rig
        .session
        .state()
        .capabilities()
        .and_then(|c| c.options.as_ref())
        .map_or_else(
            || unreachable!("missing engine revision"),
            |e| &e.codec_revision,
        );
    eprintln!(
        "c18-load {}",
        serde_json::json!({
            "peaks": peaks, "idle_app_us": idle, "studio_version": env!("CARGO_PKG_VERSION"),
            "encode": {"frames": 4096, "preset": 5, "trace": false},
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "renderer": "software", "size": DEFAULT_SIZE,
            "debug_assertions": cfg!(debug_assertions), "codec": codec, "padding_mib": count,
            "dense_picture_us": dense_time.as_micros(),
            "sha256": {
                "y4m8": sources[0], "y4m10": sources[1], "encode": sources[2],
                "stream": expected, "ivf8": before[0], "ivf10": before[1],
                "dense": dense_sha, "truncated": truncated_sha
            },
            "cold_us": [cold.0.as_micros(), cold.1.as_micros()],
            "warm_us": [warm.0.as_micros(), warm.1.as_micros()],
            "index_bytes": disk, "cancel_us": cancel.as_micros(),
            "seek_us": {
                "n": seeks.len(), "p50": seeks[9].as_micros(),
                "p95": seeks[18].as_micros(), "max": seeks[19].as_micros()
            }
        })
    );
}
