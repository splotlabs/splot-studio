// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Measures the real window with the real engine (Linux, a display needed;
//! the engine must sit next to this executable, as next to the app):
//!
//! ```text
//! cargo run --release -p studio-app --example measure -- [WIDTHxHEIGHT FRAMES [PASSES]]
//! ```
//!
//! Writes a Y4M of that size into a scratch folder, opens the app on it with
//! a scratch data folder and drives it through its own window callbacks (no
//! OS input): steps through every frame four times, which overfills the picture
//! cache, recording how long each picture took to appear (polled every
//! millisecond) and the memory high-water mark after each pass; then, while
//! the file converts, posts a closure to the event loop every 20 ms from
//! another thread, as input would arrive, and records how long it waited.
//! Idle CPU is measured from outside, on the app itself, so that no timer of
//! this tool wakes it.
//!
//! ```text
//! cargo run --release -p studio-app --example measure -- concurrent [WIDTHxHEIGHT FRAMES OBUS]
//! ```
//!
//! Encode and inspection at the same time (any desktop OS with `ps`): the
//! journal of a scratch data folder restores one Annex B stream of OBUS
//! temporal delimiters as a document not read yet. Once the clip converts,
//! Analyze is shown, so the stream is read while the encoder runs; then the
//! navigator is moved down row by row through its own callback, recording
//! how long each move took until the window showed the new selection
//! (rows are paged from the inspect process, so some moves wait for it).
//! Closures are posted every 20 ms as above, and the resident memory of the
//! app and of each engine process is sampled with `ps` every 100 ms.
//!
//! ```text
//! cargo run --release -p studio-app --example measure -- compare [WIDTHxHEIGHT FRAMES]
//! ```
//!
//! The pictures of a comparison (any desktop OS with `ps`): two clips are
//! converted one after the other. When the first is done it is paired with
//! its source, so Compare shows pictures while the second clip converts.
//! Each view (A or B, side by side, wipe, difference) steps through every
//! row through the window's own callback, recording how long each row took
//! until its pictures were on screen, apart for the steps taken while the
//! encoder ran. After the first round, while the second clip converts, the
//! workspaces are switched 30 times, each timed until the window drew the
//! next frame. The compared output of side B is opened in Analyze, timed
//! until Analyze selected that output (a timeline build included), and
//! Compare is shown again, timed until the next frame. Then Cancel stops the
//! conversion, timed until the job reported its end, and the rounds repeat
//! once with the encoder idle. Closures
//! are posted every 20 ms as above. The resident memory of the app and of
//! the preview process of the comparison is sampled with `ps` every 100 ms,
//! and once more after Compare is left, when that process must be gone.
//!
//! ```text
//! cargo run --release -p studio-app --example measure -- experiment [WIDTHxHEIGHT FRAMES]
//! ```
//!
//! An experiment (any desktop OS with `ps`): one clip, three rate factors
//! with two speed presets. Queue is timed on the event loop. Closures are
//! posted every 20 ms as above, apart for the time while a trial encodes and
//! while Studio measures a trial. The resident memory of the app and of each
//! engine process is sampled with `ps` every 100 ms. At the end, the table
//! of the panel is printed as it shows the trials, with their timings.
//!
//! ```text
//! cargo run --release -p studio-app --example measure -- playback FILE [RUNS]
//! ```
//!
//! Playback in Analyze (any desktop with a GPU, not `--headless`): plays FILE
//! from its first picture RUNS times. For each run it prints how many
//! different pictures the window drew, the time between them, and whether
//! playback ended on the last picture. The draw time is the time when Slint
//! finished a frame. It is not the time when the display showed it.
//!
//! `--headless` before the mode runs the window on Slint's software renderer
//! without a display (for example while the screen is locked): the same app,
//! callbacks and engine processes, a 1280 x 900 window drawn into memory.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};
use studio_app::engine::ENGINE_NAME;
use studio_app::{AppWindow, JobView, Opening, StageState};

fn status(field: &str) -> String {
    fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with(field))
        .map_or_else(String::new, |l| {
            l.split_whitespace().skip(1).collect::<Vec<_>>().join(" ")
        })
}

fn write_y4m(path: &Path, width: usize, height: usize, frames: usize) -> std::io::Result<()> {
    let mut bytes =
        format!("YUV4MPEG2 W{width} H{height} F30000:1001 Ip A1:1 C420jpeg\n").into_bytes();
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    for f in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (w, h, offset) in [(width, height, 0), (cw, ch, 60), (cw, ch, 120)] {
            for y in 0..h {
                for x in 0..w {
                    bytes.push(u8::try_from(16 + (x + 2 * y + 3 * f + offset) % 220).unwrap_or(16));
                }
            }
        }
    }
    fs::write(path, bytes)
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    sorted
        .get(sorted.len().saturating_sub(1) * p / 100)
        .copied()
        .unwrap_or_default()
}

fn summary(times: &mut [Duration]) -> String {
    times.sort();
    format!(
        "p50 {:?}, p95 {:?}, max {:?}",
        percentile(times, 50),
        percentile(times, 95),
        times.last().copied().unwrap_or_default()
    )
}

/// Passes over every frame by default: the first fills the cache, the
/// others show whether memory keeps growing.
const PASSES: u32 = 4;

enum Phase {
    Poster(Instant),
    Step {
        pass: u32,
        frame: i32,
        asked: Instant,
        times: Vec<Duration>,
    },
    Encode(Instant),
}

