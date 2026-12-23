// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display text for the Compare workspace. Every line states what the
//! engine read or what the job recorded. A value that is not known is
//! named as unknown.

use std::fmt::Write as _;

use studio_domain::compare::{
    AlignmentBasis, Clock, ClockFault, ComparisonSession, ComparisonSetup, Compatibility,
    ConfigCell, ConfigComparison, ConfigDifference, ConfigPair, DomainMismatch, DomainProperty,
    EncodeProvenance, ExternalReference, MAX_CLOCK_RUNS, MAX_OPERATING_POINTS, Mapping, Reference,
    ReferenceFormat, SampleDomain, Segment, Side, SideFacts, StreamInput,
};
use studio_domain::job::{ChromaLayout, Rational, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;

use super::{bytes, chroma, file_name, frame_rate, number};
use crate::analysis::layers::selection_name;
use crate::compare::{Compare, OperationKind, ReadProgress, Status};

/// The most alignment segments listed.
const SEGMENT_LINES: usize = 6;

/// Which state the workspace shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// No pair.
    Empty,
    /// The engine reads the files.
    Reading,
    /// Both sides are read.
    Ready,
    /// The pair cannot be compared.
    Failed,
}

/// One side card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SideText {
    /// The file name, or what to choose.
    pub name: String,
    /// What is known about the side, one fact per line.
    pub lines: Vec<String>,
    /// Values that must stay exact: the digest and the path.
    pub exact: Vec<String>,
    /// The decoder selections that the side offers: the stream default,
    /// then the operating points that the read stream declares. Empty when
    /// the stream declares none.
    pub points: Vec<String>,
    /// The selected operating point, as an index into `points`.
    pub point: usize,
    /// Another operating point can be chosen.
    pub can_choose_point: bool,
    /// Why no other operating point can be chosen, when `points` is shown.
    pub point_reason: String,
}

/// One option that the two encode jobs did not set alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingText {
    /// The option key.
    pub key: String,
    /// The value of side A and how it was set.
    pub a: String,
    /// The value of side B and how it was set.
    pub b: String,
    /// How the two differ.
    pub difference: &'static str,
}

/// Everything the Compare workspace shows.
// Each flag is one independent display state.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The state.
    pub state: State,
    /// Guidance, progress or the failure.
    pub message: String,
    /// A change that did not stop the comparison.
    pub notice: String,
    /// How far the engine has read the side it reads now, while it reads.
    pub progress: String,
    /// The notice is a problem, not the result of a check.
    pub notice_problem: bool,
    /// Separate drag-and-drop guidance or refusal notice.
    pub drop_notice: String,
    /// Whether `drop_notice` is a problem rather than informational guidance.
    pub drop_notice_problem: bool,
    /// Whether dropping a file into Compare is blocked by an active pass.
    pub drop_busy: bool,
    /// Whether the next dropped AV2 stream targets Side A (otherwise Side B).
    pub drop_targets_side_a: bool,
    /// Monotonic counter incremented when a new reference draft is opened or replaced.
    pub reference_draft_seq: i32,
    /// Side A.
    pub a: SideText,
    /// Side B.
    pub b: SideText,
    /// Whether sample values can be compared.
    pub verdict: String,
    /// Numerical comparison is not available.
    pub verdict_problem: bool,
    /// The reasons and the caveats.
    pub verdict_details: Vec<String>,
    /// The alignment bases the pair can use.
    pub basis_labels: Vec<&'static str>,
    /// The basis in use, as an index into the labels.
    pub basis_index: usize,
    /// The offset from side A to side B, when the basis is an index offset.
    pub offset: Option<i64>,
    /// The largest offset that can match a picture.
    pub offset_limit: u64,
    /// The result of the alignment.
    pub alignment: String,
    /// The basis gives no mapping.
    pub alignment_problem: bool,
    /// The first segments of the mapping.
    pub segments: Vec<String>,
    /// The decoder applies film grain when the stream signals it.
    pub grain: bool,
    grain_summary: &'static str,
    /// What is known about the settings of both sides.
    pub settings_status: String,
    /// The settings that differ.
    pub settings: Vec<SettingText>,
    /// All of the above as plain text.
    pub summary: String,
}

