// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c14-trace-pair in the running window.

use super::*;
use studio_app::decisions::pair::Cursor;
use studio_app::session::ExperimentInput;
use studio_domain::compare::StreamInput;
use studio_domain::trace::pair::PairId;

fn captures(rig: &mut Rig, scratch: &Scratch, depth: u8) -> (PairId, [StreamInput; 2]) {
    let tag = if depth == 8 { "420" } else { "420p10" };
    let mut bytes = format!("YUV4MPEG2 W64 H64 F30000:1001 Ip A1:1 C{tag}\nFRAME\n").into_bytes();
    for (p, n) in [(0_u16, 64), (1, 32), (2, 32)] {
        for y in 0..n {
            for x in 0..n {
                let v = (37 * x + 11 * y + 101 * p) % (1 << depth);
                bytes.extend_from_slice(&v.to_le_bytes()[..if depth == 8 { 1 } else { 2 }]);
            }
        }
    }
    let path = scratch.media(&format!("pair-{depth}.y4m"));
    fs::write(&path, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
    rig.dispatch(Intent::FilesOpened(vec![path]));
    rig.settle("trial input", |s| {
        s.state()
            .items()
            .iter()
            .all(|i| i.state() != ItemState::Probing)
    });
    rig.dispatch(Intent::RowSelected(0));
    enable_mode_trials(rig);
    rig.dispatch(Intent::TraceEdited(Some(whole_frames(1))));
    let (tx, rx) = mpsc::channel();
    studio_app::bind_experiment(&rig.window, move |input| {
        tx.send(input).unwrap_or_else(|e| unreachable!("{e}"));
    });
    let send = |rig: &mut Rig| {
        for input in rx.try_iter() {
            rig.session.experiment_input(input, Instant::now());
        }
        studio_app::render_experiment(&rig.window, &rig.session);
    };
    rig.session
        .experiment_input(ExperimentInput::Show, Instant::now());
    let panel = rig.window.global::<studio_app::Experiment>();
    panel.invoke_edited("22,44".into(), "9".into());
    panel.invoke_queue();
    send(rig);
    rig.settle_for("measured trials", JOB_TIMEOUT, |s| {
        s.experiment()
            .experiment()
            .is_some_and(|e| e.trials.iter().all(|t| t.metrics.is_some()))
    });
    let window = rig.window.clone_strong();
    let panel = window.global::<studio_app::Experiment>();
    panel.invoke_select(0);
    send(rig);
    assert!(panel.get_can_trace() && !panel.get_can_pair());
    panel.invoke_pick_trace_a();
    send(rig);
    assert!(panel.get_trace_a() && !panel.get_can_pair());
    panel.invoke_select(1);
    send(rig);
    assert!(panel.get_can_pair());
    panel.invoke_pair_trace_b();
    send(rig);
    assert!(!panel.get_shown());
    rig.settle("verified trials", ready);
    let id = rig
        .session
        .decisions()
        .pair()
        .unwrap_or_else(|| unreachable!())
        .summary
        .id;
    let e = rig
        .session
        .experiment()
        .experiment()
        .unwrap_or_else(|| unreachable!());
    (
        id,
        [0, 1].map(|i| {
            e.trials[i]
                .result()
                .cloned()
                .unwrap_or_else(|| unreachable!())
        }),
    )
}

fn ready(s: &Session) -> bool {
    s.decisions()
        .pair()
        .is_some_and(studio_app::decisions::pair::Browser::ready)
}

pub(super) fn paired_decisions(rig: &mut Rig, scratch: &Scratch, depth: u8) {
    let (id, streams) = captures(rig, scratch, depth);
    rig.session.decisions_input(Input::Close, Instant::now());
    assert!(!rig.session.decisions().is_open());
    rig.session
        .inspect_pair(id, streams.clone(), Cursor::default());
    rig.session.decisions_input(Input::Close, Instant::now());
    assert!(!rig.session.decisions().is_open());
    rig.session
        .inspect_pair(id, streams.clone(), Cursor::default());
    rig.settle("both verified runs", ready);
    let (event, winners, rate, pruned) = if depth == 8 {
        (100, [893, 892], "−59125", 461)
    } else {
        (39, [1541, 1307], "−536", 237)
    };
    // The first event is the frame. The next one is its superblock.
    rig.global().invoke_select(2, event - 2);
    rig.settle("the D67 trial", ready);
    rig.global().invoke_step_match(1);
    rig.settle("the other D67 trial", ready);
    let report = rig.global().get_explanation().to_string();
    for value in [
        "Selected → Rejected",
        "in units of 2^-8) bits, estimated",
        "Approximate deadzone",
        "CRF 22",
        "CRF 44",
        "Trial 1 · PSNR",
        "Trial 2 · PSNR",
        "D67_PRED",
        rate,
    ] {
        assert!(report.contains(value), "{value} missing from {report}");
    }
    assert!(rig.session.investigation_report().contains(&report));
    for n in winners {
        assert!(report.contains(&format!("Event {n} ·")));
    }
    rig.global().invoke_set_kind("mode_trials".into(), false);
    rig.settle("hidden event", |s| s.decisions().notice().is_some());
    assert_eq!(rig.global().get_explanation(), "");
    rig.global().invoke_set_kind("mode_trials".into(), true);
    rig.settle("restored event", ready);
    assert_eq!(rig.global().get_explanation(), report);
    round_trip(rig, scratch, &format!("trials-{depth}"));
    #[cfg(unix)]
    changed_alias(rig, &streams, &report);
    follow_outputs(rig, &streams, &report);
    rejected_output(rig, &streams, &report);
    compare_outputs(rig, &streams, &report);
    let unmatched = if depth == 8 { 447 } else { 82 };
    rig.global().invoke_select(2, unmatched - 2);
    rig.settle("trial without a counterpart", ready);
    let unknown = rig.global().get_explanation();
    assert!(unknown.contains("The reason is unknown."), "{unknown}");
    assert!(unknown.contains("Approximate deadzone"), "{unknown}");
    assert!(unknown.contains("Selected. The least cost"), "{unknown}");
    assert!(!unknown.contains("Rate change"));
    assert!(
        rig.session
            .investigation_report()
            .contains(unknown.as_str())
    );
    rig.global().invoke_select(2, pruned - 2);
    rig.settle("the partition trial", ready);
    rig.global().invoke_step_match(2);
    rig.settle("the early exit", ready);
    let report = rig.global().get_explanation();
    assert!(report.contains("Pruned → Not tried"), "{report}");
    assert!(report.contains("unsplit cost"));
    let cursor = rig
        .session
        .decisions()
        .pair()
        .unwrap_or_else(|| unreachable!())
        .cursor;
    rig.global().invoke_close();
    rig.settle("dismiss", |s| !s.decisions().is_open());
    invalidated(rig, id, &streams, cursor);
}

fn follow_outputs(rig: &mut Rig, streams: &[StreamInput; 2], report: &str) {
    for b in [false, true] {
        let expected = streams[usize::from(b)]
            .encode
            .as_ref()
            .and_then(|e| e.file.as_ref())
            .unwrap_or_else(|| unreachable!());
        let page = rig
            .session
            .decisions()
            .pair()
            .and_then(|pair| pair.page.as_ref())
            .unwrap_or_else(|| unreachable!());
        let offset = if b {
            page.other.and_then(|c| c.bytes)
        } else {
            page.coding.bytes
        }
        .unwrap_or_else(|| unreachable!())
        .offset;
        rig.global().invoke_analyze_side(b);
        rig.settle("verified output", Session::can_return_to_pair);
        let document = rig
            .session
            .analysis()
            .shown()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(document.digest(), Some(&expected.digest));
        assert_eq!(document.bytes().cursor, offset);
        click_return(rig);
        rig.settle("return to both decisions", |s| {
            s.decisions().is_open() && ready(s)
        });
        assert_eq!(rig.global().get_explanation(), report);
    }
}

fn compare_outputs(rig: &mut Rig, streams: &[StreamInput; 2], report: &str) {
    use studio_app::compare::Status;
    rig.global().invoke_compare_pair();
    rig.settle("compare both results", |s| {
        !s.comparing() && !s.decisions().is_open()
    });
    let Status::Ready(pair) = rig.session.compare().status() else {
        unreachable!("{:?}", rig.session.compare().status());
    };
    let studio_domain::compare::Reference::Stream(a) = &pair.setup.a else {
        unreachable!()
    };
    assert_eq!(a.path, streams[0].path);
    assert_eq!(pair.setup.b.path, streams[1].path);
    for stream in [a, &pair.setup.b] {
        assert!(stream.encode.as_ref().is_some_and(|job| job.file.is_some()));
    }
    rig.session
        .investigation_input(InvestigationInput::OpenPair, Instant::now());
    rig.settle("after Compare", ready);
    assert_eq!(rig.global().get_explanation(), report);
}

#[cfg(unix)]
fn changed_alias(rig: &mut Rig, streams: &[StreamInput; 2], report: &str) {
    rig.global().invoke_close();
    rig.settle("closed pair", |s| !s.decisions().is_open());
    let path = |s: &StreamInput| s.path.to_path_buf().unwrap_or_else(|e| unreachable!("{e}"));
    let b = path(&streams[1]);
    let saved = b.with_extension("before-alias");
    let alias = b.with_extension("alias.ivf");
    std::os::unix::fs::symlink(&b, &alias).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(&b, &saved).unwrap_or_else(|e| unreachable!("{e}"));
    fs::copy(path(&streams[0]), &b).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(AnalysisInput::Open(vec![alias]));
    rig.settle("alias read", |s| {
        s.analysis().shown().is_some_and(|d| d.digest().is_some())
    });
    assert!(
        !rig.session
            .investigation_report()
            .contains("Encoder decision A/B")
    );
    assert_eq!(
        rig.session.investigation().record().notes,
        "Keep this note."
    );
    rig.session.analysis_input(AnalysisInput::Close);
    fs::remove_file(&b).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(saved, &b).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session
        .investigation_input(InvestigationInput::OpenPair, Instant::now());
    rig.settle("recheck original file", ready);
    assert_eq!(rig.global().get_explanation(), report);
}

// The pair worker holds the output without delete sharing on Windows.
#[cfg(windows)]
fn rejected_output(_rig: &mut Rig, streams: &[StreamInput; 2], _report: &str) {
    let b = streams[1]
        .path
        .to_path_buf()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(fs::rename(&b, b.with_extension("original")).is_err());
}

#[cfg(not(windows))]
fn rejected_output(rig: &mut Rig, streams: &[StreamInput; 2], report: &str) {
    let path = |s: &StreamInput| s.path.to_path_buf().unwrap_or_else(|e| unreachable!("{e}"));
    let b = path(&streams[1]);
    let saved = b.with_extension("original");
    fs::rename(&b, &saved).unwrap_or_else(|e| unreachable!("{e}"));
    fs::copy(path(&streams[0]), &b).unwrap_or_else(|e| unreachable!("{e}"));
    rig.global().invoke_analyze_side(true);
    rig.settle("replaced B", |s| {
        s.can_return_to_pair()
            && s.analysis()
                .shown()
                .is_some_and(studio_app::analysis::Document::source_changed)
    });
    assert!(rig.session.decisions().pair().is_none());
    assert!(
        !rig.session
            .investigation_report()
            .contains("Encoder decision A/B")
    );
    assert_eq!(
        rig.session.investigation().record().notes,
        "Keep this note."
    );
    fs::remove_file(&b).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(saved, &b).unwrap_or_else(|e| unreachable!("{e}"));
    click_return(rig);
    rig.settle("restored B", ready);
    assert_eq!(rig.global().get_explanation(), report);
}

fn click_return(rig: &Rig) {
    let _ = render_window_frame(&rig.platform, &rig.window, SIZE.0, SIZE.1);
    let native = rig.window.window();
    let root = ItemRc::new_root(WindowInner::from_pub(native).component());
    let (x0, y0, x1, y1, description) = button(&root, "Back to A/B")
        .unwrap_or_else(|| unreachable!("Missing return from Bitstream"));
    assert!(description.contains("decision pair"));
    let position = LogicalPosition::new(f32::midpoint(x0, x1), f32::midpoint(y0, y1));
    native.dispatch_event(WindowEvent::PointerMoved { position });
    native.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert!(!rig.inputs.borrow().is_empty());
}

fn invalidated(rig: &mut Rig, id: PairId, streams: &[StreamInput; 2], mut cursor: Cursor) {
    let mut check = |cursor| {
        rig.session.inspect_pair(id, streams.clone(), cursor);
        rig.settle("refusal", |s| {
            s.decisions().notice().is_some_and(|(_, problem)| problem)
        });
        assert!(rig.session.decisions().pair().is_none());
        assert_eq!(rig.global().get_explanation(), "");
        assert!(
            !rig.session
                .investigation_report()
                .contains("Encoder decision A/B")
        );
    };
    let original = cursor;
    if let Some((_, block)) = &mut cursor.place.event {
        block.tile += 1;
    }
    check(cursor);
    check(Cursor {
        rank: u64::MAX,
        ..original
    });
    let path =
        |p: &studio_domain::job::WirePath| p.to_path_buf().unwrap_or_else(|e| unreachable!("{e}"));
    let source = &streams[0]
        .encode
        .as_ref()
        .unwrap_or_else(|| unreachable!())
        .source
        .path;
    let trace = studio_domain::trace::sidecar_path(&path(&streams[1].path));
    let bytes = fs::read(&trace).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&trace, &bytes[..bytes.len() - 1]).unwrap_or_else(|e| unreachable!("{e}"));
    check(original);
    fs::write(&trace, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(path(source), b"changed").unwrap_or_else(|e| unreachable!("{e}"));
    rig.session
        .investigation_input(InvestigationInput::OpenPair, Instant::now());
    rig.settle("changed source", |s| {
        s.decisions().notice().is_some_and(|(_, problem)| problem)
    });
    assert_eq!(
        rig.session.investigation().record().notes,
        "Keep this note."
    );
    assert!(
        !rig.session
            .investigation_report()
            .contains("Encoder decision A/B")
    );
    assert_eq!(rig.global().get_explanation(), "");
    rig.session
        .investigation_input(InvestigationInput::RemovePair, Instant::now());
    assert!(rig.session.investigation().record().trace_pair.is_none());
    assert_eq!(
        rig.session.investigation().record().notes,
        "Keep this note."
    );
    rig.global().invoke_close();
    rig.settle("dismiss", |s| !s.decisions().is_open());
}

// The moving texture in the trace pair guide. Samples are in Y, U, V order.
fn motion(depth: u8, frames: usize) -> Vec<u8> {
    let tag = if depth == 8 { "420" } else { "420p10" };
    let mut bytes = format!("YUV4MPEG2 W64 H64 F30:1 Ip C{tag}\n").into_bytes();
    let mut noise = 0x2545_f491_u32;
    for frame in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (plane, side) in [(0, 64), (1, 32), (2, 32)] {
            for y in 0..side {
                for x in 0..side {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let ramp = (x + 3 * frame) * 5 + y * 3 + plane * 40;
                    let value = (ramp + (noise >> 28) as usize) % 220 + 16;
                    let value = if depth == 10 {
                        value * 4 + x % 4
                    } else {
                        value
                    };
                    let sample = u16::try_from(value).unwrap_or_else(|_| unreachable!());
                    bytes
                        .extend_from_slice(&sample.to_le_bytes()[..if depth == 8 { 1 } else { 2 }]);
                }
            }
        }
    }
    bytes
}

