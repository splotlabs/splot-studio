// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The encoder decision trace in the app: edits of the capture that the next
//! jobs ask for, the summary of the trace of a converted file, and the check
//! that the trace file still belongs to that file.
//!
//! The summary comes from the report of the job. The check asks an engine
//! process to read the trace file, the output and the source again. A value
//! that the trace does not have is shown as not recorded, never as zero.

use studio_domain::blocks::BlockRect;
use studio_domain::job::SourceFingerprint;
use studio_domain::protocol::Event;
use studio_domain::trace::{
    LEGACY_TRACE_SCHEMA, MAX_TRACE_BYTES, MAX_TRACE_EVENTS, TRACE_SCHEMA_VERSION, TraceOutcome,
    TraceRefusal, TraceRequest, TraceStatus, TraceStop, TraceSummary,
};

use crate::present::{bytes_exact, count, number};
use crate::queue::ItemId;

const MIB: u64 = 1024 * 1024;

/// Something the user did in the trace controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Turn the capture of the next jobs on or off.
    Toggle(bool),
    /// A typed value of the capture, by field ID.
    Edit {
        /// One of [`FIELDS`].
        id: String,
        /// The text as typed.
        text: String,
    },
    /// Record one kind of block event or not, by its request field name.
    Kind {
        /// `partition_trials`, `mode_trials` or `committed_blocks`.
        id: String,
        /// Whether to record it.
        on: bool,
    },
    /// Check the trace of the selected converted file.
    Verify,
}

/// The typed values of a capture: ID, label and help.
pub const FIELDS: [(&str, &str, &str); 5] = [
    (
        "first_frame",
        "First frame",
        "The number of the first traced frame. The first frame of the source is 1.",
    ),
    (
        "frame_count",
        "Frames",
        "The number of traced frames, in input order.",
    ),
    (
        "region",
        "Region",
        "x, y, width, height in coded luma samples. Empty traces the whole picture.",
    ),
    ("max_events", "Event limit", "1 to 131,072 events."),
    (
        "max_mib",
        "Event memory limit, MiB",
        "1 to 64. The encoder uses several times this memory while it codes a traced frame.",
    ),
];

/// The text of field `id` of `request`.
#[must_use]
pub fn field_text(request: &TraceRequest, id: &str) -> String {
    match id {
        "first_frame" => number(request.first_frame).to_string(),
        "frame_count" => request.frame_count.to_string(),
        "region" => request.region.map_or_else(String::new, |region| {
            format!(
                "{}, {}, {}, {}",
                region.x, region.y, region.width, region.height
            )
        }),
        "max_events" => request.max_events.to_string(),
        "max_mib" => (request.max_bytes / MIB).to_string(),
        _ => String::new(),
    }
}

/// `request` with field `id` set from `text`.
///
/// # Errors
/// What to type instead. The request does not change.
pub fn edit(mut request: TraceRequest, id: &str, text: &str) -> Result<TraceRequest, String> {
    let text = text.trim();
    match id {
        "first_frame" => {
            request.first_frame = text
                .parse::<u64>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .ok_or("Enter the number of the first frame: 1 or more.")?;
        }
        "frame_count" => {
            request.frame_count = text
                .parse()
                .ok()
                .filter(|count| *count > 0)
                .ok_or("Enter the number of frames: 1 or more.")?;
        }
        "region" => {
            request.region = if text.is_empty() {
                None
            } else {
                let values: Vec<u32> = text
                    .split(',')
                    .map(|value| value.trim().parse())
                    .collect::<Result<_, _>>()
                    .map_err(|_| REGION)?;
                let [x, y, width, height] = values[..] else {
                    return Err(REGION.into());
                };
                let region = BlockRect {
                    x,
                    y,
                    width,
                    height,
                };
                if !region.is_valid() {
                    return Err(REGION.into());
                }
                Some(region)
            };
        }
        "max_events" => {
            request.max_events = text
                .parse()
                .ok()
                .filter(|events| (1..=MAX_TRACE_EVENTS).contains(events))
                .ok_or_else(|| {
                    format!(
                        "Enter an event limit from 1 to {}.",
                        count(MAX_TRACE_EVENTS.into())
                    )
                })?;
        }
        "max_mib" => {
            request.max_bytes = text
                .parse::<u64>()
                .ok()
                .filter(|mib| (1..=MAX_TRACE_BYTES / MIB).contains(mib))
                .map(|mib| mib * MIB)
                .ok_or_else(|| {
                    format!(
                        "Enter a memory limit from 1 to {} MiB.",
                        MAX_TRACE_BYTES / MIB
                    )
                })?;
        }
        _ => return Err("This value cannot be edited.".into()),
    }
    if request.is_valid() {
        Ok(request)
    } else {
        Err("The frame range is too large.".into())
    }
}