/// The alignment bases a pair can use, in the order of their labels.
fn bases(setup: &ComparisonSetup) -> Vec<(AlignmentBasis, &'static str)> {
    let offset = match setup.basis {
        AlignmentBasis::AssumedOffset { offset } => offset,
        _ => 0,
    };
    let mut bases = vec![
        (AlignmentBasis::Timestamps, "Exact timestamps"),
        (
            AlignmentBasis::AssumedOffset { offset },
            "Assumed index offset",
        ),
    ];
    if setup.common_source().is_some() {
        bases.insert(
            0,
            (AlignmentBasis::Provenance, "Frame order of the encode job"),
        );
    }
    bases
}

/// The basis at `index` of the labels the workspace shows.
#[must_use]
pub fn basis_at(compare: &Compare, index: usize) -> Option<AlignmentBasis> {
    let setup = compare.status().setup()?;
    bases(setup).get(index).map(|(basis, _)| *basis)
}

fn path_text(path: &WirePath) -> String {
    path.to_path_buf().map_or_else(
        |_| "The path was written on another kind of system.".to_owned(),
        |path| path.display().to_string(),
    )
}

pub(crate) fn name_text(path: &WirePath) -> String {
    path.to_path_buf()
        .map_or_else(|_| "Unreadable path".to_owned(), |path| file_name(&path))
}

fn short(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}

/// An H.273 code point, or that the side does not declare it.
fn code(value: Option<u8>) -> String {
    value.map_or_else(|| "not declared".to_owned(), |code| code.to_string())
}

/// The AV2 chroma sample position codes of the two fields.
fn position(value: Option<(u32, u32)>) -> String {
    match value {
        None => "not declared".to_owned(),
        Some((top, bottom)) if top == bottom => top.to_string(),
        Some((top, bottom)) => format!("{top} (top field), {bottom} (bottom field)"),
    }
}

pub(crate) fn domain_lines(domain: Option<&SampleDomain>) -> Vec<String> {
    let Some(domain) = domain else {
        return vec!["The sample format changes inside the stream.".into()];
    };
    let range = match domain.full_range {
        Some(true) => "full range",
        Some(false) => "limited range",
        None => "range not declared",
    };
    let mut lines = vec![
        format!(
            "{} × {} · {}-bit · {}",
            domain.width,
            domain.height,
            domain.bit_depth,
            chroma(domain.chroma)
        ),
        format!(
            "Primaries {} · transfer {} · matrix {} · {range}",
            code(domain.primaries),
            code(domain.transfer),
            code(domain.matrix)
        ),
    ];
    if domain.chroma_position.is_some() {
        lines.push(format!(
            "Chroma sample position {}",
            position(domain.chroma_position)
        ));
    }
    if domain.film_grain {
        lines.push("The stream signals film grain.".into());
    }
    lines
}

fn pictures(count: u64) -> String {
    if count == 1 {
        "1 picture".to_owned()
    } else {
        format!("{count} pictures")
    }
}

fn clock_text(clock: &Clock) -> String {
    match clock {
        Clock::Absent => "no presentation timestamps".to_owned(),
        Clock::Exact { tick, .. } => {
            format!("exact timestamps in ticks of {}/{} s", tick.num, tick.den)
        }
        Clock::Unusable { fault } => format!(
            "timestamps not usable: {}",
            match fault {
                ClockFault::Repeated => "two pictures share one timestamp",
                ClockFault::Decreasing => "a timestamp goes back",
                ClockFault::SharedPacket => "one timestamp covers more than one temporal unit",
                ClockFault::Irregular =>
                    return format!(
                        "timestamps not usable: the cadence changes more than {MAX_CLOCK_RUNS} times, the most that Studio keeps in memory"
                    ),
                ClockFault::Invalid => "the time base is not valid",
            }
        ),
    }
}

/// The rate a source declares: its clock ticks once for each frame.
fn source_rate(clock: &Clock) -> String {
    match clock {
        Clock::Exact { tick, .. } => format!(
            "constant rate {} declared by the source",
            frame_rate(Rational {
                num: tick.den,
                den: tick.num,
            })
        ),
        other => clock_text(other),
    }
}

