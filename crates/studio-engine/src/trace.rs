// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Encoder decision traces: the capture of a job, the sidecar next to its
//! output, and the check that attaches a sidecar to an encode.
//!
//! A job that asks for a trace starts the capture before its first frame. The
//! encoder writes the same packets with and without a capture. With the
//! temporary file of the output, the job creates and announces a temporary
//! file for the sidecar beside it. After the output is verified, the job
//! writes the sidecar to that file, publishes the output, and then publishes
//! the sidecar. Both publications refuse to replace a file. A trace that
//! cannot be written does not fail the encode: the job reports that there is
//! no sidecar.
//!
//! [`Sidecar`] reads and checks a sidecar in one pass, and [`associate`]
//! checks that one belongs to an encode. The format is in
//! [`studio_domain::trace`].

use std::collections::BTreeMap;
use std::path::Path;

use sha2::{Digest, Sha256};
use splot_encode::trace::{
    DecisionKind, DecisionTrace, DecisionTraceRequest, DecisionTraceStatus, DecisionTraceStop,
};
use splot_encode::{Encoder, PlaneRect};
use studio_domain::compare::metrics::PictureFormat;
use studio_domain::job::WirePath;
use studio_domain::options::{EffectiveOption, OptionValue};
use studio_domain::protocol::Event;
use studio_domain::trace::pair::{Binding, COST_SCHEMA};
use studio_domain::trace::{
    FileDigest, MAX_MANIFEST_BYTES, PREPROCESSING_KEYS, TRACE_SCHEMA_VERSION, TraceIdentity,
    TraceManifest, TraceOutcome, TraceRequest, TraceStatus, TraceStop, TraceSummary,
    TruncationPolicy, sidecar_path,
};
use tempfile::NamedTempFile;

use crate::job::{Control, Stop};
use crate::output;

mod decisions;
mod events;
mod sidecar;

pub use decisions::Decisions;
pub(crate) use sidecar::Pair;
pub use sidecar::{Sidecar, associate, attach, digest};

/// Starts the capture of `request` on an encoder that has no frame yet.
///
/// # Errors
/// A message when the request is outside its limits.
pub(crate) fn start(encoder: &mut Encoder, request: &TraceRequest) -> Result<(), String> {
    let outside = || "trace: The capture request is outside its limits.".to_owned();
    if !request.is_valid() {
        return Err(outside());
    }
    let size = |value: u32| usize::try_from(value).map_err(|_| outside());
    let frames = request.first_frame..request.first_frame + request.frame_count;
    let mut native = DecisionTraceRequest::new(
        frames,
        size(request.max_events)?,
        usize::try_from(request.max_bytes).unwrap_or(usize::MAX),
    );
    if let Some(region) = request.region {
        let rect = PlaneRect::new(
            size(region.x)?,
            size(region.y)?,
            size(region.width)?,
            size(region.height)?,
        )
        .map_err(|_| outside())?;
        native = native.with_region(rect);
    }
    for (wanted, kind) in [
        (
            request.kinds.partition_trials,
            DecisionKind::PartitionTrials,
        ),
        (request.kinds.mode_trials, DecisionKind::ModeTrials),
        (
            request.kinds.committed_blocks,
            DecisionKind::CommittedBlocks,
        ),
    ] {
        if wanted {
            native = native.with_kind(kind);
        }
    }
    encoder.start_decision_trace(native);
    Ok(())
}