const REGION: &str =
    "Enter x, y, width and height as four whole numbers with commas, or leave the region empty.";

/// `request` with the event kind `id` on or off.
#[must_use]
pub fn set_kind(mut request: TraceRequest, id: &str, on: bool) -> TraceRequest {
    match id {
        "partition_trials" => request.kinds.partition_trials = on,
        "mode_trials" => request.kinds.mode_trials = on,
        "committed_blocks" => request.kinds.committed_blocks = on,
        _ => {}
    }
    request
}

/// Where the check of a trace file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// An engine process reads the files.
    Checking,
    /// The trace file names exactly the output, source, settings and codec
    /// of the job. This is what the file holds.
    Attached(Box<TraceSummary>),
    /// The trace file is not evidence for the job.
    Refused(TraceRefusal),
    /// The check did not finish.
    Stopped(String),
}

/// The trace state of the session: the answer to the last edit of the
/// capture, and the check of one converted file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trace {
    /// Why the last edit was refused; empty after an accepted edit.
    pub error: String,
    /// Counts the answers to edits.
    pub revision: i32,
    next_request: u64,
    check: Option<(ItemId, u64, Verdict)>,
}

impl Trace {
    /// Records the answer to an edit.
    pub fn answered(&mut self, error: Option<String>) {
        self.error = error.unwrap_or_default();
        self.revision = self.revision.wrapping_add(1);
    }

    /// The pair reader replaces the worker for the individual trace.
    pub(crate) fn clear_check(&mut self) {
        self.check = None;
    }

    /// Starts the check of `item` and returns its request ID. An earlier
    /// check has no answer after this.
    pub fn begin(&mut self, item: ItemId) -> u64 {
        self.next_request += 1;
        self.check = Some((item, self.next_request, Verdict::Checking));
        self.next_request
    }

    /// Takes the answer of the engine to request `request`. Returns whether
    /// it was the answer to the current check.
    pub fn event(&mut self, request: u64, event: Event) -> bool {
        let Some((_, current, verdict @ Verdict::Checking)) = &mut self.check else {
            return false;
        };
        if *current != request {
            return false;
        }
        *verdict = match event {
            Event::TraceAssociated { summary } => Verdict::Attached(summary),
            Event::TraceRefused { refusal } => Verdict::Refused(refusal),
            Event::Error { message, .. } => Verdict::Stopped(message),
            _ => return false,
        };
        true
    }

    /// The verdict of the last check, of any file.
    #[must_use]
    pub fn last_verdict(&self) -> Option<&Verdict> {
        self.check.as_ref().map(|(_, _, verdict)| verdict)
    }

    /// Whether `request` is the check that waits for its answer.
    #[must_use]
    pub fn awaits(&self, request: u64) -> bool {
        matches!(&self.check, Some((_, current, Verdict::Checking)) if *current == request)
    }

    /// The engine process ended. Returns whether a check had no answer.
    pub fn interrupted(&mut self, why: &str) -> bool {
        match &mut self.check {
            Some((_, _, verdict @ Verdict::Checking)) => {
                *verdict = Verdict::Stopped(why.to_owned());
                true
            }
            _ => false,
        }
    }

    /// The file and the summary of the last check, when it attached the trace.
    #[must_use]
    pub fn attached(&self) -> Option<(ItemId, &TraceSummary)> {
        match &self.check {
            Some((item, _, Verdict::Attached(summary))) => Some((*item, summary)),
            _ => None,
        }
    }

    /// The check of `item`, when the last check was of that file.
    #[must_use]
    pub fn verdict(&self, item: ItemId) -> Option<&Verdict> {
        self.check
            .as_ref()
            .filter(|(checked, _, _)| *checked == item)
            .map(|(_, _, verdict)| verdict)
    }
}