fn stream_side(input: &StreamInput, facts: Option<(&SideFacts, u64)>) -> SideText {
    // The job was found by this path. Only the read facts can confirm it.
    let mut lines = vec![if input.encode.is_some() {
        "AV2 stream. An encode job recorded this path as its output.".to_owned()
    } else {
        "AV2 stream".to_owned()
    }];
    // A stream that declares no operating point offers no choice.
    let offered = facts
        .map(|(facts, _)| choices(input, facts))
        .filter(|choices| choices.len() > 1);
    // The control shows the selection, when there is one.
    if input.selection != LayerDecodeSelection::Default && offered.is_none() {
        lines.push(format!(
            "Operating point: {}",
            selection_name(input.selection)
        ));
    }
    let mut exact = Vec::new();
    if let Some((facts, outputs)) = facts {
        lines.extend(domain_lines(facts.domain.as_ref()));
        lines.push(format!(
            "{} · {}",
            pictures(outputs),
            clock_text(&facts.clock)
        ));
        if let Some(digest) = &facts.digest {
            lines.push(format!("{} bytes", digest.bytes));
            exact.push(format!("SHA-256 {}", digest.sha256));
        }
        if let Some(job) = input.encode.as_deref() {
            // Only the stream default must give the pictures of the job.
            let count = if outputs == job.frames {
                " and the picture count match"
            } else {
                " matches"
            };
            lines.push(if job.file.is_some() {
                format!("The content (SHA-256){count} the encode job.")
            } else {
                format!(
                    "The size{count} the encode job. The job recorded only the size of its file."
                )
            });
            if outputs != job.frames {
                lines.push(format!(
                    "The selected operating point gives {}. The job encoded {}.",
                    pictures(outputs),
                    pictures(job.frames)
                ));
            }
        }
    }
    lines.push(input.encode.as_deref().map_or_else(
        || "Settings: not recorded. Studio does not infer settings from a stream.".to_owned(),
        settings_origin,
    ));
    exact.push(path_text(&input.path));
    let mut side = SideText {
        name: name_text(&input.path),
        lines,
        exact,
        ..SideText::default()
    };
    if let (Some(choices), Some((facts, _))) = (offered, facts) {
        side.point = choices
            .iter()
            .position(|choice| *choice == input.selection)
            .unwrap_or(0);
        side.points = choices.into_iter().map(selection_name).collect();
        // A saved selection that the stream does not declare also shows the
        // list, so that the stream default can always be chosen again.
        let undeclared = input.selection != LayerDecodeSelection::Default
            && !facts.operating_points.contains(&input.selection);
        side.can_choose_point = facts.operating_points.len() > 1 || undeclared;
        if facts.operating_points.len() == MAX_OPERATING_POINTS {
            side.point_reason =
                format!("Studio lists the first {MAX_OPERATING_POINTS} operating points.");
        } else if undeclared {
            "The stream does not declare the selected operating point. Choose Stream default \
             to decode the stream."
                .clone_into(&mut side.point_reason);
        } else if !side.can_choose_point {
            "The stream declares one operating point. The default decodes it too."
                .clone_into(&mut side.point_reason);
        }
    }
    side
}

/// The decoder selections that `input` can use: the default, then the
/// operating points that its stream declares. A selection that the stream
/// no longer declares stays in the list, so the list shows what was read.
fn choices(input: &StreamInput, facts: &SideFacts) -> Vec<LayerDecodeSelection> {
    let mut choices = vec![LayerDecodeSelection::Default];
    choices.extend(&facts.operating_points);
    if !choices.contains(&input.selection) {
        choices.push(input.selection);
    }
    choices
}

/// The decoder selection at `index` of the list the workspace shows for
/// the stream of `side`.
#[must_use]
pub fn point_at(compare: &Compare, side: Side, index: usize) -> Option<LayerDecodeSelection> {
    let Status::Ready(session) = compare.status() else {
        return None;
    };
    let input = match (side, &session.setup.a) {
        (Side::B, _) => &session.setup.b,
        (Side::A, Reference::Stream(input)) => input,
        (Side::A, Reference::EncodeSource | Reference::External(_)) => return None,
    };
    choices(input, session.facts(side)).get(index).copied()
}

fn settings_origin(encode: &EncodeProvenance) -> String {
    encode.codec.as_ref().map_or_else(
        || "Settings: from the encode job. The job did not record its codec revision.".to_owned(),
        |codec| {
            format!(
                "Settings: from the encode job, codec {}",
                short(&codec.codec_revision)
            )
        },
    )
}