/// One step of the script; `None` once it is over.
fn advance(
    phase: Phase,
    win: &AppWindow,
    (frames, passes): (i32, u32),
    out: &mut Vec<String>,
) -> Option<Phase> {
    match phase {
        Phase::Poster(started)
            if win.global::<studio_app::Playback>().get_state() == StageState::Picture =>
        {
            out.push(format!(
                "poster shown {:?} after launch (probe included); scale factor {}, picture area \
                 {}x{} px",
                started.elapsed(),
                win.window().scale_factor(),
                win.get_stage_px_width(),
                win.get_stage_px_height()
            ));
            win.global::<studio_app::Playback>().invoke_seek(0);
            Some(Phase::Step {
                pass: 1,
                frame: 0,
                asked: Instant::now(),
                times: Vec::new(),
            })
        }
        Phase::Step {
            pass,
            frame,
            asked,
            mut times,
        } if win
            .global::<studio_app::Playback>()
            .get_frame_text()
            .starts_with(&format!("{} / ", frame + 1)) =>
        {
            times.push(asked.elapsed());
            if frame + 1 < frames {
                win.global::<studio_app::Playback>().invoke_step(1);
                return Some(Phase::Step {
                    pass,
                    frame: frame + 1,
                    asked: Instant::now(),
                    times,
                });
            }
            out.push(format!(
                "pass {pass}: {} frames stepped, picture shown after {}; RSS {}, high-water {}",
                times.len(),
                summary(&mut times),
                status("VmRSS"),
                status("VmHWM")
            ));
            if pass < passes {
                win.global::<studio_app::Playback>().invoke_seek(0);
                return Some(Phase::Step {
                    pass: pass + 1,
                    frame: 0,
                    asked: Instant::now(),
                    times: Vec::new(),
                });
            }
            // Fast: the codec's quickest preset.
            win.invoke_priority_selected(0);
            win.invoke_encode_requested();
            Some(Phase::Encode(Instant::now()))
        }
        Phase::Encode(from) => {
            let running = matches!(win.get_job_view(), JobView::Running | JobView::Cancelling);
            if from.elapsed() > Duration::from_secs(1)
                && (!running || from.elapsed() > Duration::from_secs(20))
            {
                return None;
            }
            Some(Phase::Encode(from))
        }
        other => Some(other),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--headless") {
        args.remove(0);
        headless::install()?;
    }
    if args.first().is_some_and(|a| a == "concurrent") {
        return concurrent(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "compare") {
        return compare(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "experiment") {
        return experiment(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "playback") {
        return playback(&args[1..]);
    }
    let (size, frames, passes) = match args.as_slice() {
        [size, frames] => (size.clone(), frames.parse::<usize>()?, PASSES),
        [size, frames, passes] => (size.clone(), frames.parse()?, passes.parse()?),
        _ => ("640x360".to_owned(), 150, PASSES),
    };
    let (w, h) = size.split_once('x').ok_or("size is WIDTHxHEIGHT")?;
    let (w, h): (usize, usize) = (w.parse()?, h.parse()?);
    let scratch: PathBuf =
        std::env::temp_dir().join(format!("studio-measure-{}", std::process::id()));
    fs::create_dir_all(scratch.join("data"))?;
    let clip = scratch.join("clip.y4m");
    write_y4m(&clip, w, h, frames)?;

    let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.join("data"))) else {
        return Err("the scratch data folder is taken".into());
    };
    let studio = studio_app::build(*prepared, vec![clip])?;
    let out = Rc::new(RefCell::new(vec![format!(
        "clip {w}x{h}, {frames} frames 8-bit; scale factor {}; picture area {}x{} px",
        studio.window().window().scale_factor(),
        studio.window().get_stage_px_width(),
        studio.window().get_stage_px_height()
    )]));
    let lags = Arc::new(Mutex::new(Vec::<Duration>::new()));
    let posting = Arc::new(AtomicBool::new(false));

    let driver = Timer::default();
    let frames = i32::try_from(frames)?;
    let window = studio.window().as_weak();
    let phase = RefCell::new(Some(Phase::Poster(Instant::now())));
    let (log, flag) = (out.clone(), posting.clone());
    driver.start(TimerMode::Repeated, Duration::from_millis(1), move || {
        let Some(win) = window.upgrade() else { return };
        let Some(current) = phase.borrow_mut().take() else {
            return;
        };
        let next = advance(current, &win, (frames, passes), &mut log.borrow_mut());
        flag.store(matches!(next, Some(Phase::Encode(_))), Ordering::SeqCst);
        if next.is_none() {
            let _ = slint::quit_event_loop();
        }
        *phase.borrow_mut() = next;
    });

    let (store, flag) = (lags.clone(), posting.clone());
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let poster = std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            if !flag.load(Ordering::SeqCst) {
                continue;
            }
            let sent = Instant::now();
            let store = store.clone();
            let posted = slint::invoke_from_event_loop(move || {
                if let Ok(mut l) = store.lock() {
                    l.push(sent.elapsed());
                }
            });
            if posted.is_err() {
                break;
            }
        }
    });

    studio.run()?;
    done.store(true, Ordering::SeqCst);
    let _ = poster.join();
    let mut waits = lags.lock().map_or_else(|_| Vec::new(), |l| l.clone());
    let mut out = out.borrow_mut();
    out.push(format!(
        "while converting: {} closures posted every 20 ms waited {}; RSS high-water {}",
        waits.len(),
        summary(&mut waits),
        status("VmHWM")
    ));
    for line in out.iter() {
        println!("{line}");
    }
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

/// What the window drew during one playback.
#[derive(Default)]
struct Drawn {
    asked: bool,
    began: bool,
    /// Playback ended. The last picture can still wait for its draw.
    ended: bool,
    /// The slider position of each draw that showed another picture, and its time.
    pictures: Vec<(f32, Instant)>,
}

