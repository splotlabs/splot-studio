// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Process tests: spawn the real engine binary and speak the framed protocol.

mod common;
#[path = "worker/export.rs"]
mod export;

use std::error::Error;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{Clip, TestResult, leftovers, settings, spec};
use studio_domain::job::{FailureCode, Stage, WirePath};
use studio_domain::options::{
    EffectiveOption, MAX_OPTIONS_PAGE_ITEMS, OPTIONS_SCHEMA_VERSION, OptionRequest, OptionValue,
};
use studio_domain::protocol::{
    BuildIdentity, Command, Envelope, ErrorCode, Event, MAX_MESSAGE_BYTES, PROTOCOL_VERSION,
    read_event, read_message, write_message,
};
use studio_domain::settings::OutputKind;
use studio_engine::worker::CANCEL_GRACE;
use studio_ipc::{Memory, Receiver};

const BIN: &str = env!("CARGO_BIN_EXE_splot-studio-engine");

/// Runs the engine with `args`, feeds it `stdin`, and waits for it to exit.
fn run(args: &[&str], stdin: &[u8]) -> Result<Output, Box<dyn Error>> {
    let mut child = Process::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The engine may exit before reading everything (framing errors); that
    // is the behaviour under test, so a broken pipe here is not a failure.
    let _ = child.stdin.take().map(|mut pipe| pipe.write_all(stdin));
    Ok(child.wait_with_output()?)
}

/// Runs a worker and replaces its bells by the messages in the memory.
fn worker(stdin: &[u8]) -> Result<Output, Box<dyn Error>> {
    worker_with(true, stdin)
}

fn frame(request_id: u64, command: Command) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = Vec::new();
    write_message(&mut bytes, &Envelope::new(request_id, command))?;
    Ok(bytes)
}

fn hello() -> Command {
    let client = BuildIdentity {
        name: "test".into(),
        version: "0".into(),
    };
    Command::Hello { client }
}

fn hello_frame(request_id: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    frame(request_id, hello())
}

#[test]
fn worker_requires_an_option_identity_before_opening_the_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input.y4m");
    let output = dir.path().join("output.ivf");
    Clip::new(64, 48, "420", 1).write(&input)?;
    let mut job = spec(&input, &output, OutputKind::Ivf);
    std::fs::remove_file(input)?;
    job.identity = None;
    let result = worker(&frame(1, Command::Start { job, live: None })?)?;
    assert!(result.status.success());
    assert!(matches!(
        events(&result)?.as_slice(),
        [Envelope { body: Event::Failed { failure, .. }, .. }]
            if failure.code == FailureCode::InvalidSettings && failure.message.starts_with("identity:")
    ));
    assert_eq!(dir.path().read_dir()?.count(), 0);
    Ok(())
}

fn raw_frame(body: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = u32::try_from(body.len())?.to_le_bytes().to_vec();
    bytes.extend_from_slice(body);
    Ok(bytes)
}

/// Decodes all of stdout as frames. Fails if any byte is not part of a frame,
/// which is how "the output carries only protocol frames" is asserted.
fn events(output: &Output) -> Result<Vec<Envelope<Event>>, Box<dyn Error>> {
    let mut reader = output.stdout.as_slice();
    let mut events = Vec::new();
    while let Some(event) = read_message::<Event>(&mut reader)? {
        events.push(event);
    }
    Ok(events)
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A worker whose pipes the test drives step by step. It answers each
/// temporary file at once, as an app without a journal does, unless the
/// test clears `answer_temps`.
struct Live {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<ChildStdout>,
    answer_temps: bool,
}

impl Live {
    fn spawn() -> Result<Self, Box<dyn Error>> {
        Self::spawn_mode("worker")
    }

    fn spawn_mode(mode: &str) -> Result<Self, Box<dyn Error>> {
        let memory = Memory::create()?;
        let mut child = memory
            .share_with(&mut Process::new(BIN))
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = memory.receiver(child.stdout.take().ok_or("no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            answer_temps: true,
        })
    }

    fn send(&mut self, request_id: u64, command: Command) -> TestResult {
        let pipe = self.stdin.as_mut().ok_or("stdin closed")?;
        pipe.write_all(&frame(request_id, command)?)?;
        Ok(())
    }

    fn next(&mut self) -> Result<Envelope<Event>, Box<dyn Error>> {
        let (event, _) = read_event(&mut self.stdout)?.ok_or("worker closed stdout")?;
        if let Event::Working { partial } = &event.body
            && self.answer_temps
            && self.stdin.is_some()
        {
            let answer = Command::TempRecorded {
                partial: partial.clone(),
                failure: None,
            };
            self.send(event.request_id, answer)?;
        }
        Ok(event)
    }

    /// Reads events until one matches `until`, returning all of them.
    fn read_until(
        &mut self,
        until: impl Fn(&Event) -> bool,
    ) -> Result<Vec<Envelope<Event>>, Box<dyn Error>> {
        let mut seen = Vec::new();
        loop {
            let event = self.next()?;
            let done = until(&event.body);
            seen.push(event);
            if done {
                return Ok(seen);
            }
        }
    }
}

fn terminal(event: &Event) -> bool {
    matches!(
        event,
        Event::Completed { .. } | Event::Cancelled | Event::Failed { .. }
    )
}

/// A clip long enough that the job is still running when the test acts.
fn long_clip(dir: &Path) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let src = dir.join("long.y4m");
    Clip::new(64, 64, "420", 400).write(&src)?;
    Ok(src)
}