fn source_side(encode: Option<&EncodeProvenance>, facts: Option<(&SideFacts, u64)>) -> SideText {
    let Some(encode) = encode else {
        return SideText {
            name: "No source".into(),
            ..SideText::default()
        };
    };
    let mut lines = vec![format!(
        "Source that the encode job of side B read · video stream {}",
        encode.source.video_stream
    )];
    if let Some((facts, outputs)) = facts {
        lines.extend(domain_lines(facts.domain.as_ref()));
        // The probe reads no frame time: the times follow from the declared rate.
        lines.push(format!(
            "{} read by the job · {}",
            pictures(outputs),
            source_rate(&facts.clock)
        ));
        lines.push(
            if facts.fingerprint.modified.is_some() {
                "The size and the modification time match the encode job."
            } else {
                "The size matches the encode job. The file system reports no modification time."
            }
            .into(),
        );
    }
    SideText {
        name: name_text(&encode.source.path),
        lines,
        exact: vec![path_text(&encode.source.path)],
        ..SideText::default()
    }
}

fn reference_side(reference: &ExternalReference, facts: Option<(&SideFacts, u64)>) -> SideText {
    let format = match &reference.format {
        ReferenceFormat::Y4m => "Y4M",
        ReferenceFormat::Raw(_) => "Raw planes",
    };
    let grain = match reference.grain {
        GrainPolicy::Apply => "signaled film grain applied",
        GrainPolicy::Skip => "before film grain",
    };
    let mut lines = vec![
        format!("Independent reference · {format}"),
        format!("Declared sample variant · {grain}"),
    ];
    let mut exact = vec![path_text(&reference.path)];
    if let Some((facts, outputs)) = facts {
        let domain = facts.domain.map(|domain| SampleDomain {
            film_grain: false,
            ..domain
        });
        lines.extend(domain_lines(domain.as_ref()));
        if domain.is_some_and(|domain| {
            matches!(domain.chroma, ChromaLayout::Yuv420 | ChromaLayout::Yuv422)
                && domain.chroma_position.is_none()
        }) {
            lines.push("Chroma sample position: not declared".into());
        }
        lines.push(format!(
            "{} · {}",
            pictures(outputs),
            source_rate(&facts.clock)
        ));
        if let Some(digest) = &facts.digest {
            exact.push(format!("SHA-256 {}", digest.sha256));
        }
    }
    SideText {
        name: name_text(&reference.path),
        lines,
        exact,
        ..SideText::default()
    }
}

fn sides(setup: &ComparisonSetup, session: Option<&ComparisonSession>) -> (SideText, SideText) {
    let facts = |side| session.map(|session| (session.facts(side), session.outputs(side)));
    let a = match &setup.a {
        Reference::EncodeSource => source_side(setup.b.encode.as_deref(), facts(Side::A)),
        Reference::Stream(input) => stream_side(input, facts(Side::A)),
        Reference::External(reference) => reference_side(reference, facts(Side::A)),
    };
    (a, stream_side(&setup.b, facts(Side::B)))
}

fn picked(input: Option<&StreamInput>) -> SideText {
    input.map_or_else(
        || SideText {
            name: "No file".into(),
            ..SideText::default()
        },
        |input| stream_side(input, None),
    )
}

const NO_CONVERSION: &str =
    "Studio applies no crop, scale, depth change or colour conversion to make the sides match.";

fn property_name(property: DomainProperty) -> &'static str {
    match property {
        DomainProperty::Width => "width",
        DomainProperty::Height => "height",
        DomainProperty::BitDepth => "bit depth",
        DomainProperty::Chroma => "chroma layout",
        DomainProperty::Primaries => "colour primaries",
        DomainProperty::Transfer => "transfer characteristics",
        DomainProperty::Matrix => "matrix coefficients",
        DomainProperty::Range => "range",
        DomainProperty::ChromaPosition => "chroma sample position",
        DomainProperty::Grain => "film grain",
    }
}

fn property_value(property: DomainProperty, domain: &SampleDomain, includes_grain: bool) -> String {
    match property {
        DomainProperty::Width => domain.width.to_string(),
        DomainProperty::Height => domain.height.to_string(),
        DomainProperty::BitDepth => format!("{}-bit", domain.bit_depth),
        DomainProperty::Chroma => chroma(domain.chroma).to_owned(),
        DomainProperty::Primaries => code(domain.primaries),
        DomainProperty::Transfer => code(domain.transfer),
        DomainProperty::Matrix => code(domain.matrix),
        DomainProperty::Range => match domain.full_range {
            Some(true) => "full".to_owned(),
            Some(false) => "limited".to_owned(),
            None => "not declared".to_owned(),
        },
        DomainProperty::ChromaPosition => position(domain.chroma_position),
        DomainProperty::Grain => if includes_grain {
            "synthesized grain"
        } else {
            "no synthesized grain"
        }
        .to_owned(),
    }
}