fn playback(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (file, runs) = match args {
        [file] => (file, 5),
        [file, runs] => (file, runs.parse::<usize>()?),
        _ => return Err("usage: measure playback FILE [RUNS]".into()),
    };
    // As the app does: Slint's own limits disable the planar playback.
    let mut settings = slint::wgpu_30::WGPUSettings::default();
    settings.power_preference = slint::wgpu_30::wgpu::PowerPreference::HighPerformance;
    settings.device_required_limits = slint::wgpu_30::wgpu::Limits::downlevel_defaults();
    slint::BackendSelector::new()
        .require_wgpu_30(slint::wgpu_30::WGPUConfiguration::Automatic(settings))
        .select()?;
    let scratch: PathBuf =
        std::env::temp_dir().join(format!("studio-measure-{}", std::process::id()));
    fs::create_dir_all(&scratch)?;
    let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.clone())) else {
        return Err("the scratch data folder is taken".into());
    };
    let studio = studio_app::build(*prepared, vec![fs::canonicalize(file)?])?;
    let drawn = Rc::new(RefCell::new(Drawn::default()));

    let driver = Timer::default();
    let (window, seen) = (studio.window().as_weak(), drawn.clone());
    let mut run = 0;
    driver.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        let Some(win) = window.upgrade() else { return };
        let picture = win.global::<studio_app::Playback>();
        let mut now = seen.borrow_mut();
        now.began |= now.asked && picture.get_playing();
        if picture.get_playing()
            || picture.get_state() != StageState::Picture
            || now.asked != now.began
        {
            return;
        }
        if now.began && !now.ended {
            now.ended = true;
            return;
        }
        if now.began {
            run += 1;
            println!(
                "run {run}: {}",
                cadence(&now.pictures, picture.get_frames())
            );
        }
        *now = Drawn::default();
        if run == runs {
            let _ = slint::quit_event_loop();
        } else if picture.get_position() > 0.0 {
            drop(now);
            picture.invoke_seek(0);
        } else if picture.get_can_play() {
            now.asked = true;
            studio_domain::zz("run", run as u64);
            drop(now);
            picture.invoke_play_pause();
        }
    });
    let window = studio.window().as_weak();
    studio.run_observed(move |_| {
        let Some(win) = window.upgrade() else { return };
        let mut drawn = drawn.borrow_mut();
        let at = win.global::<studio_app::Playback>().get_position();
        if drawn.asked && drawn.pictures.last().is_none_or(|(last, _)| *last < at) {
            drawn.pictures.push((at, Instant::now()));
        }
    })?;
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

fn cadence(pictures: &[(f32, Instant)], frames: i32) -> String {
    let mut gaps: Vec<Duration> = pictures.windows(2).map(|w| w[1].1 - w[0].1).collect();
    format!(
        "{} of {frames} pictures drawn in {:?}, {} apart; ended on output {}",
        pictures.len(),
        gaps.iter().sum::<Duration>(),
        summary(&mut gaps),
        pictures.last().map_or(0.0, |(at, _)| at + 1.0)
    )
}

/// Navigator moves timed while the clip converts.
const MOVES: u32 = 200;

/// Where the concurrent script is.
enum Step {
    /// Waiting for the clip to be read, then converts it.
    Ready,
    /// Converting; shows Analyze once a frame is under way.
    Converting(Instant),
    /// The restored stream is being read.
    Reading(Instant),
    /// Moving down the navigator: `n` moves done.
    Moving {
        n: u32,
        before: slint::SharedString,
        asked: Instant,
        times: Vec<Duration>,
        while_encoding: u32,
    },
    /// Waiting for the conversion to end.
    Draining(Instant),
}

/// Resident memory in KiB of `pid`, and of each engine process it started
/// by its role, from `ps`.
fn resident(pid: u32) -> (u64, Vec<(String, u64)>) {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,rss=,args="])
        .output()
    else {
        return (0, Vec::new());
    };
    let mut own = 0;
    let mut engines = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [p, parent, rss, program, rest @ ..] = words.as_slice() else {
            continue;
        };
        let number = |w: &str| w.parse::<u64>().unwrap_or(0);
        if number(p) == u64::from(pid) {
            own = number(rss);
        } else if number(parent) == u64::from(pid) && program.contains(ENGINE_NAME) {
            let role = rest.first().copied().unwrap_or("?");
            engines.push((format!("{role} {p}"), number(rss)));
        }
    }
    (own, engines)
}