#[test]
fn hello_round_trip() -> TestResult {
    let output = worker(&hello_frame(42)?)?;
    assert_eq!(output.status.code(), Some(0));
    let [reply] = events(&output)?
        .try_into()
        .map_err(|_| "expected one reply")?;
    assert_eq!(reply.protocol_version, PROTOCOL_VERSION);
    assert_eq!(reply.request_id, 42);
    let Event::Hello {
        engine,
        capabilities,
    } = reply.body
    else {
        return Err("expected Event::Hello".into());
    };
    assert_eq!(engine.name, "splot-studio-engine");
    assert_eq!(engine.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(capabilities.encode_outputs, OutputKind::ALL);
    let identity = capabilities
        .options
        .ok_or("missing encoder option identity")?;
    assert_eq!(identity.schema, OPTIONS_SCHEMA_VERSION);
    assert_eq!(identity.codec_revision, env!("SPLOT_CODEC_REVISION"));
    assert!(include_str!("../../../Cargo.lock").lines().any(|line| {
        line.starts_with(r#"source = "git+https://github.com/splotlabs/splot?tag="#)
            && line.ends_with(&format!("#{}\"", identity.codec_revision))
    }));
    Ok(())
}

#[test]
fn describe_options_pages_fit_the_control_budget() -> TestResult {
    let mut live = Live::spawn()?;
    let mut first = 0;
    loop {
        let request_id = u64::from(first) + 1;
        live.send(
            request_id,
            Command::DescribeOptions {
                schema: OPTIONS_SCHEMA_VERSION,
                first,
                count: MAX_OPTIONS_PAGE_ITEMS,
            },
        )?;
        // `next` checks the frame length before it reads the body.
        let reply = live.next()?;
        assert_eq!(reply.request_id, request_id);
        let Event::OptionsDescribed {
            first: start,
            total,
            options,
        } = reply.body
        else {
            return Err(format!("expected an option descriptor page, got {:?}", reply.body).into());
        };
        assert_eq!(start, first);
        assert!(total > MAX_OPTIONS_PAGE_ITEMS);
        assert_eq!(
            u32::try_from(options.len())?,
            MAX_OPTIONS_PAGE_ITEMS.min(total - first)
        );
        first += u32::try_from(options.len())?;
        if first == total {
            break;
        }
    }
    drop(live.stdin.take());
    assert_eq!(live.child.wait()?.code(), Some(0));
    Ok(())
}

#[test]
fn option_queries_reject_schema_and_page_errors_and_keep_serving() -> TestResult {
    let mut input = frame(
        1,
        Command::DescribeOptions {
            schema: OPTIONS_SCHEMA_VERSION + 1,
            first: 0,
            count: 1,
        },
    )?;
    input.extend(frame(
        2,
        Command::DescribeOptions {
            schema: OPTIONS_SCHEMA_VERSION,
            first: 0,
            count: MAX_OPTIONS_PAGE_ITEMS + 1,
        },
    )?);
    input.extend(hello_frame(3)?);
    let output = worker(&input)?;
    let replies = events(&output)?;
    assert_eq!(output.status.code(), Some(0));
    assert!(matches!(
        replies.as_slice(),
        [
            Envelope {
                request_id: 1,
                body: Event::OptionsFailed { .. },
                ..
            },
            Envelope {
                request_id: 2,
                body: Event::OptionsFailed { .. },
                ..
            },
            Envelope {
                request_id: 3,
                body: Event::Hello { .. },
                ..
            },
        ]
    ));
    Ok(())
}

#[test]
fn resolve_options_pages_fit_the_control_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    for (color, tags) in [
        ("420mpeg2", "Ip A1:1 XCOLORRANGE=LIMITED"),
        ("420p10", "Ip A1:1"),
    ] {
        let path = dir.path().join(format!("source-{color}.y4m"));
        Clip {
            tags,
            ..Clip::new(64, 64, color, 1)
        }
        .write(&path)?;
        let mut live = Live::spawn()?;
        live.send(
            1,
            Command::Probe {
                source: WirePath::from_path(&path),
                video_stream: None,
            },
        )?;
        let Event::Probed { facts } = live.next()?.body else {
            return Err("expected source facts".into());
        };
        let request = OptionRequest {
            base: settings(OutputKind::Ivf),
            values: [
                ("preset.rdoq".into(), OptionValue::Bool(false)),
                (
                    "content".into(),
                    OptionValue::Record([("timing_info".into(), OptionValue::Bool(false))].into()),
                ),
            ]
            .into(),
        };
        let mut first = 0;
        let mut saw_requested_value = false;
        let mut saw_content = false;
        loop {
            let request_id = u64::from(first) + 2;
            live.send(
                request_id,
                Command::ResolveOptions {
                    schema: OPTIONS_SCHEMA_VERSION,
                    source: facts.clone(),
                    settings: request.clone(),
                    first,
                    count: MAX_OPTIONS_PAGE_ITEMS,
                },
            )?;
            let reply = live.next()?;
            assert_eq!(reply.request_id, request_id);
            let Event::OptionsResolved {
                first: start,
                total,
                values,
            } = reply.body
            else {
                return Err(
                    format!("expected an effective option page, got {:?}", reply.body).into(),
                );
            };
            assert_eq!(start, first);
            assert!(total > MAX_OPTIONS_PAGE_ITEMS);
            assert_eq!(
                u32::try_from(values.len())?,
                MAX_OPTIONS_PAGE_ITEMS.min(total - first)
            );
            for value in &values {
                if value.key == "preset.rdoq" {
                    assert_eq!(value.requested, Some(OptionValue::Bool(false)));
                    assert_eq!(value.value, OptionValue::Bool(false));
                    saw_requested_value = true;
                }
                if value.key == "content" {
                    check_resolved_source_content(value, color == "420mpeg2")?;
                    saw_content = true;
                }
            }
            first += u32::try_from(values.len())?;
            if first == total {
                break;
            }
        }
        assert!(saw_requested_value && saw_content);
        check_resolve_at_eof(live, *facts, request)?;
    }
    Ok(())
}

fn check_resolve_at_eof(
    mut live: Live,
    facts: studio_domain::job::SourceFacts,
    request: OptionRequest,
) -> TestResult {
    live.send(
        u64::MAX,
        Command::ResolveOptions {
            schema: OPTIONS_SCHEMA_VERSION,
            source: Box::new(facts),
            settings: request,
            first: 0,
            count: 1,
        },
    )?;
    drop(live.stdin.take());
    assert!(matches!(
        live.next()?,
        Envelope {
            request_id: u64::MAX,
            body: Event::OptionsResolved { first: 0, .. },
            ..
        }
    ));
    assert_eq!(live.child.wait()?.code(), Some(0));
    Ok(())
}

fn check_resolved_source_content(value: &EffectiveOption, stated: bool) -> TestResult {
    let OptionValue::Record(content) = &value.value else {
        return Err("expected effective content fields".into());
    };
    let OptionValue::Record(origin) = &value.origin else {
        return Err("expected content origins".into());
    };
    let (siting, siting_origin) = if stated {
        (OptionValue::Choice("left".into()), "source")
    } else {
        (OptionValue::None, "codec default")
    };
    assert_eq!(content["chroma_sample_position"], siting);
    assert_eq!(content["full_range"], OptionValue::Bool(false));
    assert_eq!(
        origin["full_range"],
        OptionValue::Choice(siting_origin.into())
    );
    assert_eq!(
        origin["chroma_sample_position"],
        OptionValue::Choice(siting_origin.into())
    );
    assert_eq!(content["color_primaries"], OptionValue::Integer(2));
    assert_eq!(
        origin["color_primaries"],
        OptionValue::Choice("codec default".into())
    );
    assert_eq!(content["timing_info"], OptionValue::Bool(false));
    assert_eq!(
        origin["timing_info"],
        OptionValue::Choice("explicit".into())
    );
    Ok(())
}

#[test]
fn replies_follow_request_order() -> TestResult {
    let mut input = hello_frame(1)?;
    input.extend(hello_frame(2)?);
    let output = worker(&input)?;
    assert_eq!(output.status.code(), Some(0));
    let ids: Vec<u64> = events(&output)?.iter().map(|e| e.request_id).collect();
    assert_eq!(ids, [1, 2]);
    Ok(())
}

/// There is no second way for the replies, so these modes do not start.
#[test]
fn a_mode_without_shared_memory_is_an_error() -> TestResult {
    for mode in ["worker", "preview", "inspect"] {
        let output = run(&[mode], &hello_frame(1)?)?;
        assert_eq!(output.status.code(), Some(1), "{mode}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "{mode}");
        assert!(
            stderr(&output).contains("Only Splot Studio can start this mode"),
            "{mode}: {}",
            stderr(&output)
        );
    }
    Ok(())
}

#[test]
fn clean_eof_exits_zero_with_no_output() -> TestResult {
    let output = worker(&[])?;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, Vec::<u8>::new());
    Ok(())
}

#[test]
fn version_mismatch_is_answered_and_the_session_continues() -> TestResult {
    let mut input = raw_frame(
        br#"{"protocol_version":999,"request_id":9,"body":{"type":"hello","client":{"name":"x","version":"0"}}}"#,
    )?;
    input.extend(hello_frame(10)?);
    let output = worker(&input)?;
    assert_eq!(output.status.code(), Some(0));
    let got = events(&output)?;
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].request_id, 9);
    assert!(matches!(
        got[0].body,
        Event::Error {
            code: ErrorCode::IncompatibleVersion,
            ..
        }
    ));
    assert!(matches!(got[1].body, Event::Hello { .. }));
    Ok(())
}