fn grain_recovery(session: &ComparisonSession) -> &'static str {
    match &session.setup.a {
        Reference::External(reference) if reference.grain == GrainPolicy::Skip => {
            "Clear Apply film grain to match side A."
        }
        Reference::External(_) => "Select Apply film grain to match side A.",
        _ => "Clear Apply film grain to compare the pictures before grain.",
    }
}

pub(crate) fn sample_mismatch_text(
    reason: DomainMismatch,
    a: Option<&SampleDomain>,
    b: Option<&SampleDomain>,
    grain: [bool; 2],
) -> String {
    match reason {
        DomainMismatch::FormatVaries(side) => {
            format!("The sample format changes inside the stream of side {side}.")
        }
        DomainMismatch::Differs(property) => {
            let value = |domain: Option<&SampleDomain>, includes_grain| {
                domain.map_or_else(String::new, |domain| {
                    property_value(property, domain, includes_grain)
                })
            };
            format!(
                "The {} differs: side A has {}, side B has {}.",
                property_name(property),
                value(a, grain[0]),
                value(b, grain[1])
            )
        }
    }
}

fn verdict(session: &ComparisonSession) -> (String, bool, Vec<String>) {
    match session.compatibility() {
        Compatibility::Exact { undeclared } => {
            let mut details = Vec::new();
            if !undeclared.is_empty() {
                let names: Vec<_> = undeclared.iter().map(|p| property_name(*p)).collect();
                details.push(format!(
                    "Not declared on one side or on both sides: {}. Studio compares the code values as they are.",
                    names.join(", ")
                ));
            }
            let mut policy = NO_CONVERSION.to_owned();
            if let Some(domain) = &session.a.domain {
                let format = studio_domain::compare::metrics::PictureFormat::of(domain);
                if format.is_supported() {
                    let _ = write!(
                        policy,
                        " MSE and PSNR use aligned native samples. The {}-bit PSNR peak is {}.",
                        format.bit_depth,
                        format.peak()
                    );
                }
            }
            details.push(policy);
            (
                "Sample values can be compared without a conversion.".to_owned(),
                false,
                details,
            )
        }
        Compatibility::Refused { reasons } => {
            let mut details: Vec<String> = reasons
                .iter()
                .map(|&reason| {
                    sample_mismatch_text(
                        reason,
                        session.a.domain.as_ref(),
                        session.b.domain.as_ref(),
                        [Side::A, Side::B].map(|side| session.includes_grain(side)),
                    )
                })
                .collect();
            if reasons.contains(&DomainMismatch::Differs(DomainProperty::Grain)) {
                details.push(grain_recovery(session).into());
            }
            details.push(NO_CONVERSION.to_owned());
            (
                "Numerical comparison is not available.".to_owned(),
                true,
                details,
            )
        }
    }
}

fn range(first: u64, count: u64) -> String {
    let from = number(first);
    if count == 1 {
        from.to_string()
    } else {
        format!("{from} to {}", first + count)
    }
}

fn segment_lines(mapping: &Mapping) -> Vec<String> {
    let mut lines: Vec<String> = mapping
        .segments()
        .iter()
        .take(SEGMENT_LINES)
        .map(|segment| match *segment {
            Segment::Matched { a, b, count } => {
                format!("A {} matches B {}", range(a, count), range(b, count))
            }
            Segment::OnlyA { first, count } => {
                format!("A {}: no match in side B", range(first, count))
            }
            Segment::OnlyB { first, count } => {
                format!("B {}: no match in side A", range(first, count))
            }
        })
        .collect();
    if mapping.segments().len() > SEGMENT_LINES {
        lines.push(format!(
            "{} more segments are not listed.",
            mapping.segments().len() - SEGMENT_LINES
        ));
    }
    lines
}