pub(super) fn attempts(rig: &mut Rig, scratch: &Scratch, depth: u8, rate: bool) {
    use studio_domain::options::OptionValue;
    let frames = if rate { 6 } else { 1 };
    let bytes = motion(depth, frames);
    rig.dispatch(Intent::PresetEdited(8));
    rig.dispatch(Intent::CrfEdited(30));
    let mut capture = |changed| {
        let path = scratch.media(&format!("motion-{depth}-{frames}-{changed}.y4m"));
        fs::write(&path, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
        let mut settings = rig.session.state().option_request().clone();
        settings.values = serde_json::from_str(include_str!(
            "../../../studio-engine/tests/inspect/fixtures/c14-trace-motion.json"
        ))
        .unwrap_or_else(|e| unreachable!("{e}"));
        if changed {
            if rate {
                settings.values.insert(
                    "rate_control".into(),
                    serde_json::from_value(serde_json::json!({
                        "mode":"cbr","bitrate_kbps":16,"buffer_ms":100,"initial_ms":50
                    }))
                    .unwrap_or_else(|e| unreachable!("{e}")),
                );
            } else {
                settings
                    .values
                    .insert("preset.psy_rd".into(), OptionValue::Integer(37));
            }
        }
        // A finished file shows its own settings. The next file takes new ones.
        rig.dispatch(Intent::FilesOpened(vec![path.clone()]));
        let last = rig.session.state().items().len() - 1;
        rig.dispatch(Intent::RowSelected(i32::try_from(last).unwrap_or(0)));
        rig.dispatch(Intent::ReplaceOptions(settings));
        rig.convert(&path, whole_frames(frames as u64));
        let state = rig.session.state();
        let (id, _) = state
            .trace_outcome()
            .unwrap_or_else(|| unreachable!("no capture"));
        format!("convert:{id}")
    };
    let first = capture(rate);
    let second = capture(!rate);
    replace_single_check(rig);
    studio_app::render_jobs(&rig.window, &rig.session.jobs());
    for (key, b) in [(first, false), (second, true)] {
        let row = rig
            .window
            .get_jobs()
            .iter()
            .find(|row| row.key == key)
            .unwrap_or_else(|| unreachable!());
        assert!(row.can_trace);
        rig.global().invoke_job_trace(row.key, b);
        if !b {
            rig.settle("job A", |_| true);
            assert_eq!(rig.global().get_trace_anchor(), key);
        }
    }
    rig.settle("decisions", ready);
    if rate {
        recodes(rig, depth);
        round_trip(rig, scratch, &format!("jobs-{depth}"));
    } else {
        rig.global()
            .invoke_set_kind("partition_trials".into(), false);
        rig.settle("mode trials", |_| true);
        rig.global().invoke_select(2, 0);
        rig.settle("energy penalty", ready);
        let report = rig.global().get_explanation();
        assert!(report.contains("Incompatible cost domains"), "{report}");
        assert!(!report.contains("Rate change") && !report.contains("Lambda"));
        assert!(rig.session.investigation_report().contains(report.as_str()));
    }
    rig.global().invoke_close();
    rig.settle("dismiss", |s| !s.decisions().is_open());
}

fn replace_single_check(rig: &mut Rig) {
    let (b, _) = rig
        .session
        .state()
        .trace_job()
        .unwrap_or_else(|| unreachable!());
    for valid in [false, true] {
        rig.session.trace_input(TraceInput::Verify, Instant::now());
        assert_eq!(rig.session.trace().last_verdict(), Some(&Verdict::Checking));
        let outcome = if valid {
            let item = rig.session.state().items();
            let a = item[item.len() - 2].id();
            rig.session
                .decisions_input(Input::JobTrace(a, false), Instant::now());
            rig.session
                .decisions_input(Input::JobTrace(b, true), Instant::now())
        } else {
            rig.session
                .decisions_input(Input::JobTrace(b, false), Instant::now());
            rig.session
                .decisions_input(Input::JobTrace(b, true), Instant::now())
        };
        assert_eq!(outcome.changed, studio_app::activity::Changed::Phase);
        assert!(rig.session.trace().last_verdict().is_none());
        if valid {
            rig.settle("pair took over verification", ready);
        } else {
            assert!(rig.session.decisions().notice().is_some_and(|(_, bad)| bad));
        }
        rig.session.decisions_input(Input::Close, Instant::now());
    }
}

fn recodes(rig: &mut Rig, depth: u8) {
    let attempts: Vec<_> = rig
        .session
        .decisions()
        .codings
        .rows
        .values()
        .filter(|c| c.frame.display_index == 5)
        .map(|c| i32::try_from(c.index).unwrap_or_else(|_| unreachable!()))
        .collect();
    let expected: &[_] = if depth == 8 {
        &[(177, 2288), (191, 1704), (196, 520)]
    } else {
        &[(235, 1696), (251, 304)]
    };
    assert_eq!(attempts.len(), expected.len());
    for (index, coding) in attempts.into_iter().enumerate() {
        rig.global().invoke_select(0, coding);
        rig.settle("frame 5", ready);
        let report = rig.global().get_explanation();
        let last = index + 1 == expected.len();
        assert_eq!(rig.global().get_can_analyze_a(), last, "{report}");
        assert_eq!(report.contains("Replaced attempt."), !last);
        for (q, bits) in expected {
            assert!(
                report.contains(&format!("qindex {q} · {bits} measured bits")),
                "{report}"
            );
        }
        assert!(rig.session.investigation_report().contains(report.as_str()));
    }
}

fn round_trip(rig: &mut Rig, scratch: &Scratch, name: &str) {
    use studio_app::{investigation, journal};
    let report = rig.global().get_explanation();
    assert!(!report.is_empty());
    rig.global().invoke_close();
    rig.settle("closed pair", |s| !s.decisions().is_open());
    assert!(rig.session.investigation_report().contains(report.as_str()));
    rig.session.investigation_input(
        InvestigationInput::Notes("Keep this note.".into()),
        Instant::now(),
    );
    let saved = rig.session.investigation_snapshot();
    let state = rig.session.state();
    let dto = journal::snapshot(
        state.next_id(),
        state.option_request().clone(),
        state.items(),
        saved.view.clone(),
    );
    let path = scratch.media(&format!("{name}-journal.json"));
    fs::write(
        &path,
        journal::encode(&dto).unwrap_or_else(|e| unreachable!("{e}")),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let journal::Loaded::Found(restored) = journal::load(&path) else {
        unreachable!("journal")
    };
    assert_eq!(restored.version, 30);
    assert_eq!(restored.view.investigation, saved.view.investigation);
    let path = scratch.media(&format!("{name}.json"));
    investigation::save(&path, saved, None).unwrap_or_else(|e| unreachable!("{e}"));
    let bytes = fs::read(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let json: serde_json::Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(json["version"], 16);
    assert!(!String::from_utf8_lossy(&bytes).contains("Encoder decision A/B"));
    for (key, value) in [
        ("/version", 15),
        ("/view/investigation/trace_pair/cursor/rank", 131_072),
    ] {
        let mut hostile = json.clone();
        *hostile.pointer_mut(key).unwrap_or_else(|| unreachable!()) = value.into();
        let other = scratch.media("hostile.json");
        fs::write(&other, hostile.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(investigation::load(&other).is_err());
    }
    let loaded = investigation::load(&path).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.investigation_opened(loaded, Instant::now());
    assert!(rig.session.decisions().pair().is_none());
    assert!(!rig.session.investigation_report().contains(report.as_str()));
    rig.draw();
    let (tx, rx) = mpsc::channel();
    studio_app::bind_investigation(&rig.window, move |input| {
        tx.send(input).unwrap_or_else(|e| unreachable!("{e}"));
    });
    let inv = rig.window.global::<studio_app::Investigation>();
    assert!(inv.get_has_pair());
    inv.invoke_open_pair();
    rig.session.investigation_input(
        rx.try_recv().unwrap_or_else(|e| unreachable!("{e}")),
        Instant::now(),
    );
    rig.settle("rechecked pair", |s| {
        ready(s) || s.decisions().notice().is_some_and(|(_, bad)| bad)
    });
    assert_eq!(
        rig.global().get_explanation(),
        report,
        "{:?}",
        rig.session.decisions().notice()
    );
    assert_eq!(
        rig.session.investigation().record().notes,
        "Keep this note."
    );
}