/// The effective options in the job policy events.
pub(crate) fn effective(policy: &[Event]) -> Vec<EffectiveOption> {
    policy
        .iter()
        .filter_map(|event| match event {
            Event::JobPolicy { values, .. } => Some(values.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect()
}

const fn status(status: DecisionTraceStatus) -> Option<TraceStatus> {
    const fn stop(stop: DecisionTraceStop) -> Option<TraceStop> {
        Some(match stop {
            DecisionTraceStop::Budget => TraceStop::Budget,
            DecisionTraceStop::CaptureFailed => TraceStop::CaptureFailed,
            DecisionTraceStop::EncodeFailed => TraceStop::EncodeFailed,
            DecisionTraceStop::Unfinished => TraceStop::Unfinished,
            DecisionTraceStop::NoFrame => TraceStop::NoFrame,
            _ => return None,
        })
    }
    match status {
        DecisionTraceStatus::Complete => Some(TraceStatus::Complete),
        DecisionTraceStatus::Partial(why) => match stop(why) {
            Some(why) => Some(TraceStatus::Partial(why)),
            None => None,
        },
        DecisionTraceStatus::Dropped(why) => match stop(why) {
            Some(why) => Some(TraceStatus::Dropped(why)),
            None => None,
        },
        _ => None,
    }
}

fn preprocessing(options: &[EffectiveOption]) -> BTreeMap<String, OptionValue> {
    options
        .iter()
        .filter(|option| PREPROCESSING_KEYS.contains(&option.key.as_str()))
        .map(|option| (option.key.clone(), option.value.clone()))
        .collect()
}

/// A sidecar in a temporary file beside the output.
pub(crate) struct Pending {
    temp: NamedTempFile,
    summary: TraceSummary,
}

/// Retain the source content and conversion identity without recording paths.
pub(crate) fn binding(identity: &crate::artifact::SourceIdentity) -> Binding {
    let facts = &identity.facts;
    Binding {
        source: FileDigest {
            sha256: identity.sha256.clone(),
            bytes: facts.fingerprint.len,
        },
        format: PictureFormat {
            width: facts.width,
            height: facts.height,
            bit_depth: facts.bit_depth,
            chroma: facts.chroma,
        },
        frame_rate: facts.frame_rate,
        adapter: identity
            .adapter
            .as_ref()
            .map(|value| Sha256::digest(value.as_bytes()).into()),
        cost_schema: COST_SCHEMA,
    }
}

/// What the job knows of its encode when it writes the sidecar.
pub(crate) struct Capture {
    pub(crate) pairing: Binding,
    pub(crate) request: TraceRequest,
    pub(crate) identity: TraceIdentity,
    pub(crate) effective: Vec<EffectiveOption>,
}

/// Creates the empty temporary file of the sidecar of `destination`.
///
/// # Errors
/// Why there is no sidecar. The encode is not affected.
pub(crate) fn create(destination: &Path, control: &dyn Control) -> Result<NamedTempFile, String> {
    // The control removes the file if the job is abandoned.
    let mut made = None;
    control.hold_temp(&mut || {
        let temp = output::prepare_new(&sidecar_path(destination));
        let held = temp.as_ref().ok().map(|temp| temp.path().to_path_buf());
        made = Some(temp);
        held
    });
    made.ok_or("The job stopped before the trace file was created.")?
        .map_err(|stop| stop.to_string())
}

/// Writes the sidecar of `trace` to `temp`, the file of [`create`].
///
/// # Errors
/// Why there is no sidecar. The encode is not affected.
pub(crate) fn prepare(
    trace: Option<DecisionTrace>,
    capture: Capture,
    temp: NamedTempFile,
    destination: &Path,
) -> Result<Pending, String> {
    const UNKNOWN: &str =
        "The encoder returned a trace value that this Studio build does not know.";
    let trace = trace.ok_or("The encoder returned no trace.")?;
    let status = status(trace.status).ok_or(UNKNOWN)?;
    let events = trace
        .events
        .iter()
        .map(events::event)
        .collect::<Option<Vec<_>>>()
        .ok_or(UNKNOWN)?;
    let records = sidecar::Records::index(events, capture.request.max_events)?;
    let preprocessing = preprocessing(&capture.effective);
    let manifest = TraceManifest {
        schema: TRACE_SCHEMA_VERSION,
        pairing: Some(capture.pairing),
        engine: crate::build_identity(),
        identity: capture.identity,
        effective: capture.effective,
        preprocessing,
        request: capture.request,
        status,
        truncation: TruncationPolicy::StopAtFirstOverflow,
        counts: records.counts,
        dropped_events: trace.dropped_events,
    };
    let json = serde_json::to_vec(&manifest).map_err(|error| error.to_string())?;
    if json.len() > MAX_MANIFEST_BYTES as usize {
        return Err("The manifest of the trace is over its size limit.".into());
    }
    let path = sidecar_path(destination);
    let write = |error: std::io::Error| format!("cannot write the trace file: {error}");
    let (bytes, digest) = sidecar::write(
        std::io::BufWriter::new(temp.as_file()),
        manifest.schema,
        &json,
        &records,
    )
    .map_err(write)?;
    temp.as_file().sync_all().map_err(write)?;
    Ok(Pending {
        temp,
        summary: TraceSummary::new(WirePath::from_path(&path), bytes, &manifest, digest),
    })
}

/// Moves a prepared sidecar next to the published output `destination`,
/// without replacing a file.
pub(crate) fn publish(pending: Result<Pending, String>, destination: &Path) -> TraceOutcome {
    let published = pending.and_then(|pending| {
        output::publish(pending.temp, &sidecar_path(destination))
            .map(|_| pending.summary)
            .map_err(|stop: Stop| stop.to_string())
    });
    match published {
        Ok(summary) => TraceOutcome::Written {
            summary: Box::new(summary),
        },
        Err(reason) => TraceOutcome::NotWritten { reason },
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use studio_domain::trace::record::{TraceEvent, TraceFrame, TraceFrameOutcome, TraceFrameType};

    use super::sidecar::{Records, write};

    /// Accepts `room` bytes, as a disk that fills.
    struct Full {
        room: usize,
    }

    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.room {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.room -= bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_sink_that_fails_gives_an_error_at_each_part_of_the_file() -> Result<(), &'static str> {
        let records = Records::index(Vec::new(), 1)?;
        let manifest = br#"{"schema":1}"#;
        let complete = 40 + manifest.len() + 32;
        assert_eq!(
            write(Full { room: complete }, 1, manifest, &records)
                .ok()
                .map(|(bytes, _)| bytes),
            Some(complete as u64)
        );
        for room in [0, 39, 40, complete - 33, complete - 1] {
            let error = write(Full { room }, 1, manifest, &records).err();
            assert_eq!(
                error.map(|error| error.kind()),
                Some(io::ErrorKind::StorageFull),
                "{room}"
            );
        }
        // A manifest over the reader's limit is not written.
        let huge = vec![b' '; 1024 * 1024 + 1];
        assert!(write(Full { room: usize::MAX }, 1, &huge, &records).is_err());
        Ok(())
    }

    #[test]
    fn a_trace_with_more_events_than_its_request_is_not_written() {
        let frame = TraceEvent::Frame(TraceFrame {
            coding_index: 0,
            display_index: 0,
            planned_type: TraceFrameType::Key,
            layer: 0,
            complexity: 1,
            min_complexity: 1,
            qindex_offset: 0,
            bit_depth: 8,
            pts: 0,
            attempt: 0,
            qindex: 100,
            bits: 8,
            buffer_room_bits: None,
            outcome: TraceFrameOutcome::Recoded,
        });
        // The codec says that it keeps at most the limit of the request. A
        // trace with more is refused, and the job reports why it has no sidecar.
        assert!(Records::index(vec![frame; 3], 3).is_ok());
        assert_eq!(
            Records::index(vec![frame; 4], 3).err(),
            Some("The trace has more events than the event limit of its request.")
        );
    }
}