#[allow(clippy::too_many_lines)] // one script, read top to bottom
fn concurrent(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use slint::ComponentHandle as _;
    use studio_app::journal::{
        self, JournalDocument, JournalOrigin, JournalView, JournalWorkspace,
    };
    use studio_app::{Analysis, AnalysisState, NavStep};
    use studio_domain::job::WirePath;

    let (size, frames, obus) = match args {
        [size, frames, obus] => (
            size.clone(),
            frames.parse::<usize>()?,
            obus.parse::<usize>()?,
        ),
        _ => ("640x360".to_owned(), 300, 200_000),
    };
    let (w, h) = size.split_once('x').ok_or("size is WIDTHxHEIGHT")?;
    let (w, h): (usize, usize) = (w.parse()?, h.parse()?);
    let scratch: PathBuf =
        std::env::temp_dir().join(format!("studio-measure-{}", std::process::id()));
    fs::create_dir_all(scratch.join("data"))?;
    let clip = scratch.join("clip.y4m");
    write_y4m(&clip, w, h, frames)?;
    // Annex B: a one-byte length, then a temporal delimiter header.
    let stream = scratch.join("stream.obu");
    fs::write(&stream, [0x01_u8, 0x08].repeat(obus))?;
    let saved = journal::Journal {
        exports: studio_app::export_jobs::ExportJobs::default(),
        earlier_metrics: Vec::new(),
        staged: Vec::new(),
        workbench: None,
        reduce_motion: None,
        version: journal::VERSION,
        next_id: 1,
        settings: studio_app::state::INITIAL_SETTINGS.into(),
        items: Vec::new(),
        view: JournalView {
            experiment: None,
            curves: None,
            workspace: JournalWorkspace::Encode,
            shown_document: 0,
            documents: vec![JournalDocument {
                source: WirePath::from_path(&stream),
                origin: JournalOrigin::File,
                read: None,
            }],
            comparison: None,
            investigation: studio_app::investigation::Record::default(),
            metrics: None,
            layout: studio_app::analysis::Layout::default(),
        },
    };
    fs::write(
        scratch.join("data").join(journal::FILE_NAME),
        journal::encode(&saved)?,
    )?;

    let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.join("data"))) else {
        return Err("the scratch data folder is taken".into());
    };
    let studio = studio_app::build(*prepared, vec![clip])?;
    let out = Rc::new(RefCell::new(vec![format!(
        "clip {w}x{h}, {frames} frames 8-bit; stream of {obus} OBUs ({} bytes); scale factor {}",
        obus * 2,
        studio.window().window().scale_factor()
    )]));
    let lags = Arc::new(Mutex::new(Vec::<Duration>::new()));
    let peaks = Arc::new(Mutex::new((0_u64, Vec::<(String, u64)>::new())));
    let posting = Arc::new(AtomicBool::new(false));

    let driver = Timer::default();
    let window = studio.window().as_weak();
    let script = RefCell::new(Some(Step::Ready));
    let (log, flag) = (out.clone(), posting.clone());
    driver.start(TimerMode::Repeated, Duration::from_millis(1), move || {
        let Some(win) = window.upgrade() else { return };
        let Some(current) = script.borrow_mut().take() else {
            return;
        };
        let analysis = win.global::<Analysis>();
        let encoding = matches!(win.get_job_view(), JobView::Running | JobView::Cancelling);
        let logged = log.borrow().len();
        let next = match current {
            Step::Ready if win.get_can_encode() => {
                win.invoke_priority_selected(0);
                win.invoke_encode_requested();
                flag.store(true, Ordering::SeqCst);
                Some(Step::Converting(Instant::now()))
            }
            Step::Converting(from) if encoding && win.get_progress_known() => {
                log.borrow_mut().push(format!(
                    "first frame counted {:?} after Convert",
                    from.elapsed()
                ));
                win.invoke_workspace_chosen(1);
                Some(Step::Reading(Instant::now()))
            }
            // A key before the first page answered only asks for it again.
            Step::Reading(from)
                if analysis.get_state() == AnalysisState::Open && analysis.get_total_rows() > 0 =>
            {
                log.borrow_mut().push(format!(
                    "stream read while converting: first rows shown {:?} after Analyze ({}); \
                     encoder still running: {encoding}",
                    from.elapsed(),
                    analysis.get_summary_line()
                ));
                let (before, asked) = (analysis.get_selected_line(), Instant::now());
                analysis.invoke_move(NavStep::Down);
                Some(Step::Moving {
                    n: 0,
                    before,
                    asked,
                    times: Vec::new(),
                    while_encoding: u32::from(encoding),
                })
            }
            Step::Moving {
                n,
                before,
                asked,
                mut times,
                while_encoding,
            } if analysis.get_selected_line() != before => {
                times.push(asked.elapsed());
                if n + 1 < MOVES {
                    // The move is handled inside the call when its row is
                    // there; the next tick sees it (1 ms timer).
                    let (before, asked) = (analysis.get_selected_line(), Instant::now());
                    analysis.invoke_move(NavStep::Down);
                    Some(Step::Moving {
                        n: n + 1,
                        before,
                        asked,
                        times,
                        while_encoding: while_encoding + u32::from(encoding),
                    })
                } else {
                    log.borrow_mut().push(format!(
                        "{} navigator moves ({while_encoding} while the encoder ran) shown \
                         after {}",
                        times.len(),
                        summary(&mut times)
                    ));
                    Some(Step::Draining(Instant::now()))
                }
            }
            Step::Draining(from) if !encoding || from.elapsed() > Duration::from_secs(120) => {
                log.borrow_mut().push(format!(
                    "conversion {}",
                    if encoding {
                        "still running; stopped waiting"
                    } else {
                        "ended"
                    }
                ));
                None
            }
            other => Some(other),
        };
        for line in &log.borrow()[logged..] {
            eprintln!("{line}");
        }
        if next.is_none() {
            flag.store(false, Ordering::SeqCst);
            let _ = slint::quit_event_loop();
        }
        *script.borrow_mut() = next;
    });

    let (store, flag, high) = (lags.clone(), posting.clone(), peaks.clone());
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let poster = std::thread::spawn(move || {
        let mut tick = 0_u32;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            if !flag.load(Ordering::SeqCst) {
                continue;
            }
            tick += 1;
            if tick.is_multiple_of(5) {
                let (own, children) = resident(std::process::id());
                if let Ok(mut peak) = high.lock() {
                    peak.0 = peak.0.max(own);
                    for (engine, rss) in children {
                        match peak.1.iter_mut().find(|(e, _)| *e == engine) {
                            Some(seen) => seen.1 = seen.1.max(rss),
                            None => peak.1.push((engine, rss)),
                        }
                    }
                }
            }
            let sent = Instant::now();
            let store = store.clone();
            let posted = slint::invoke_from_event_loop(move || {
                if let Ok(mut l) = store.lock() {
                    l.push(sent.elapsed());
                }
            });
            if posted.is_err() {
                break;
            }
        }
    });

    studio.run()?;
    done.store(true, Ordering::SeqCst);
    let _ = poster.join();
    let mut waits = lags.lock().map_or_else(|_| Vec::new(), |l| l.clone());
    let mut out = out.borrow_mut();
    out.push(format!(
        "while converting and inspecting: {} closures posted every 20 ms waited {}",
        waits.len(),
        summary(&mut waits)
    ));
    if let Ok(peak) = peaks.lock() {
        out.push(format!(
            "resident memory high-water (sampled every 100 ms): app {} KiB; engine processes \
             {:?} (role pid, KiB)",
            peak.0, peak.1
        ));
    }
    for line in out.iter() {
        println!("{line}");
    }
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