/// What the window shows of the trace of one converted file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResultView {
    /// Whether the events are all the events of the request, in words.
    pub status: String,
    /// The status is not "complete".
    pub status_problem: bool,
    /// Label and value of each fact.
    pub facts: Vec<(&'static str, String)>,
    /// The result of the check; empty before a check.
    pub verdict: String,
    /// The check refused the trace file or did not finish.
    pub verdict_problem: bool,
    /// A check can start.
    pub can_verify: bool,
}

fn stop_text(stop: TraceStop) -> &'static str {
    match stop {
        TraceStop::Budget => "A limit stopped the capture.",
        TraceStop::CaptureFailed => "The encoder could not record an event.",
        TraceStop::EncodeFailed => "The encoder failed or was cancelled.",
        TraceStop::Unfinished => {
            "The encode ended before the encoder committed each selected frame."
        }
        TraceStop::NoFrame => "The encoder coded no frame of the selected range.",
    }
}

fn status_text(status: TraceStatus) -> String {
    match status {
        TraceStatus::Complete => "Complete. The trace has each event of its request.".into(),
        TraceStatus::Partial(stop) => format!(
            "Partial. {} The trace has the events before the stop.",
            stop_text(stop)
        ),
        TraceStatus::Dropped(stop) => format!("Empty. {} The trace has no event.", stop_text(stop)),
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// The frames and the region of a request, in words.
pub(crate) fn scope(request: &TraceRequest) -> String {
    let last = request.first_frame + (request.frame_count - 1);
    let frames = if request.frame_count == 1 {
        format!("Input frame {}", count(number(request.first_frame)))
    } else {
        format!(
            "Input frames {} to {}",
            count(number(request.first_frame)),
            count(number(last))
        )
    };
    let region = request.region.map_or_else(
        || "Whole picture".to_owned(),
        |region| {
            format!(
                "{} x {} luma samples at x {}, y {}",
                region.width, region.height, region.x, region.y
            )
        },
    );
    format!("{frames}. {region}.")
}

/// The number of events of each kind, in words.
fn events(summary: &TraceSummary) -> String {
    let (kinds, counts) = (summary.request.kinds, &summary.counts);
    // A kind that the job did not ask for has no count. Zero would say that
    // the encoder tried nothing.
    let kind = |wanted: bool, n: u64, one: &str, many: &str| {
        if wanted {
            plural(n, one, many)
        } else {
            format!("{many} not requested")
        }
    };
    let parts = [
        format!(
            "{} ({} replaced)",
            plural(counts.frames, "frame coding", "frame codings"),
            count(counts.recoded)
        ),
        plural(
            counts.superblocks,
            "superblock search",
            "superblock searches",
        ),
        kind(
            kinds.partition_trials,
            counts.partition_trials,
            "partition trial",
            "partition trials",
        ),
        kind(
            kinds.mode_trials,
            counts.mode_trials,
            "mode trial",
            "mode trials",
        ),
        kind(
            kinds.committed_blocks,
            counts.committed_nodes,
            "committed node",
            "committed nodes",
        ),
    ];
    format!("{}: {}", count(counts.events()), parts.join(", "))
}

/// The schema identity shown for a current, legacy or unsupported capture.
#[must_use]
pub fn schema_label(schema: u32) -> String {
    if matches!(schema, LEGACY_TRACE_SCHEMA | TRACE_SCHEMA_VERSION) {
        format!("Trace schema {schema}")
    } else {
        format!(
            "Trace schema {schema}. Studio reads schemas {LEGACY_TRACE_SCHEMA} and {TRACE_SCHEMA_VERSION}."
        )
    }
}

fn facts(summary: &TraceSummary) -> Vec<(&'static str, String)> {
    let request = &summary.request;
    let dropped = match (summary.status, summary.dropped_events) {
        (TraceStatus::Complete, 0) => "None".to_owned(),
        (_, dropped) => format!(
            "{} of the traced frames. Frames after the stop are not traced and not counted.",
            plural(dropped, "event", "events")
        ),
    };
    let name = summary
        .sidecar
        .to_path_buf()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let schema = schema_label(summary.schema);
    vec![
        ("Scope", scope(request)),
        (
            "Limits",
            format!(
                "{}, {} MiB of event memory",
                plural(request.max_events.into(), "event", "events"),
                request.max_bytes / MIB
            ),
        ),
        ("Events", events(summary)),
        ("Not recorded", dropped),
        (
            "Trace file",
            format!("{name} · {}", bytes_exact(summary.bytes)),
        ),
        (
            "Output",
            format!(
                "SHA-256 {} · {}",
                summary.output.sha256,
                bytes_exact(summary.output.bytes)
            ),
        ),
        (
            "Identity",
            format!("Splot {} · {schema}", summary.codec_revision),
        ),
    ]
}

/// Why a check did not attach a trace, in words.
#[must_use]
pub fn refusal_text(refusal: &TraceRefusal) -> String {
    match refusal {
        TraceRefusal::Unreadable { message }
        | TraceRefusal::Incompatible { message }
        | TraceRefusal::Corrupt { message } => message.clone(),
        TraceRefusal::UnknownSchema { found } => format!(
            "The trace file has schema {found}. Studio reads schemas {LEGACY_TRACE_SCHEMA} and {TRACE_SCHEMA_VERSION}."
        ),
        TraceRefusal::WrongOutput => {
            "The trace file names an output with other bytes than this file.".into()
        }
        TraceRefusal::WrongSource => {
            "The trace file names another source, or the source changed after the encode.".into()
        }
        TraceRefusal::WrongConfiguration => {
            "The trace file names other encoder settings than this job.".into()
        }
        TraceRefusal::WrongCodec { found } => format!(
            "The trace file names Splot {found}. This Studio and this job use another codec revision or option schema."
        ),
    }
}

/// What a check compares of the source file: the size, and the
/// modification time when the file system reported one for the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceMatch {
    /// The size and the modification time.
    SizeAndTime,
    /// The size only. The file system reported no modification time.
    SizeOnly,
}

impl SourceMatch {
    /// What a check compares of a source that the job recorded as `job`.
    #[must_use]
    pub const fn of(job: SourceFingerprint) -> Self {
        if job.modified.is_some() {
            Self::SizeAndTime
        } else {
            Self::SizeOnly
        }
    }

    /// What a check compares of the source of item `item`. An item without
    /// a recorded job is said to match by size only.
    #[must_use]
    pub fn of_item(state: &crate::state::AppState, item: ItemId) -> Self {
        state
            .trace_job_of(item)
            .map_or(Self::SizeOnly, |(_, job)| Self::of(job.fingerprint))
    }

    /// "The source matched by …" in words.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::SizeAndTime => "size and modification time only",
            Self::SizeOnly => "size only",
        }
    }
}