#[test]
fn malformed_messages_are_answered() -> TestResult {
    let v = PROTOCOL_VERSION;
    let mut input = raw_frame(
        format!(r#"{{"protocol_version":{v},"request_id":5,"body":{{"type":"encode"}}}}"#)
            .as_bytes(),
    )?;
    input.extend(raw_frame(b"not json")?);
    // A Start whose settings are out of range does not decode either.
    input.extend(raw_frame(
        format!(r#"{{"protocol_version":{v},"request_id":6,"body":{{"type":"start","job":{{"source":{{"kind":"utf8","value":"a"}},"destination":{{"kind":"utf8","value":"b"}},"settings":{{"output":"ivf","preset":11,"crf":20}}}}}}}}"#).as_bytes(),
    )?);
    let output = worker(&input)?;
    assert_eq!(output.status.code(), Some(0));
    let got = events(&output)?;
    let ids: Vec<u64> = got.iter().map(|e| e.request_id).collect();
    assert_eq!(ids, [5, 0, 6]);
    for reply in got {
        assert!(matches!(
            reply.body,
            Event::Error {
                code: ErrorCode::Malformed,
                ..
            }
        ));
    }
    Ok(())
}

#[test]
fn oversize_length_prefix_is_fatal() -> TestResult {
    let output = worker(&(MAX_MESSAGE_BYTES + 1).to_le_bytes())?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(
        stderr(&output).contains("outside 1..="),
        "stderr: {}",
        stderr(&output)
    );
    Ok(())
}

#[test]
fn zero_length_is_fatal() -> TestResult {
    let output = worker(&0_u32.to_le_bytes())?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(
        stderr(&output).contains("length 0"),
        "stderr: {}",
        stderr(&output)
    );
    Ok(())
}

#[test]
fn truncated_message_is_fatal() -> TestResult {
    let frame = hello_frame(1)?;
    // Inside the body, and inside the length prefix.
    for cut in [frame.len() - 1, 2] {
        let output = worker(&frame[..cut])?;
        assert_eq!(output.status.code(), Some(1), "cut at {cut}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "cut at {cut}");
        assert!(
            stderr(&output).contains("ended inside"),
            "stderr: {}",
            stderr(&output)
        );
    }
    Ok(())
}

#[test]
fn a_fatal_frame_after_a_good_one_keeps_the_earlier_reply() -> TestResult {
    let mut input = hello_frame(1)?;
    input.extend(0_u32.to_le_bytes());
    let output = worker(&input)?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(events(&output)?.len(), 1);
    Ok(())
}

#[test]
fn probe_answers_facts_or_failure() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    Clip::new(16, 8, "420p10", 2).write(&src)?;
    let mut input = frame(
        1,
        Command::Probe {
            source: WirePath::from_path(&src),
            video_stream: None,
        },
    )?;
    input.extend(frame(
        2,
        Command::Probe {
            source: WirePath::from_path(&dir.path().join("no")),
            video_stream: None,
        },
    )?);
    let output = worker(&input)?;
    let got = events(&output)?;
    assert!(
        matches!(&got[0].body, Event::Probed { facts } if facts.bit_depth == 10 && facts.frame_count == Some(2)),
        "{got:?}"
    );
    assert!(matches!(
        &got[1].body,
        Event::Failed { failure, .. } if failure.code == FailureCode::InvalidSource
    ));
    Ok(())
}

/// Opening a FIFO waits for a writer. The probe refuses it first, so the
/// reader thread answers at once and reads the next command.
#[cfg(unix)]
#[test]
fn a_fifo_probe_is_refused_without_waiting() -> TestResult {
    let dir = tempfile::tempdir()?;
    let fifo = dir.path().join("pipe.y4m");
    assert!(Process::new("mkfifo").arg(&fifo).status()?.success());
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Probe {
            source: WirePath::from_path(&fifo),
            video_stream: None,
        },
    )?;
    live.send(2, hello())?;
    drop(live.stdin.take());
    let mut stdout = live.stdout;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let replies: Result<Vec<_>, String> = (0..2)
            .map(|_| match read_message::<Event>(&mut stdout) {
                Ok(Some(event)) => Ok(event),
                Ok(None) => Err("the worker closed stdout".to_owned()),
                Err(error) => Err(error.to_string()),
            })
            .collect();
        let _ = tx.send(replies);
    });
    let Ok(replies) = rx.recv_timeout(Duration::from_secs(10)) else {
        live.child.kill()?;
        return Err("the probe of a FIFO did not answer".into());
    };
    let got = replies?;
    assert!(
        matches!(
            &got[0],
            Envelope { request_id: 1, body: Event::Failed { failure, .. }, .. }
                if failure.code == FailureCode::InvalidSource
        ),
        "{got:?}"
    );
    assert!(
        matches!(
            &got[1],
            Envelope {
                request_id: 2,
                body: Event::Hello { .. },
                ..
            }
        ),
        "{got:?}"
    );
    assert!(live.child.wait()?.success());
    Ok(())
}