/// Where the comparison script is.
enum Compared {
    /// Waiting for the clips to be read, then converts them.
    Ready,
    /// The first clip converts.
    Converting,
    /// Compare with Source was asked for.
    Pairing(Instant),
    /// Stepping through the rows of one view.
    Stepping {
        round: u32,
        view: i32,
        /// Steps done in this view.
        n: i32,
        /// The row asked for and when. `None` after a change of view.
        asked: Option<(i32, Instant)>,
    },
    /// Switching workspaces while the encoder runs: `n` switches done, the
    /// time from each switch until the next frame was drawn, and the switch
    /// that waits for its frame: when it was asked and the frame count then.
    Switching {
        n: u32,
        times: Vec<Duration>,
        asked: Option<(Instant, u64)>,
    },
    /// Open in Analyze from Compare was asked for this output at this time.
    Analyzing { output: String, at: Instant },
    /// Compare was shown again at this time and frame count.
    Returning(Instant, u64),
    /// Cancel was asked for at this time.
    Cancelling(Instant),
    /// Compare was left.
    Left(Instant),
}

/// Workspace switches timed while the encoder runs.
const SWITCHES: u32 = 30;

/// The step times of the comparison script.
#[derive(Default)]
struct StepTimes {
    busy: Vec<Duration>,
    idle: Vec<Duration>,
}

