// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

#[cfg(unix)]
fn preview_pids() -> Vec<u32> {
    let output = std::process::Command::new("ps")
        .args(["-Aww", "-o", "pid=,ppid=,args="])
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(output.status.success(), "ps failed: {:?}", output.status);
    let command = format!("{} preview", engine().display());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse::<u32>().ok()?;
            (parent == std::process::id() && line.trim_end().ends_with(&command)).then_some(pid)
        })
        .collect()
}

#[cfg(unix)]
pub(super) fn kill_during_playback(rig: &mut Rig) {
    // The ten-frame clip can reach EOF while we draw the window and run
    // ps. Find the worker before Play and interrupt it on its first pair.
    let pids = preview_pids();
    let [pid] = pids.as_slice() else {
        unreachable!("expected one live preview worker: {pids:?}")
    };
    rig.inspect_pairs.store(true, Ordering::Relaxed);
    rig.picture_inputs
        .borrow_mut()
        .push(PictureInput::PlayPause);
    assert!(rig.session.comparing_pictures());
    rig.on_pair(0, false, || {
        let status = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        assert!(status.is_ok_and(|s| s.success()), "failed to kill {pid}");
    });
    rig.inspect_pairs.store(false, Ordering::Relaxed);
}

#[cfg(unix)]
pub(super) fn wait_for_exit() {
    let deadline = Instant::now() + studio_app::engine::EXIT_GRACE + Duration::from_secs(2);
    while !preview_pids().is_empty() {
        assert!(Instant::now() < deadline, "preview worker did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn app_resources() -> (u64, Duration) {
    let output = std::process::Command::new("ps")
        .args(["-p", &std::process::id().to_string(), "-o", "rss=,time="])
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    let mut fields = text.split_whitespace();
    let rss = fields
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| unreachable!("{text}"));
    let time = fields.next().unwrap_or_else(|| unreachable!("{text}"));
    let seconds = time.split(':').fold(0., |total, field| {
        total * 60.
            + field
                .parse::<f64>()
                .unwrap_or_else(|e| unreachable!("{text}: {e}"))
    });
    (rss, Duration::from_secs_f64(seconds))
}

pub(super) fn progress(s: &Session, index: usize) -> Option<u64> {
    let job = &s.state().items()[index];
    let activity = job.activity()?;
    (job.state() == ItemState::Running
        && activity.stage() == Some(studio_domain::job::Stage::Encoding))
    .then(|| activity.progress().frames_coded_milli)
}

pub(super) fn start_encode(rig: &mut Rig, path: PathBuf) -> usize {
    write_c05_paired_clock_y4m(&path, 4096, false);
    let index = rig.session.state().items().len();
    rig.dispatch(Intent::FilesOpened(vec![path]));
    rig.settle("load source probed", ANSWER_TIMEOUT, |s| {
        s.state()
            .items()
            .get(index)
            .is_some_and(|job| job.state() == ItemState::Waiting)
    });
    // Completed rows show read-only settings. Select the waiting job
    // and use a slower preset so it stays active through the last click.
    rig.dispatch(Intent::RowSelected(
        i32::try_from(index).unwrap_or_else(|e| unreachable!("{e}")),
    ));
    rig.dispatch(Intent::PresetEdited(5));
    assert_eq!(rig.session.state().settings().preset.get(), 5);
    rig.dispatch(Intent::ConvertRequested);
    rig.settle("encode progress", ANSWER_TIMEOUT, |s| {
        progress(s, index) > Some(0)
    });
    index
}

pub(super) fn qualify(rig: &mut Rig, scratch: &Scratch) {
    let index = start_encode(rig, scratch.media("load.y4m"));
    let active = |s: &Session| {
        progress(s, index).unwrap_or_else(|| unreachable!("encode ended during measurement"))
    };
    let start = active(&rig.session);
    let mut latency = Vec::new();
    let mut peak_pair = 0;
    #[cfg(unix)]
    let mut peak_rss = 0;
    let button = rig.button("Play");
    for _ in 0..10 {
        for playing in [true, false] {
            // Keep the model at the last rendered position until it accepts
            // the click. Check for concurrent progress beyond the last draw.
            active(&rig.session);
            let now = Instant::now();
            rig.click(&button);
            rig.inputs();
            let generation = rig.session.compare_pictures().requests();
            let deadline = Instant::now() + PLAY_TIMEOUT;
            loop {
                let v = pictures::view(rig.session.compare_pictures());
                assert_eq!(v.playing, playing);
                if v.presented.is_some_and(|(g, pos)| {
                    (!playing || g == generation) && Some(pos) == rig.session.compare_position()
                }) {
                    break;
                }
                let (route, delivery, _ack) = rig
                    .rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|e| unreachable!("waiting for pair: {e}"));
                rig.session.deliver(route, delivery, Instant::now());
            }
            rig.render_all();
            assert_eq!(rig.area().get_playing(), playing);
            assert_eq!(rig.area().get_state(), StageState::Picture);
            latency.push(now.elapsed());
            peak_pair = peak_pair.max(rig.session.compare_pictures().picture_bytes());
            #[cfg(unix)]
            {
                peak_rss = peak_rss.max(app_resources().0);
            }
            if !playing {
                rig.drain();
            }
            active(&rig.session);
        }
    }
    let end = active(&rig.session);
    assert!(end > start);
    assert!((1..=MAX_PAIR_BYTES as usize).contains(&peak_pair));
    latency.sort_unstable();
    rig.window.hide().unwrap_or_else(|e| unreachable!("{e}"));
    rig.session
        .compare_pictures_input(PictureInput::Visible(false));
    assert!(!rig.session.comparing_pictures());
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    #[cfg(unix)]
    measure_hidden(rig, index, end, peak_rss);
    eprintln!(
        "c05 {:?} {:?} software, {} clicks, p50 {:?}, p95 {:?}, max {:?}, peak pair {peak_pair}/{MAX_PAIR_BYTES} bytes, encoded thousandths {start}..{end}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        latency.len(),
        latency[9],
        latency[18],
        latency[19]
    );
    rig.window.show().unwrap_or_else(|e| unreachable!("{e}"));
    cancel_encode(rig, index);
}

pub(super) fn cancel_encode(rig: &mut Rig, index: usize) {
    rig.dispatch(Intent::CancelRequested);
    rig.settle("encode cancelled", JOB_TIMEOUT, |s| !s.state().running());
    assert_eq!(
        rig.session.state().items()[index].state(),
        ItemState::Cancelled
    );
}

#[cfg(unix)]
fn measure_hidden(rig: &mut Rig, index: usize, end: u64, peak_rss: u64) {
    wait_for_exit();
    let (cpu, elapsed) = idle_cpu(rig);
    assert!(progress(&rig.session, index) > Some(end));
    assert_eq!(preview_pids(), [] as [u32; 0]);
    eprintln!(
        "app peak sampled RSS {peak_rss} KiB, hidden CPU {cpu:?} over {elapsed:?}, preview workers 0"
    );
}

#[cfg(unix)]
pub(super) fn idle_cpu(rig: &mut Rig) -> (Duration, Duration) {
    let (_, before) = app_resources();
    let start = Instant::now();
    // Process worker replies without requesting idle Compare repaints.
    let until = start + Duration::from_secs(1);
    while Instant::now() < until {
        if let Ok((route, delivery, _ack)) = rig
            .rx
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            rig.session.deliver(route, delivery, Instant::now());
        }
    }
    let (_, after) = app_resources();
    (
        after
            .checked_sub(before)
            .unwrap_or_else(|| unreachable!("CPU time decreased")),
        start.elapsed(),
    )
}