fn complete_policy(event: &Event) -> bool {
    matches!(
        event,
        Event::JobPolicy { first, total, values }
            if *first as usize + values.len() == *total as usize
    )
}

#[test]
fn checked_job_requires_confirmation_on_its_own_request() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    let dst = dir.path().join("out.ivf");
    Clip::new(64, 48, "420", 1).write(&src)?;
    let mut worker = Live::spawn()?;
    worker.send(
        7,
        Command::StartChecked {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    let got = worker.read_until(|event| complete_policy(event) || terminal(event))?;
    assert!(got.last().is_some_and(|event| complete_policy(&event.body)));
    assert!(
        got.iter()
            .all(|event| !matches!(event.body, Event::Working { .. }))
    );

    worker.send(8, Command::ConfirmPolicy)?;
    assert!(matches!(
        worker.next()?,
        Envelope {
            request_id: 8,
            body: Event::Error {
                code: ErrorCode::WrongState,
                ..
            },
            ..
        }
    ));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        [] as [std::path::PathBuf; 0]
    );

    worker.send(7, Command::ConfirmPolicy)?;
    let got = worker.read_until(terminal)?;
    assert!(
        got.iter()
            .any(|event| matches!(event.body, Event::Working { .. }))
    );
    assert!(
        got.last()
            .is_some_and(|event| matches!(event.body, Event::Completed { .. }))
    );
    assert!(dst.is_file());
    drop(worker.stdin.take());
    assert!(worker.child.wait()?.success());
    Ok(())
}

#[test]
fn waiting_for_policy_confirmation_can_stop_without_output() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    let dst = dir.path().join("out.ivf");
    Clip::new(64, 48, "420", 1).write(&src)?;
    for close_input in [false, true] {
        let mut worker = Live::spawn()?;
        worker.send(
            7,
            Command::StartChecked {
                job: spec(&src, &dst, OutputKind::Ivf),
                live: None,
            },
        )?;
        let got = worker.read_until(|event| complete_policy(event) || terminal(event))?;
        assert!(got.last().is_some_and(|event| complete_policy(&event.body)));
        if close_input {
            drop(worker.stdin.take());
        } else {
            worker.send(8, Command::Cancel)?;
        }
        let got = worker.read_until(terminal)?;
        assert!(
            got.last()
                .is_some_and(|event| matches!(event.body, Event::Cancelled))
        );
        assert!(
            got.iter()
                .all(|event| !matches!(event.body, Event::Working { .. }))
        );
        assert_eq!(
            leftovers(dir.path(), &[&src]),
            [] as [std::path::PathBuf; 0]
        );
        if !close_input {
            worker.send(9, hello())?;
            assert!(matches!(worker.next()?.body, Event::Hello { .. }));
            drop(worker.stdin.take());
        }
        assert!(worker.child.wait()?.success());
    }
    Ok(())
}

/// A whole job over the protocol, and a second `Start` refused meanwhile.
/// Input stays open until the terminal event: closing it would cancel.
#[test]
fn a_job_runs_once_with_ordered_events() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    Clip::new(16, 8, "420", 10).write(&src)?;
    let dst = dir.path().join("out.obu");
    let job = spec(&src, &dst, OutputKind::Av2AnnexB);
    let mut live = Live::spawn()?;
    live.send(
        7,
        Command::Start {
            job: job.clone(),
            live: None,
        },
    )?;
    live.send(8, Command::Start { job, live: None })?;
    let got = live.read_until(terminal)?;
    drop(live.stdin.take());
    assert!(read_message::<Event>(&mut live.stdout)?.is_none());
    assert_eq!(live.child.wait()?.code(), Some(0));
    let refused = got.iter().filter(|e| e.request_id == 8).collect::<Vec<_>>();
    assert!(
        matches!(
            refused.as_slice(),
            [Envelope {
                body: Event::Error {
                    code: ErrorCode::WrongState,
                    ..
                },
                ..
            }]
        ),
        "{refused:?}"
    );
    let job: Vec<&Event> = got
        .iter()
        .filter(|e| e.request_id == 7)
        .map(|e| &e.body)
        .collect();
    let stages: Vec<Stage> = job
        .iter()
        .filter_map(|e| match e {
            Event::Stage { stage } => Some(*stage),
            _ => None,
        })
        .collect();
    assert_eq!(
        stages,
        [
            Stage::Encoding,
            Stage::Finalizing,
            Stage::Verifying,
            Stage::Publishing
        ]
    );
    assert!(matches!(job.last(), Some(Event::Completed { report }) if report.frames == 10));
    let working: Vec<usize> = (0..job.len())
        .filter(|&i| matches!(job[i], Event::Working { .. }))
        .collect();
    let first_progress = job.iter().position(|e| matches!(e, Event::Progress { .. }));
    assert!(
        matches!(working.as_slice(), [at] if Some(*at) < first_progress && *at > 0),
        "{job:?}"
    );
    let mut last = (0, 0);
    for event in &job {
        if let Event::Progress { progress } = event {
            let now = (progress.frames_read, progress.frames_encoded);
            assert!(now >= last, "progress went backwards");
            last = now;
        }
    }
    assert!(dst.exists());
    Ok(())
}