#[allow(clippy::too_many_lines)] // one script, read top to bottom
fn compare(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use slint::{ComponentHandle as _, Model as _};
    use studio_app::{ComparePictures, Comparison, TimelineUi};

    let (size, frames) = match args {
        [size, frames] => (size.clone(), frames.parse::<usize>()?),
        _ => ("1280x720".to_owned(), 30),
    };
    let (w, h) = size.split_once('x').ok_or("size is WIDTHxHEIGHT")?;
    let (w, h): (usize, usize) = (w.parse()?, h.parse()?);
    let scratch: PathBuf =
        std::env::temp_dir().join(format!("studio-measure-{}", std::process::id()));
    fs::create_dir_all(scratch.join("data"))?;
    let (first, second) = (scratch.join("first.y4m"), scratch.join("second.y4m"));
    write_y4m(&first, w, h, frames)?;
    write_y4m(&second, w, h, frames * 4)?;

    let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.join("data"))) else {
        return Err("the scratch data folder is taken".into());
    };
    let studio = studio_app::build(*prepared, vec![first, second])?;
    let frames_seen = if headless::installed() {
        "after each draw of the headless loop"
    } else {
        "from the renderer when supported"
    };
    let out = Rc::new(RefCell::new(vec![format!(
        "clips {w}x{h} 8-bit, {frames} and {} frames; scale factor {}; frames seen: {frames_seen}",
        frames * 4,
        studio.window().window().scale_factor()
    )]));
    let lags = Arc::new(Mutex::new(StepTimes::default()));
    // The app, and each engine process by role and process ID, in KiB.
    let peaks = Arc::new(Mutex::new((0_u64, Vec::<(String, u64)>::new())));
    let posting = Arc::new(AtomicBool::new(false));
    let encoder = Arc::new(AtomicBool::new(false));

    let driver = Timer::default();
    let window = studio.window().as_weak();
    let script = RefCell::new(Some(Compared::Ready));
    let times = RefCell::new(StepTimes::default());
    let before = RefCell::new(Vec::<String>::new());
    let (log, flag, busy, high) = (out.clone(), posting.clone(), encoder.clone(), peaks.clone());
    driver.start(TimerMode::Repeated, Duration::from_millis(1), move || {
        let Some(win) = window.upgrade() else { return };
        let Some(current) = script.borrow_mut().take() else {
            return;
        };
        let area = win.global::<ComparePictures>();
        let encoding = matches!(win.get_job_view(), JobView::Running | JobView::Cancelling);
        busy.store(encoding, Ordering::SeqCst);
        let shown = area.get_available()
            && area.get_state() == StageState::Picture
            && area.get_message().is_empty();
        let logged = log.borrow().len();
        let next = match current {
            Compared::Ready if win.get_can_encode() => {
                win.invoke_priority_selected(0);
                win.invoke_encode_requested();
                Some(Compared::Converting)
            }
            Compared::Converting => {
                win.invoke_row_selected(0);
                if win.get_can_compare_result() {
                    let (own, engines) = resident(std::process::id());
                    log.borrow_mut().push(format!(
                        "before Compare: app {own} KiB; engine processes {engines:?}; encoder \
                         running: {encoding}"
                    ));
                    *before.borrow_mut() = engines.into_iter().map(|(name, _)| name).collect();
                    win.invoke_compare_result_requested();
                    flag.store(true, Ordering::SeqCst);
                    Some(Compared::Pairing(Instant::now()))
                } else {
                    Some(Compared::Converting)
                }
            }
            Compared::Pairing(from) if shown => {
                log.borrow_mut().push(format!(
                    "first pictures of {} rows shown {:?} after Compare with Source; encoder \
                     running: {encoding}",
                    area.get_rows(),
                    from.elapsed()
                ));
                Some(Compared::Stepping {
                    round: 0,
                    view: 0,
                    n: 0,
                    asked: None,
                })
            }
            Compared::Stepping {
                round,
                view,
                n,
                asked,
            } if shown && asked.is_none_or(|(row, _)| area.get_row() == row) => {
                if let Some((_, at)) = asked {
                    let mut times = times.borrow_mut();
                    if encoding {
                        times.busy.push(at.elapsed());
                    } else {
                        times.idle.push(at.elapsed());
                    }
                }
                let (rows, views) = (
                    area.get_rows(),
                    i32::try_from(area.get_mode_labels().row_count()).unwrap_or(1),
                );
                if n < rows {
                    // The last row steps back to the first one.
                    let row = (area.get_row() + 1) % rows;
                    area.invoke_seek(row);
                    Some(Compared::Stepping {
                        round,
                        view,
                        n: n + 1,
                        asked: Some((row, Instant::now())),
                    })
                } else if view + 1 < views {
                    area.invoke_choose_mode(view + 1);
                    Some(Compared::Stepping {
                        round,
                        view: view + 1,
                        n: 0,
                        asked: None,
                    })
                } else if round == 0 && encoding {
                    Some(Compared::Switching {
                        n: 0,
                        times: Vec::new(),
                        asked: None,
                    })
                } else if encoding || round == 0 {
                    // Again, until one round ran with the encoder idle.
                    area.invoke_choose_mode(0);
                    Some(Compared::Stepping {
                        round: round + u32::from(!encoding),
                        view: 0,
                        n: 0,
                        asked: None,
                    })
                } else {
                    let (own, engines) = resident(std::process::id());
                    log.borrow_mut().push(format!(
                        "in Compare after the steps: app {own} KiB; engine processes {engines:?}"
                    ));
                    win.invoke_workspace_chosen(0);
                    Some(Compared::Left(Instant::now()))
                }
            }
            Compared::Switching {
                n,
                mut times,
                asked: Some((at, frame)),
            } => {
                // The frame that the switch asked for is drawn.
                let next = match drawn::after(frame) {
                    Some(drawn) => {
                        times.push(drawn - at);
                        None
                    }
                    None => Some((at, frame)),
                };
                Some(Compared::Switching {
                    n: n + u32::from(next.is_none()),
                    times,
                    asked: next,
                })
            }
            Compared::Switching {
                n,
                times,
                asked: None,
            } if n < SWITCHES => {
                // Analyze, Compare, Encode, and again.
                let asked = Some((Instant::now(), drawn::frames()));
                win.invoke_workspace_chosen([1, 2, 0][n as usize % 3]);
                Some(Compared::Switching { n, times, asked })
            }
            Compared::Switching { mut times, .. } => {
                log.borrow_mut().push(format!(
                    "workspace switches while the encoder ran, each until the next frame was \
                     drawn: {} switches, {}; encoder running: {encoding}",
                    times.len(),
                    summary(&mut times)
                ));
                win.invoke_workspace_chosen(2);
                let label = win.global::<Comparison>().get_b_actions().analyze_text;
                let output = label
                    .strip_prefix("Open ")
                    .and_then(|rest| rest.strip_suffix(" in Analyze"))
                    .unwrap_or_default()
                    .to_owned();
                let at = Instant::now();
                win.global::<Comparison>().invoke_analyze(1);
                Some(Compared::Analyzing { output, at })
            }
            Compared::Analyzing { output, at }
                if !output.is_empty()
                    && win
                        .global::<TimelineUi>()
                        .get_selection_detail()
                        .contains(output.as_str()) =>
            {
                log.borrow_mut().push(format!(
                    "Open in Analyze from Compare: {output} selected in Analyze {:?} after the \
                     request; encoder running: {encoding}",
                    at.elapsed()
                ));
                let asked = (Instant::now(), drawn::frames());
                win.invoke_workspace_chosen(2);
                Some(Compared::Returning(asked.0, asked.1))
            }
            Compared::Analyzing { output, at } if at.elapsed() > Duration::from_secs(120) => {
                log.borrow_mut().push(format!(
                    "Open in Analyze from Compare: {output:?} was not selected in 120 s"
                ));
                None
            }
            Compared::Returning(at, frame) => match drawn::after(frame) {
                Some(drawn) => {
                    log.borrow_mut().push(format!(
                        "the way back to Compare: the next frame was drawn {:?} after the \
                         switch",
                        drawn - at
                    ));
                    win.invoke_cancel_requested();
                    Some(Compared::Cancelling(Instant::now()))
                }
                None => Some(Compared::Returning(at, frame)),
            },
            // The job of the second clip reports its end in Jobs.
            Compared::Cancelling(from)
                if win.get_jobs().iter().any(|job| {
                    job.kind == "Convert"
                        && job.name.starts_with("second")
                        && !matches!(job.state.as_str(), "Queued" | "Running" | "Cancelling")
                }) =>
            {
                let state = win
                    .get_jobs()
                    .iter()
                    .find(|job| job.kind == "Convert" && job.name.starts_with("second"))
                    .map_or_else(String::new, |job| job.state.to_string());
                log.borrow_mut().push(format!(
                    "Cancel: the job reported its end ({state}) {:?} after the request",
                    from.elapsed()
                ));
                area.invoke_choose_mode(0);
                Some(Compared::Stepping {
                    round: 1,
                    view: 0,
                    n: 0,
                    asked: None,
                })
            }
            Compared::Left(from) if from.elapsed() > Duration::from_secs(3) => {
                let (own, engines) = resident(std::process::id());
                let started: Vec<_> = high.lock().map_or_else(
                    |_| Vec::new(),
                    |peak| {
                        peak.1
                            .iter()
                            .filter(|(name, _)| !before.borrow().contains(name))
                            .cloned()
                            .collect()
                    },
                );
                log.borrow_mut().push(format!(
                    "engine processes started for Compare, with their high-water: {started:?}"
                ));
                log.borrow_mut().push(format!(
                    "3 s after Compare was left: app {own} KiB; engine processes {engines:?}"
                ));
                None
            }
            other => Some(other),
        };
        for line in &log.borrow()[logged..] {
            eprintln!("{line}");
        }
        if next.is_none() {
            flag.store(false, Ordering::SeqCst);
            let mut times = times.borrow_mut();
            log.borrow_mut().push(format!(
                "rows shown while the encoder ran: {} steps, {}",
                times.busy.len(),
                summary(&mut times.busy)
            ));
            log.borrow_mut().push(format!(
                "rows shown with the encoder idle: {} steps, {}",
                times.idle.len(),
                summary(&mut times.idle)
            ));
            let _ = slint::quit_event_loop();
        }
        *script.borrow_mut() = next;
    });

    let (store, flag, busy, high) = (
        lags.clone(),
        posting.clone(),
        encoder.clone(),
        peaks.clone(),
    );
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let poster = std::thread::spawn(move || {
        let mut tick = 0_u32;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            if !flag.load(Ordering::SeqCst) {
                continue;
            }
            tick += 1;
            if tick.is_multiple_of(5) {
                let (own, children) = resident(std::process::id());
                if let Ok(mut peak) = high.lock() {
                    peak.0 = peak.0.max(own);
                    for (engine, rss) in children {
                        match peak.1.iter_mut().find(|(e, _)| *e == engine) {
                            Some(seen) => seen.1 = seen.1.max(rss),
                            None => peak.1.push((engine, rss)),
                        }
                    }
                }
            }
            let (sent, encoding) = (Instant::now(), busy.load(Ordering::SeqCst));
            let store = store.clone();
            let posted = slint::invoke_from_event_loop(move || {
                if let Ok(mut times) = store.lock() {
                    if encoding {
                        times.busy.push(sent.elapsed());
                    } else {
                        times.idle.push(sent.elapsed());
                    }
                }
            });
            if posted.is_err() {
                break;
            }
        }
    });

    studio.run_observed(|_| drawn::frame())?;
    done.store(true, Ordering::SeqCst);
    let _ = poster.join();
    let mut out = out.borrow_mut();
    if let Ok(mut waits) = lags.lock() {
        out.push(format!(
            "closures posted every 20 ms while Compare stepped: {} with the encoder running \
             waited {}; {} with the encoder idle waited {}",
            waits.busy.len(),
            summary(&mut waits.busy),
            waits.idle.len(),
            summary(&mut waits.idle)
        ));
    }
    if let Ok(peak) = peaks.lock() {
        out.push(format!(
            "resident memory high-water while Compare was shown (sampled every 100 ms): app \
             {} KiB",
            peak.0
        ));
    }
    for line in out.iter() {
        println!("{line}");
    }
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

