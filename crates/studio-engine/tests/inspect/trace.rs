// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The decision trace check, answered by the real inspect process for an
//! encode that the job path made here.

#[path = "trace/pair.rs"]
mod pair;

use std::fs;

use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::settings::OutputKind;
use studio_domain::trace::{
    TraceAssociation, TraceOutcome, TraceRefusal, TraceRequest, sidecar_path,
};
use studio_engine::job::options_identity;

use super::common::{run_job, spec};
use super::{Clip, Inspect, TestResult};

#[test]
fn the_inspect_process_attaches_a_trace_only_to_its_encode() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.y4m");
    Clip::new(64, 48, "420p10", 2).write(&source)?;
    let output = dir.path().join("clip.obu");
    let mut job = spec(&source, &output, OutputKind::Av2AnnexB);
    job.trace = Some(Box::new(TraceRequest::default()));
    let (_, end) = run_job(job.clone(), |_, _| {});
    let Event::Completed { report } = end else {
        return Err(format!("{end:?}").into());
    };
    let Some(TraceOutcome::Written { summary }) = report.trace else {
        return Err(format!("{:?}", report.trace).into());
    };
    let association = TraceAssociation {
        sidecar: summary.sidecar.clone(),
        output: job.destination.clone(),
        source: job.source.clone(),
        fingerprint: job.fingerprint,
        video_stream: job.video_stream,
        settings: job.settings.clone(),
        options: options_identity(),
    };
    let ask = |inspect: &mut Inspect, job: &TraceAssociation| {
        inspect.ask(Command::TraceAssociate {
            job: Box::new(job.clone()),
        })
    };

    let mut inspect = Inspect::spawn()?;
    assert_eq!(
        ask(&mut inspect, &association)?,
        Event::TraceAssociated {
            summary: summary.clone()
        }
    );
    let mut other = association.clone();
    other.settings.values.insert(
        "film_grain".into(),
        studio_domain::options::OptionValue::Bool(true),
    );
    assert_eq!(
        ask(&mut inspect, &other)?,
        Event::TraceRefused {
            refusal: TraceRefusal::WrongConfiguration
        }
    );
    let path = sidecar_path(&output);
    let mut bytes = fs::read(&path)?;
    bytes.truncate(bytes.len() / 2);
    fs::write(&path, bytes)?;
    assert!(matches!(
        ask(&mut inspect, &association)?,
        Event::TraceRefused {
            refusal: TraceRefusal::Corrupt { .. }
        }
    ));

    for mode in ["worker", "preview"] {
        let mut process = Inspect::spawn_mode(mode)?;
        assert!(
            matches!(
                ask(&mut process, &association)?,
                Event::Error {
                    code: ErrorCode::WrongState,
                    ..
                }
            ),
            "{mode}"
        );
    }
    Ok(())
}