#[test]
fn cancel_is_acknowledged_then_the_job_stops_clean() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = long_clip(dir.path())?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    live.read_until(|e| matches!(e, Event::Progress { .. }))?;
    let asked = Instant::now();
    live.send(2, Command::Cancel)?;
    let rest = live.read_until(terminal)?;
    let latency = asked.elapsed();
    let acknowledged = rest
        .iter()
        .position(|e| e.request_id == 2 && e.body == Event::CancelRequested);
    let ended = rest.iter().position(|e| e.body == Event::Cancelled);
    assert!(
        matches!((acknowledged, ended), (Some(a), Some(c)) if a < c),
        "{rest:?}"
    );
    eprintln!("cancel latency (debug build, 64x64): {latency:?}");
    // The worker stays up after its job; a second cancel is refused.
    live.send(3, Command::Cancel)?;
    assert!(matches!(
        live.next()?.body,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    drop(live.stdin.take());
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// Starts a long job that waits for the record of its output's temporary
/// file. Returns the worker, that file and the source.
fn held_job(dir: &Path) -> Result<(Live, std::path::PathBuf, std::path::PathBuf), Box<dyn Error>> {
    let src = long_clip(dir)?;
    let dst = dir.join("out.ivf");
    let mut live = Live::spawn()?;
    live.answer_temps = false;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    let seen = live.read_until(|e| matches!(e, Event::Working { .. } | Event::Failed { .. }))?;
    let Some(Event::Working { partial }) = seen.last().map(|e| &e.body) else {
        return Err(format!("{seen:?}").into());
    };
    Ok((live, partial.to_path_buf()?, src))
}

/// The job writes no byte of its output before the app has recorded the
/// temporary file, and refuses an answer for another file.
#[test]
fn a_job_writes_only_after_the_record_of_its_temporary_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut live, partial, src) = held_job(dir.path())?;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        std::fs::metadata(&partial)?.len(),
        0,
        "bytes before the record"
    );
    let other = dir.path().join("out.ivf");
    let answer = |path: &Path| Command::TempRecorded {
        partial: WirePath::from_path(path),
        failure: None,
    };
    live.send(1, answer(&other))?;
    let refused = live.next()?;
    assert!(
        matches!(
            refused.body,
            Event::Error {
                code: ErrorCode::WrongState,
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(std::fs::metadata(&partial)?.len(), 0);
    live.send(1, answer(&partial))?;
    live.read_until(|e| matches!(e, Event::Progress { progress } if progress.bytes_written > 0))?;
    live.send(1, Command::Cancel)?;
    live.read_until(terminal)?;
    drop(live.stdin.take());
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// A cancel while the job waits for the record stops it and removes the file.
#[test]
fn a_cancel_while_waiting_for_the_record_removes_the_temporary_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut live, partial, src) = held_job(dir.path())?;
    live.send(1, Command::Cancel)?;
    let rest = live.read_until(terminal)?;
    assert!(
        matches!(rest.last().map(|e| &e.body), Some(Event::Cancelled)),
        "{rest:?}"
    );
    assert!(!partial.exists());
    drop(live.stdin.take());
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// The app is lost while the job waits for the record: the worker cancels,
/// removes the file and exits.
#[test]
fn a_lost_app_while_waiting_for_the_record_leaves_no_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut live, partial, src) = held_job(dir.path())?;
    drop(live.stdin.take());
    let rest = live.read_until(terminal)?;
    assert!(
        matches!(rest.last().map(|e| &e.body), Some(Event::Cancelled)),
        "{rest:?}"
    );
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert!(!partial.exists());
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// The app refuses the temporary file because it does not hold it: the job
/// fails with that reason and removes the file.
#[test]
fn a_refused_temporary_file_fails_the_job_and_is_removed() -> TestResult {
    // The refusal of an app session that does not know the announced path.
    const UNKNOWN: &str = "Studio did not take the announced temporary file.";
    let dir = tempfile::tempdir()?;
    let (mut live, partial, src) = held_job(dir.path())?;
    live.send(
        1,
        Command::TempRecorded {
            partial: WirePath::from_path(&partial),
            failure: Some(UNKNOWN.into()),
        },
    )?;
    let rest = live.read_until(terminal)?;
    assert!(
        matches!(
            rest.last().map(|e| &e.body),
            Some(Event::Failed { failure, .. })
                if failure.code == FailureCode::Output && failure.message == UNKNOWN
        ),
        "{rest:?}"
    );
    assert!(!partial.exists());
    drop(live.stdin.take());
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// Closing the worker's input cancels the job; it still reports and cleans up.
#[test]
fn stdin_eof_mid_job_cancels() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = long_clip(dir.path())?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    live.read_until(|e| matches!(e, Event::Progress { .. }))?;
    drop(live.stdin.take());
    let rest = live.read_until(terminal)?;
    assert!(
        matches!(rest.last().map(|e| &e.body), Some(Event::Cancelled)),
        "{rest:?}"
    );
    assert!(read_message::<Event>(&mut live.stdout)?.is_none());
    assert_eq!(live.child.wait()?.code(), Some(0));
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// A killed worker cannot clean up: nothing is published, and its
/// temporary file `.<name>.<random>.partial` stays beside the destination.
#[test]
fn a_killed_worker_publishes_nothing_and_leaves_its_temporary_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = long_clip(dir.path())?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    let seen = live.read_until(|e| matches!(e, Event::Progress { .. }))?;
    live.child.kill()?;
    live.child.wait()?;
    assert!(!dst.exists());
    let announced: Vec<std::path::PathBuf> = seen
        .iter()
        .filter_map(|e| match &e.body {
            Event::Working { partial } => partial.to_path_buf().ok(),
            _ => None,
        })
        .collect();
    let left = leftovers(dir.path(), &[&src]);
    assert_eq!(
        left, announced,
        "the leftover is not what Working announced"
    );
    let names: Vec<String> = left
        .iter()
        .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
        .collect();
    assert!(
        matches!(names.as_slice(), [name] if name.starts_with(".out.ivf.") && name.ends_with(".partial")),
        "{names:?}"
    );
    Ok(())
}

/// A peer that stops reading stalls only the writer: the job finishes and
/// publishes, command replies back up, and once the peer reads again every
/// reply and the terminal event arrive.
#[test]
fn a_non_reading_peer_neither_deadlocks_nor_loses_the_terminal() -> TestResult {
    const REPLIES: u64 = 6000;
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    Clip::new(16, 8, "420", 4).write(&src)?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    // The job writes once its temporary file is answered.
    live.read_until(|e| matches!(e, Event::Working { .. }))?;
    let mut stdin = live.stdin.take().ok_or("no stdin")?;
    // More replies than the shared memory holds; written from another thread
    // because the worker stops reading once its reply backlog is full.
    let sent = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&sent);
    let flood = std::thread::spawn(move || -> std::io::Result<ChildStdin> {
        for id in 0..REPLIES {
            let mut bytes = Vec::new();
            let _ = write_message(
                &mut bytes,
                &Envelope::new(
                    100 + id,
                    Command::DescribeOptions {
                        schema: OPTIONS_SCHEMA_VERSION,
                        // The page with the most text, about 8 KB.
                        first: 5,
                        count: MAX_OPTIONS_PAGE_ITEMS,
                    },
                ),
            );
            stdin.write_all(&bytes)?;
            counter.store(id + 1, Ordering::Relaxed);
        }
        Ok(stdin)
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    while !dst.exists() {
        assert!(
            Instant::now() < deadline,
            "the job did not finish while stdout was unread"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The memory, the backlog and the input pipe are full when this stops.
    let mut before = 0;
    while before != sent.load(Ordering::Relaxed) || before == 0 {
        before = sent.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(before < REPLIES, "the worker did not wait for its reader");
    let mut stdout = Vec::new();
    let reader = std::thread::spawn(move || live.stdout.read_to_end(&mut stdout).map(|_| stdout));
    let stdin = flood.join().map_err(|_| "flood panicked")??;
    drop(stdin);
    let bytes = reader.join().map_err(|_| "reader panicked")??;
    assert!(bytes.len() > studio_ipc::CAPACITY, "{}", bytes.len());
    assert_eq!(live.child.wait()?.code(), Some(0));
    let mut events = Vec::new();
    let mut slice = bytes.as_slice();
    while let Some(event) = read_message::<Event>(&mut slice)? {
        events.push(event);
    }
    let replies = events
        .iter()
        .filter(|e| matches!(e.body, Event::OptionsDescribed { .. }))
        .count();
    assert_eq!(replies as u64, REPLIES);
    let ends: Vec<_> = events.iter().filter(|e| terminal(&e.body)).collect();
    assert!(
        matches!(
            ends.as_slice(),
            [Envelope {
                request_id: 1,
                body: Event::Completed { .. },
                ..
            }]
        ),
        "{ends:?}"
    );
    Ok(())
}

#[test]
fn help_is_truthful() -> TestResult {
    let output = run(&["--help"], &[])?;
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("worker") && text.contains("encode") && text.contains("preview"),
        "{text}"
    );
    Ok(())
}

#[test]
fn version_reports_build_and_protocol_identity() -> TestResult {
    let output = run(&["--version"], &[])?;
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains(&format!(
            "splot-studio-engine {}",
            env!("CARGO_PKG_VERSION")
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("protocol version: {PROTOCOL_VERSION}")),
        "{text}"
    );
    assert!(
        text.contains("AV2 Annex B length-delimited OBU stream"),
        "{text}"
    );
    Ok(())
}

#[test]
fn unknown_argument_is_a_usage_error() -> TestResult {
    for args in [&["--bogus"][..], &[], &["worker", "extra"], &["handshake"]] {
        let output = run(args, &[])?;
        assert_eq!(output.status.code(), Some(2), "args {args:?}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "args {args:?}");
        assert!(stderr(&output).contains("USAGE"), "args {args:?}");
    }
    Ok(())
}

/// The text `encode` command runs the same job path.
#[test]
fn encode_command_prints_the_job() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    Clip::new(16, 8, "420p10", 3).write(&src)?;
    let dst = dir.path().join("out.obu");
    let (Some(src_arg), Some(dst_arg)) = (src.to_str(), dst.to_str()) else {
        return Err("non-UTF-8 temp path".into());
    };
    let output = run(
        &[
            "encode", src_arg, dst_arg, "--output", "obu", "--preset", "10",
        ],
        &[],
    )?;
    let text = String::from_utf8(output.stdout)?;
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("completed frames=3"), "{text}");
    assert_eq!(text.matches(" working ").count(), 1, "{text}");
    assert!(text.contains(".out.obu."), "{text}");
    assert!(text.contains("check Structure: passed"), "{text}");
    let again = run(&["encode", src_arg, dst_arg], &[])?;
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8(again.stdout)?.contains("DestinationExists"));
    Ok(())
}

/// Events after the job's terminal event, once the worker has exited.
fn rest_after_exit(live: &mut Live) -> Result<Vec<Envelope<Event>>, Box<dyn Error>> {
    let mut rest = Vec::new();
    while let Some(event) = read_message::<Event>(&mut live.stdout)? {
        rest.push(event);
    }
    Ok(rest)
}

/// Waits for the worker to exit, killing it after `limit`.
fn exits_within(live: &mut Live, limit: Duration) -> Result<Option<i32>, Box<dyn Error>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = live.child.try_wait()? {
            return Ok(status.code());
        }
        if Instant::now() > deadline {
            live.child.kill()?;
            return Err("the worker did not exit in time".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Preset 10 can read 17 frames before it returns the first packet.
// Keep enough input for the next mini-GOP and an active FFmpeg pipe.
const CANCEL_FRAMES: usize = 40;

fn wait_for_packet_before_end(live: &mut Live) -> TestResult {
    let events = live.read_until(|e| {
        terminal(e) || matches!(e, Event::Progress { progress } if progress.frames_encoded >= 1)
    })?;
    assert!(
        matches!(events.last().map(|event| &event.body),
            Some(Event::Progress { progress }) if progress.frames_read < CANCEL_FRAMES as u64),
        "Expected an encoded packet before the input ended. Got {:?}.",
        events.last()
    );
    Ok(())
}

/// A cancel during one long codec call (a whole mini-GOP of 640x360 frames)
/// stops it cooperatively through the encoder's token: `Cancelled` well
/// before [`CANCEL_GRACE`] (the forced path cannot emit it earlier), the
/// temporary file removed, and the worker still serving until the end of
/// its input. The same through the end of input.
#[test]
fn a_cancel_inside_a_long_codec_call_is_bounded() -> TestResult {
    for by_eof in [false, true] {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("big.y4m");
        Clip::new(640, 360, "420", CANCEL_FRAMES).write(&src)?;
        let dst = dir.path().join("out.ivf");
        let mut live = Live::spawn()?;
        live.send(
            1,
            Command::Start {
                job: spec(&src, &dst, OutputKind::Ivf),
                live: None,
            },
        )?;
        wait_for_packet_before_end(&mut live)?;
        let asked = Instant::now();
        let stdin = if by_eof {
            drop(live.stdin.take());
            None
        } else {
            live.send(2, Command::Cancel)?;
            live.stdin.take()
        };
        let got = live.read_until(terminal)?;
        let latency = asked.elapsed();
        eprintln!("cooperative cancel (eof: {by_eof}) after {latency:?}");
        assert!(latency < CANCEL_GRACE / 2, "{latency:?}");
        assert!(
            matches!(got.last().map(|e| &e.body), Some(Event::Cancelled)),
            "{got:?}"
        );
        assert!(!dst.exists());
        assert_eq!(
            leftovers(dir.path(), &[&src]),
            Vec::<std::path::PathBuf>::new()
        );
        if let Some(stdin) = stdin {
            // Not abandoned: the reader still answers, and the worker exits
            // only once its input ends.
            live.stdin = Some(stdin);
            live.send(3, hello())?;
            assert!(matches!(live.next()?.body, Event::Hello { .. }));
            assert_eq!(live.child.try_wait()?, None);
            drop(live.stdin.take());
        }
        assert_eq!(exits_within(&mut live, Duration::from_secs(3))?, Some(0));
        assert_eq!(rest_after_exit(&mut live)?, Vec::new());
        assert!(!dst.exists());
        assert_eq!(
            leftovers(dir.path(), &[&src]),
            Vec::<std::path::PathBuf>::new()
        );
    }
    Ok(())
}

/// Cancels racing the end of a tiny job: always exactly one terminal event,
/// nothing after it, and the files match it.
#[test]
fn a_cancel_racing_completion_has_one_outcome() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    let clip = Clip::new(16, 8, "420", 2);
    clip.write(&src)?;
    let (mut completed, mut cancelled) = (0, 0);
    for round in 0..25_u64 {
        let dst = dir.path().join(format!("out-{round}.ivf"));
        let mut live = Live::spawn()?;
        live.send(
            1,
            Command::Start {
                job: spec(&src, &dst, OutputKind::Ivf),
                live: None,
            },
        )?;
        std::thread::sleep(Duration::from_millis(round));
        live.send(2, Command::Cancel)?;
        let mut events = live.read_until(terminal)?;
        drop(live.stdin.take());
        events.extend(rest_after_exit(&mut live)?);
        assert_eq!(live.child.wait()?.code(), Some(0));
        let ends: Vec<usize> = (0..events.len())
            .filter(|&i| terminal(&events[i].body))
            .collect();
        let [end] = ends.as_slice() else {
            return Err(format!("round {round}: {events:?}").into());
        };
        assert!(
            events[end + 1..].iter().all(|e| e.request_id != 1),
            "round {round}: job events after the terminal: {events:?}"
        );
        match &events[*end].body {
            Event::Completed { report } => {
                completed += 1;
                assert_eq!(report.frames, 2);
                assert_eq!(common::decode(&dst)?.len(), 2 * 16 * 8 * 3 / 2);
            }
            Event::Cancelled => {
                cancelled += 1;
                assert!(!dst.exists(), "round {round}");
            }
            other => return Err(format!("round {round}: {other:?}").into()),
        }
        let published: Vec<std::path::PathBuf> = (0..=round)
            .map(|r| dir.path().join(format!("out-{r}.ivf")))
            .filter(|p| p.exists())
            .collect();
        let mut keep: Vec<&Path> = vec![&src];
        keep.extend(published.iter().map(std::path::PathBuf::as_path));
        assert_eq!(
            leftovers(dir.path(), &keep),
            Vec::<std::path::PathBuf>::new(),
            "round {round}"
        );
    }
    eprintln!("completed {completed}, cancelled {cancelled}");
    Ok(())
}

/// A worker with `SPLOT_STUDIO_SYSTEM_FFMPEG` removed (or set, as Cargo
/// sets it for tests).
fn worker_with(opt_in: bool, stdin: &[u8]) -> Result<Output, Box<dyn Error>> {
    let memory = Memory::create()?;
    let mut command = Process::new(BIN);
    memory.share_with(&mut command).arg("worker");
    if !opt_in {
        command.env_remove(studio_engine::media::SYSTEM_OPT_IN);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The engine may exit before it reads everything; see `run`.
    let _ = child.stdin.take().map(|mut pipe| pipe.write_all(stdin));
    let mut output = child.wait_with_output()?;
    let bells = std::mem::take(&mut output.stdout);
    memory
        .receiver(bells.as_slice())
        .read_to_end(&mut output.stdout)?;
    Ok(output)
}

/// A small MP4 made by the `ffmpeg` on `PATH`.
fn mp4(
    dir: &Path,
    width: usize,
    height: usize,
    frames: usize,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let src = dir.join("in.mp4");
    common::make(
        &Clip::new(width, height, "420", frames),
        dir,
        &["-c:v", "libx264"],
        &src,
    )?;
    Ok(src)
}

#[test]
fn hello_reports_the_media_tool() -> TestResult {
    let output = worker_with(true, &hello_frame(1)?)?;
    let got = events(&output)?;
    let Some(Event::Hello { capabilities, .. }) = got.first().map(|e| &e.body) else {
        return Err(format!("{got:?}").into());
    };
    let tool = capabilities.media_tool.as_ref().ok_or("no media tool")?;
    assert_eq!(
        tool.origin,
        studio_domain::protocol::MediaToolOrigin::System
    );
    assert_ne!(tool.version, "");
    Ok(())
}

/// Without the opt-in and with nothing bundled, ordinary media files are
/// refused with `MediaToolMissing`, and Y4M still works.
#[test]
fn without_a_tool_only_y4m_is_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    let media = mp4(dir.path(), 16, 8, 2)?;
    let y4m = dir.path().join("in.y4m");
    Clip::new(16, 8, "420", 2).write(&y4m)?;
    let probe = |id, path: &Path| {
        frame(
            id,
            Command::Probe {
                source: WirePath::from_path(path),
                video_stream: None,
            },
        )
    };
    let mut input = hello_frame(1)?;
    input.extend(probe(2, &media)?);
    input.extend(probe(3, &y4m)?);
    let output = worker_with(false, &input)?;
    let got = events(&output)?;
    assert!(
        matches!(&got[0].body, Event::Hello { capabilities, .. } if capabilities.media_tool.is_none()),
        "{got:?}"
    );
    assert!(
        matches!(&got[1].body, Event::Failed { failure, .. } if failure.code == FailureCode::MediaToolMissing),
        "{got:?}"
    );
    assert!(matches!(&got[2].body, Event::Probed { .. }), "{got:?}");
    // A job on the media file fails the same way.
    let dst = dir.path().join("out.ivf");
    let output = worker_with(
        false,
        &frame(
            4,
            Command::Start {
                job: spec(&media, &dst, OutputKind::Ivf),
                live: None,
            },
        )?,
    )?;
    let got = events(&output)?;
    assert!(
        matches!(&got.last().map(|e| &e.body), Some(Event::Failed { failure, .. }) if failure.code == FailureCode::MediaToolMissing),
        "{got:?}"
    );
    assert!(!dst.exists());
    Ok(())
}

/// The first `PATH` directory holding `name`.
fn on_path(name: &str) -> Option<std::path::PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

/// Tools in the engine's `ffmpeg/` directory are used without the opt-in
/// and reported as bundled.
#[test]
fn tools_beside_the_engine_are_bundled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let engine = dir
        .path()
        .join(format!("engine{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(BIN, &engine)?;
    let tools = dir.path().join("ffmpeg");
    std::fs::create_dir(&tools)?;
    for name in ["ffmpeg", "ffprobe"] {
        let found = on_path(name).ok_or(format!("{name} is not on PATH"))?;
        let found = std::fs::canonicalize(found)?;
        let link = tools.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&found, &link)?;
        #[cfg(not(unix))]
        if std::fs::hard_link(&found, &link).is_err() {
            std::fs::copy(&found, &link)?;
        }
    }
    // Another test forking at this moment can still hold the copy open for
    // writing, and running it then fails as "text file busy": try again.
    let mut tries = 0;
    let output = loop {
        let run = Process::new(&engine)
            .arg("--version")
            .env_remove(studio_engine::media::SYSTEM_OPT_IN)
            .output();
        match run {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other?,
        }
    };
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("(Bundled,"), "{text}");
    Ok(())
}

/// The live `ffmpeg`/`ffprobe` children of `live` reading `needle`.
#[cfg(target_os = "linux")]
fn tools_of(live: &Live, needle: &Path) -> Vec<u32> {
    common::tool_children(live.child.id(), &needle.to_string_lossy())
}

/// A cancel inside a long codec call on the `FFmpeg` route stops
/// cooperatively and reaps the decoding `ffmpeg` before `Cancelled`;
/// nothing is published or left, and the worker exits on the end of input.
#[test]
fn a_cancel_leaves_no_ffmpeg_behind() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = mp4(dir.path(), 640, 360, CANCEL_FRAMES)?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    wait_for_packet_before_end(&mut live)?;
    #[cfg(target_os = "linux")]
    let decoders = tools_of(&live, &src);
    #[cfg(target_os = "linux")]
    assert_eq!(decoders.len(), 1, "one ffmpeg decodes: {decoders:?}");
    let asked = Instant::now();
    live.send(2, Command::Cancel)?;
    let got = live.read_until(terminal)?;
    assert!(asked.elapsed() < CANCEL_GRACE / 2, "{:?}", asked.elapsed());
    assert!(
        matches!(got.last().map(|e| &e.body), Some(Event::Cancelled)),
        "{got:?}"
    );
    #[cfg(target_os = "linux")]
    for pid in decoders {
        assert!(!common::alive_tool(pid), "ffmpeg {pid} outlived its job");
    }
    assert_eq!(live.child.try_wait()?, None);
    drop(live.stdin.take());
    assert_eq!(exits_within(&mut live, Duration::from_secs(3))?, Some(0));
    assert!(!dst.exists());
    assert_eq!(
        leftovers(dir.path(), &[&src]),
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

/// `kill -9` of the worker runs no code; its `ffmpeg` stops at its next
/// write to the closed pipe and is reaped by the system.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_worker_leaves_no_ffmpeg_running() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src = mp4(dir.path(), 640, 360, 12)?;
    let dst = dir.path().join("out.ivf");
    let mut live = Live::spawn()?;
    live.send(
        1,
        Command::Start {
            job: spec(&src, &dst, OutputKind::Ivf),
            live: None,
        },
    )?;
    live.read_until(|e| matches!(e, Event::Progress { .. }))?;
    let decoders = tools_of(&live, &src);
    assert_eq!(decoders.len(), 1, "{decoders:?}");
    live.child.kill()?;
    live.child.wait()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while decoders.iter().any(|&pid| common::alive_tool(pid)) {
        assert!(
            Instant::now() < deadline,
            "ffmpeg kept running after the worker was killed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!dst.exists());
    Ok(())
}

/// `encode` on a media file prints the inventory, and needs the
/// acknowledgement when something is left out.
#[test]
fn encode_command_reads_media_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clip = Clip::new(32, 16, "420", 3);
    let raw = dir.path().join("v.yuv");
    std::fs::write(&raw, clip.raw())?;
    let audio = dir.path().join("a.raw");
    std::fs::write(&audio, vec![0_u8; 3200])?;
    let src = dir.path().join("with audio.mkv");
    let mut args = clip.raw_input("yuv420p", &raw);
    args.extend(["-f", "s16le", "-ar", "8000", "-ac", "1", "-i"].map(str::to_owned));
    args.push(audio.to_string_lossy().into_owned());
    args.extend(["-map", "0", "-map", "1", "-c:v", "ffv1", "-c:a", "flac"].map(str::to_owned));
    args.push(src.to_string_lossy().into_owned());
    common::ffmpeg(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
    let dst = dir.path().join("out.obu");
    let (Some(src_arg), Some(dst_arg)) = (src.to_str(), dst.to_str()) else {
        return Err("non-UTF-8 temp path".into());
    };
    let refused = run(&["encode", src_arg, dst_arg, "--output", "obu"], &[])?;
    let text = String::from_utf8(refused.stdout)?;
    assert_eq!(refused.status.code(), Some(1), "{text}");
    assert!(
        text.contains("left out (video-only output)") && text.contains("1 audio"),
        "{text}"
    );
    assert!(text.contains("OmissionsNotAcknowledged"), "{text}");
    assert!(!dst.exists());
    let output = run(
        &[
            "encode",
            src_arg,
            dst_arg,
            "--output",
            "obu",
            "--stream",
            "0",
            "--acknowledge-omissions",
            "--preset",
            "10",
        ],
        &[],
    )?;
    let text = String::from_utf8(output.stdout)?;
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.contains("decoded by FFmpeg") && text.contains("<- encoded"),
        "{text}"
    );
    assert!(text.contains("completed frames=3"), "{text}");
    let wrong = run(&["encode", src_arg, dst_arg, "--stream", "1"], &[])?;
    assert!(String::from_utf8(wrong.stdout)?.contains("UnsupportedSource"));
    Ok(())
}