/// What the event loop did while the closures waited.
#[derive(Default)]
struct ExperimentWaits {
    encoding: Vec<Duration>,
    measuring: Vec<Duration>,
}

#[allow(clippy::too_many_lines)] // one script, read top to bottom
fn experiment(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use slint::Model as _;
    use std::sync::atomic::AtomicU8;

    let (size, frames) = match args {
        [size, frames] => (size.clone(), frames.parse::<usize>()?),
        _ => ("1280x720".to_owned(), 30),
    };
    let (w, h) = size.split_once('x').ok_or("size is WIDTHxHEIGHT")?;
    let (w, h): (usize, usize) = (w.parse()?, h.parse()?);
    let scratch: PathBuf =
        std::env::temp_dir().join(format!("studio-measure-{}", std::process::id()));
    fs::create_dir_all(scratch.join("data"))?;
    let clip = scratch.join("clip.y4m");
    write_y4m(&clip, w, h, frames)?;
    let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.join("data"))) else {
        return Err("the scratch data folder is taken".into());
    };
    let studio = studio_app::build(*prepared, vec![clip])?;
    let out = Rc::new(RefCell::new(vec![format!(
        "clip {w}x{h} 8-bit, {frames} frames; scale factor {}",
        studio.window().window().scale_factor()
    )]));
    let waits = Arc::new(Mutex::new(ExperimentWaits::default()));
    let peaks = Arc::new(Mutex::new((0_u64, Vec::<(String, u64)>::new())));
    // 0 idle, 1 a trial encodes, 2 Studio measures a trial.
    let phase = Arc::new(AtomicU8::new(0));
    let started = Rc::new(RefCell::new(None::<Instant>));

    let driver = Timer::default();
    let window = studio.window().as_weak();
    let (log, now_phase, began) = (out.clone(), phase.clone(), started.clone());
    driver.start(TimerMode::Repeated, Duration::from_millis(5), move || {
        let Some(win) = window.upgrade() else { return };
        let panel = win.global::<studio_app::Experiment>();
        let summary = panel.get_summary().to_string();
        let encoding = matches!(win.get_job_view(), JobView::Running | JobView::Cancelling);
        let measuring = summary.contains("measures");
        now_phase.store(
            if encoding {
                1
            } else if measuring {
                2
            } else {
                0
            },
            Ordering::SeqCst,
        );
        let mut began = began.borrow_mut();
        match *began {
            None if win.get_can_encode() => {
                win.invoke_experiment_requested();
                panel.invoke_edited("24, 32, 40".into(), "8, 10".into());
                let at = Instant::now();
                panel.invoke_queue();
                log.borrow_mut().push(format!(
                    "Queue of 6 trials on the event loop: {:?}",
                    at.elapsed()
                ));
                *began = Some(Instant::now());
            }
            Some(from)
                if summary.contains("0 wait or run") && !measuring && {
                    // Every completed trial has its measurement or says why not.
                    panel.get_rows().iter().all(|row| row.coverage != "Not yet")
                } =>
            {
                log.borrow_mut().push(format!(
                    "all trials encoded and measured {:?} after Queue",
                    from.elapsed()
                ));
                log.borrow_mut().push(summary);
                for row in panel.get_rows().iter() {
                    log.borrow_mut().push(format!(
                        "trial {} crf {} preset {}: {}; {}; PSNR {} dB; {}; {} {}",
                        row.trial,
                        row.crf,
                        row.preset,
                        row.status,
                        row.size,
                        row.quality,
                        row.coverage,
                        row.timing,
                        row.rank
                    ));
                }
                let _ = slint::quit_event_loop();
            }
            _ => {}
        }
    });

    let (store, when, high) = (waits.clone(), phase.clone(), peaks.clone());
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let poster = std::thread::spawn(move || {
        let mut tick = 0_u32;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            tick += 1;
            if tick.is_multiple_of(5) {
                let (own, children) = resident(std::process::id());
                if let Ok(mut peak) = high.lock() {
                    peak.0 = peak.0.max(own);
                    for (engine, rss) in children {
                        match peak.1.iter_mut().find(|(e, _)| *e == engine) {
                            Some(seen) => seen.1 = seen.1.max(rss),
                            None => peak.1.push((engine, rss)),
                        }
                    }
                }
            }
            let (sent, phase) = (Instant::now(), when.load(Ordering::SeqCst));
            if phase == 0 {
                continue;
            }
            let store = store.clone();
            let posted = slint::invoke_from_event_loop(move || {
                if let Ok(mut times) = store.lock() {
                    if phase == 1 {
                        times.encoding.push(sent.elapsed());
                    } else {
                        times.measuring.push(sent.elapsed());
                    }
                }
            });
            if posted.is_err() {
                break;
            }
        }
    });

    studio.run()?;
    done.store(true, Ordering::SeqCst);
    let _ = poster.join();
    let mut out = out.borrow_mut();
    if let Ok(mut waits) = waits.lock() {
        out.push(format!(
            "closures posted every 20 ms: {} while a trial encoded waited {}; {} while Studio \
             measured a trial waited {}",
            waits.encoding.len(),
            summary(&mut waits.encoding),
            waits.measuring.len(),
            summary(&mut waits.measuring)
        ));
    }
    if let Ok(peak) = peaks.lock() {
        out.push(format!(
            "resident memory high-water (sampled every 100 ms): app {} KiB; engine processes \
             {:?}",
            peak.0, peak.1
        ));
    }
    for line in out.iter() {
        println!("{line}");
    }
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