/// The trace of a converted file as the window shows it. `source` says
/// what a check compares of the source.
#[must_use]
pub fn result_view(
    outcome: &TraceOutcome,
    verdict: Option<&Verdict>,
    source: SourceMatch,
) -> ResultView {
    let summary = match (outcome, verdict) {
        // After a check, the facts are those that the engine read from the file.
        (_, Some(Verdict::Attached(summary))) | (TraceOutcome::Written { summary }, _) => summary,
        (TraceOutcome::NotWritten { reason }, _) => {
            return ResultView {
                status: format!(
                    "No trace file. The encode is complete, but Studio could not write the trace: {reason}"
                ),
                status_problem: true,
                ..ResultView::default()
            };
        }
    };
    let (verdict_text, verdict_problem) = match verdict {
        None => (String::new(), false),
        Some(Verdict::Checking) => (
            "Reading the trace file, the output and the source…".to_owned(),
            false,
        ),
        Some(Verdict::Attached(_)) => (
            format!(
                "Verified. The trace file names this output (SHA-256 digest), these settings \
                 and this codec. The source matched by {}.",
                source.text()
            ),
            false,
        ),
        Some(Verdict::Refused(refusal)) => {
            (format!("Not attached. {}", refusal_text(refusal)), true)
        }
        Some(Verdict::Stopped(why)) => (format!("The check did not finish. {why}"), true),
    };
    ResultView {
        status: status_text(summary.status),
        status_problem: summary.status != TraceStatus::Complete,
        facts: facts(summary),
        verdict: verdict_text,
        verdict_problem,
        can_verify: verdict != Some(&Verdict::Checking),
    }
}

#[cfg(test)]
mod tests;