fn alignment(session: &ComparisonSession) -> (String, bool, Vec<String>) {
    match session.alignment() {
        Ok(mapping) => {
            let mut text = format!(
                "{} match. Without a match: {} of side A, {} of side B.",
                pictures(mapping.matched()),
                mapping.unmatched(Side::A),
                mapping.unmatched(Side::B)
            );
            match (session.setup.basis, session.timestamps_agree()) {
                (AlignmentBasis::Provenance, Some(agree)) => {
                    let subject = if matches!(session.setup.a, Reference::EncodeSource) {
                        "The stream timestamps and the declared rate of the source"
                    } else {
                        "The timestamps of the two streams"
                    };
                    let _ = write!(
                        text,
                        " {subject} {} this order.",
                        if agree {
                            "agree with"
                        } else {
                            "do not agree with"
                        }
                    );
                    if !agree {
                        text.push_str(" The mapping uses the frame order of the job.");
                    }
                }
                (AlignmentBasis::AssumedOffset { offset }, _) => {
                    let _ = write!(
                        text,
                        " This is your assumption: picture n of side A matches picture n {} {} of side B.",
                        if offset < 0 { '−' } else { '+' },
                        offset.unsigned_abs()
                    );
                }
                _ => {}
            }
            (text, false, segment_lines(mapping))
        }
        Err(refusal) => (
            format!(
                "{refusal} Choose another basis. An index offset is an assumption that Studio records."
            ),
            true,
            Vec::new(),
        ),
    }
}

fn cell(cell: &ConfigCell) -> String {
    let value = crate::advanced::display;
    match (&cell.effective, &cell.requested) {
        (Some(effective), _) => {
            let mut text = format!("{} ({})", value(&effective.value), value(&effective.origin));
            if let Some(screen) = &effective.screen {
                let _ = write!(text, " · screen content: {}", value(screen));
                if let Some(origin) = &effective.screen_origin {
                    let _ = write!(text, " ({})", value(origin));
                }
            }
            text
        }
        (None, Some(requested)) => format!("{} (explicit)", value(requested)),
        (None, None) => "inherited, value not recorded".to_owned(),
    }
}

pub(crate) fn setting_rows(pair: &ConfigPair) -> Vec<SettingText> {
    let base = |key: &str, a: String, b: String| SettingText {
        key: key.to_owned(),
        a,
        b,
        difference: "Different value",
    };
    let (a, b) = pair.base;
    let mut rows = Vec::new();
    if a.output != b.output {
        rows.push(base(
            "output",
            a.output.label().into(),
            b.output.label().into(),
        ));
    }
    // The effective policy holds the Simple controls when both jobs recorded it.
    if !(pair.effective_known.0 && pair.effective_known.1) {
        if a.preset != b.preset {
            rows.push(base(
                "preset (Simple)",
                a.preset.get().to_string(),
                b.preset.get().to_string(),
            ));
        }
        if a.crf != b.crf {
            rows.push(base(
                "rate factor (Simple)",
                a.crf.get().to_string(),
                b.crf.get().to_string(),
            ));
        }
    }
    rows.extend(pair.rows.iter().map(|row| SettingText {
        key: row.key.clone(),
        a: cell(&row.a),
        b: cell(&row.b),
        difference: match row.difference {
            ConfigDifference::Effective => "Different value",
            ConfigDifference::Declaration => "Same value, set differently",
            ConfigDifference::Requested => "Different request",
            ConfigDifference::OneSided => "Recorded by one job only",
        },
    }));
    rows
}

fn settings(session: &ComparisonSession) -> (String, Vec<SettingText>) {
    let pair = match session.configuration() {
        ConfigComparison::Known(pair) => pair,
        ConfigComparison::Unknown { a, b } => {
            let source = matches!(session.setup.a, Reference::EncodeSource);
            let text = match (a, b, source) {
                (_, true, true) => "Side A is the source. It has no encoder settings.",
                (false, false, _) => {
                    "No encode job is recorded for side A or side B. Studio does not infer settings from a stream."
                }
                (false, _, _) => {
                    "No encode job is recorded for side A. Studio does not infer settings from a stream."
                }
                _ => {
                    "No encode job is recorded for side B. Studio does not infer settings from a stream."
                }
            };
            return (text.to_owned(), Vec::new());
        }
    };
    let rows = setting_rows(&pair);
    let mut text = match rows.len() {
        0 => "The recorded settings are equal.".to_owned(),
        1 => format!("1 setting differs. {} are equal.", pair.same),
        n => format!("{n} settings differ. {} are equal.", pair.same),
    };
    let revision = |side: Side| {
        let codec = match side {
            Side::A => &pair.codec.0,
            Side::B => &pair.codec.1,
        };
        codec.as_ref().map(|codec| codec.codec_revision.as_str())
    };
    match (revision(Side::A), revision(Side::B)) {
        (Some(a), Some(b)) if a == b => {}
        (Some(a), Some(b)) => {
            let _ = write!(
                text,
                " The codec revisions differ: side A {}, side B {}.",
                short(a),
                short(b)
            );
        }
        _ => text.push_str(" A job did not record its codec revision."),
    }
    if !(pair.effective_known.0 && pair.effective_known.1) {
        text.push_str(
            " A job did not record its effective policy. Studio compares the explicit settings only.",
        );
    }
    (text, rows)
}