/// The frames the window drew, counted on the UI thread: by the headless
/// loop after each draw, or by the renderer's notifier in a real window.
mod drawn {
    use std::cell::Cell;
    use std::time::Instant;

    thread_local! {
        static DRAWN: Cell<(u64, Option<Instant>)> = const { Cell::new((0, None)) };
    }

    /// Counts one drawn frame, now.
    pub fn frame() {
        DRAWN.with(|drawn| drawn.set((drawn.get().0 + 1, Some(Instant::now()))));
    }

    /// The number of frames drawn so far.
    pub fn frames() -> u64 {
        DRAWN.with(|drawn| drawn.get().0)
    }

    /// When the last frame was drawn, if a frame was drawn after `count`.
    pub fn after(count: u64) -> Option<Instant> {
        DRAWN.with(|drawn| match drawn.get() {
            (now, at) if now > count => at,
            _ => None,
        })
    }
}

/// A display-less platform: Slint's software renderer drawing into memory,
/// and an event loop that runs posted closures and timers.
mod headless {
    use std::rc::Rc;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Duration;

    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
    use slint::{EventLoopError, PhysicalSize, PlatformError, Rgb565Pixel};

    enum Message {
        Run(Box<dyn FnOnce() + Send>),
        Quit,
    }

    struct Proxy(Sender<Message>);

    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), EventLoopError> {
            self.0
                .send(Message::Quit)
                .map_err(|_| EventLoopError::EventLoopTerminated)
        }

        fn invoke_from_event_loop(
            &self,
            event: Box<dyn FnOnce() + Send>,
        ) -> Result<(), EventLoopError> {
            self.0
                .send(Message::Run(event))
                .map_err(|_| EventLoopError::EventLoopTerminated)
        }
    }

    struct Headless {
        window: Rc<MinimalSoftwareWindow>,
        sender: Sender<Message>,
        receiver: Receiver<Message>,
    }

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.window.clone())
        }

        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy(self.sender.clone())))
        }

        fn run_event_loop(&self) -> Result<(), PlatformError> {
            let size = PhysicalSize::new(1280, 900);
            self.window.set_size(size);
            let mut pixels = vec![Rgb565Pixel::default(); 1280 * 900];
            loop {
                slint::platform::update_timers_and_animations();
                if self.window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, 1280);
                }) {
                    super::drawn::frame();
                }
                // Wake for the next timer, or at once for a posted closure.
                let wait = slint::platform::duration_until_next_timer_update()
                    .unwrap_or(Duration::from_millis(100));
                match self.receiver.recv_timeout(wait) {
                    Ok(Message::Run(event)) => event(),
                    Ok(Message::Quit) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }

    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Whether [`install`] made this platform the platform of the process.
    pub fn installed() -> bool {
        INSTALLED.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn install() -> Result<(), PlatformError> {
        INSTALLED.store(true, std::sync::atomic::Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            window: MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer),
            sender,
            receiver,
        }))
        .map_err(|e| PlatformError::Other(e.to_string()))
    }
}