pub(crate) fn summary(view: &View) -> String {
    let mut text = String::new();
    for (title, side) in [("Side A", &view.a), ("Side B", &view.b)] {
        let _ = writeln!(text, "{title}: {}", side.name);
        for line in side.lines.iter().chain(&side.exact) {
            let _ = writeln!(text, "  {line}");
        }
        if let Some(point) = side.points.get(side.point) {
            let _ = writeln!(text, "  Operating point: {point}");
        }
    }
    let _ = writeln!(text, "Sample comparison: {}", view.verdict);
    for line in &view.verdict_details {
        let _ = writeln!(text, "  {line}");
    }
    let _ = writeln!(text, "{}", view.grain_summary);
    let basis = view
        .basis_labels
        .get(view.basis_index)
        .copied()
        .unwrap_or("");
    let _ = writeln!(text, "Alignment ({basis}): {}", view.alignment);
    for line in &view.segments {
        let _ = writeln!(text, "  {line}");
    }
    let _ = writeln!(text, "Settings: {}", view.settings_status);
    for row in &view.settings {
        let _ = writeln!(
            text,
            "  {}: A {} | B {} | {}",
            row.key, row.a, row.b, row.difference
        );
    }
    if !view.notice.is_empty() {
        let _ = writeln!(text, "Notice: {}", view.notice);
    }
    text
}

/// The file names of side A and side B. The source of an encode names side A.
#[must_use]
pub(crate) fn names(setup: &ComparisonSetup) -> (Option<String>, String) {
    let a = match &setup.a {
        Reference::Stream(input) => Some(name_text(&input.path)),
        Reference::External(reference) => Some(name_text(&reference.path)),
        Reference::EncodeSource => setup.b.encode.as_ref().map(|e| name_text(&e.source.path)),
    };
    (a, name_text(&setup.b.path))
}

/// The files of the pair, as the object of a sentence. A source that no
/// encode job recorded has no file, so only side B is named.
pub(crate) fn pair_text(setup: &ComparisonSetup) -> String {
    match names(setup) {
        (Some(a), b) => format!("{a} and {b}"),
        (None, b) => b,
    }
}

/// The name and the detail of the comparison read in Jobs. The running
/// read names the files that it reads, not the accepted pair.
#[must_use]
pub fn job(compare: &Compare) -> (String, String) {
    let status = compare.status();
    let running = compare.running();
    let Some(setup) = running.map(|running| running.setup).or(status.setup()) else {
        return (String::new(), String::new());
    };
    let detail = match (running, status) {
        (Some(running), _) => running.text(),
        (None, Status::Ready(session)) => format!(
            "Read {} of side A and {} of side B.",
            pictures(session.outputs(Side::A)),
            pictures(session.outputs(Side::B))
        ),
        (None, Status::Failed { message, .. }) => message.to_owned(),
        (None, Status::Empty(_) | Status::Reading(_)) => String::new(),
    };
    // A read that ended and kept the pair says why, next to the pair.
    let outcome = compare.outcome().filter(|_| running.is_none());
    let detail = [detail.as_str()]
        .into_iter()
        .chain(outcome)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (pair_text(setup), detail)
}

/// How far the engine has read the stream of the side it reads now.
#[must_use]
pub fn progress(progress: ReadProgress) -> String {
    format!(
        "Side {}: {} of {} read.",
        progress.side,
        bytes(progress.read),
        bytes(progress.total)
    )
}

#[cfg(test)]
mod tests;

/// The notice of a side B that waits for a side A while the accepted pair
/// stays. A read of the new pair says what it reads: before it, the pick
/// shows only here.
fn pending_b(compare: &Compare) -> Option<String> {
    let input = compare
        .pending_b()
        .filter(|_| compare.running().is_none())?;
    Some(format!(
        "You chose {} for side B. Choose an AV2 file or import a reference for side A. \
         This comparison stays until Studio reads the new files.",
        name_text(&input.path)
    ))
}

fn populate_ready(
    view: &mut View,
    session: &ComparisonSession,
    running: Option<crate::compare::Running<'_>>,
) {
    view.state = State::Ready;
    (view.a, view.b) = sides(&session.setup, Some(session));
    // A choice now would not apply to the read that is under way.
    if let Some(running) = running {
        view.message = running.text();
        let reason = if running.kind == OperationKind::Check {
            "Studio checks the files again. Choose an operating point when the check is done."
        } else {
            "Choose an operating point when the read is done."
        };
        for side in [&mut view.a, &mut view.b] {
            if side.can_choose_point {
                side.can_choose_point = false;
                reason.clone_into(&mut side.point_reason);
            }
        }
    }
    (view.verdict, view.verdict_problem, view.verdict_details) = verdict(session);
    let bases = bases(&session.setup);
    view.basis_index = bases
        .iter()
        .position(|(basis, _)| *basis == session.setup.basis)
        .unwrap_or(0);
    view.basis_labels = bases.into_iter().map(|(_, label)| label).collect();
    if let AlignmentBasis::AssumedOffset { offset } = session.setup.basis {
        view.offset = Some(offset);
    }
    view.offset_limit = session.outputs(Side::A).max(session.outputs(Side::B));
    (view.alignment, view.alignment_problem, view.segments) = alignment(session);
    view.grain = session.setup.grain == GrainPolicy::Apply;
    view.grain_summary = match (&session.setup.a, view.grain) {
        (Reference::External(_), true) => "Side B film grain: apply when signaled",
        (Reference::External(_), false) => "Side B film grain: skip",
        (_, true) => "Film grain: applied",
        (_, false) => "Film grain: not applied",
    };
    (view.settings_status, view.settings) = settings(session);
    view.summary = summary(view);
}

/// The text of the whole workspace.
#[must_use]
pub fn view(compare: &Compare) -> View {
    let running = compare.running();
    let pending = pending_b(compare);
    let (drop_notice, drop_notice_problem) = compare.drop_notice().map_or_else(
        || (String::new(), false),
        |(text, problem)| (text.to_owned(), problem),
    );
    let mut view = View {
        state: State::Empty,
        message: String::new(),
        notice: [compare.outcome(), compare.notice(), pending.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
        notice_problem: compare.outcome().is_some() || compare.notice_is_problem(),
        drop_notice,
        drop_notice_problem,
        drop_busy: compare.drop_busy(),
        drop_targets_side_a: compare.drop_targets_side_a(),
        reference_draft_seq: compare.reference_draft_seq(),
        progress: compare.progress().map_or_default(progress),
        a: SideText::default(),
        b: SideText::default(),
        verdict: String::new(),
        verdict_problem: false,
        verdict_details: Vec::new(),
        basis_labels: Vec::new(),
        basis_index: 0,
        offset: None,
        offset_limit: 0,
        alignment: String::new(),
        alignment_problem: false,
        segments: Vec::new(),
        grain: false,
        grain_summary: "",
        settings_status: String::new(),
        settings: Vec::new(),
        summary: String::new(),
    };
    match compare.status() {
        Status::Empty((a, b)) => {
            view.a = match a {
                Some(Reference::External(reference)) => reference_side(reference, None),
                Some(Reference::Stream(input)) => picked(Some(input)),
                _ => picked(None),
            };
            view.b = picked(b);
            if b.is_some() && compare.reference_draft().is_some() {
                "Complete the reference setup for side A."
            } else if a.is_some() {
                "Choose an AV2 file for side B."
            } else if b.is_some() {
                "Choose an AV2 file or import a reference for side A."
            } else {
                "Choose two AV2 files or import a reference for side A. In Encode, use Compare with Source to compare a converted file with its source."
            }
            .clone_into(&mut view.message);
        }
        Status::Failed { setup, message } if running.is_none() => {
            view.state = State::Failed;
            (view.a, view.b) = sides(setup, None);
            message.clone_into(&mut view.message);
        }
        // A new pair, or a new side B or reference over a pair that failed.
        Status::Reading(setup) | Status::Failed { setup, .. } => {
            view.state = State::Reading;
            (view.a, view.b) = sides(setup, None);
            view.message = running.map_or_else(String::new, |running| running.text());
        }
        Status::Ready(session) => populate_ready(&mut view, session, running),
    }
    view
}
