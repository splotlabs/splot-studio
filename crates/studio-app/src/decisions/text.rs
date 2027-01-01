// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The words of the Encoder Decisions inspector and of its export.
//!
//! Each value says what kind of evidence it is: a recorded outcome, an
//! estimate of the search, or a measured size. A value that the encoder did
//! not record says so. It is never zero and never a guessed reason.

use std::fmt::Write as _;

use studio_domain::blocks::{BlockId, BlockTree};
use studio_domain::trace::query::{TraceCoding, TraceLocation, TraceSuperblockRow};
use studio_domain::trace::record::{
    TraceBlend, TraceCandidate, TraceChroma, TraceCommittedData, TraceCost, TraceEvent,
    TraceFrameOutcome, TraceFrameType, TraceModeOutcome, TraceModeTrial, TracePartitionOutcome,
    TracePartitionTrial, TracePrediction, TraceStage, TraceWarpModel,
};
use studio_domain::trace::{TraceStatus, TraceSummary};

use super::{Decisions, Listing};
use crate::investigation::{MAX_LABEL, clean};
use crate::present::{count, number};

/// A label and a value.
pub type Fact = (&'static str, String);

/// What the encoder does not record. The inspector shows none of it.
pub const NOT_RECORDED: &str = "The encoder does not record: candidates that it dropped before \
    a rate-distortion trial (SATD shortlists, MDS0, motion search, compound, inter-intra, TIP, \
    palette), transform type, IST, CCTX, RDOQ and TCQ decisions, shapes that preset limits \
    removed before a node search, loop filter and restoration decisions, measured bits of a \
    block, the comparison of normal and TIP coding, and the block events of a replaced \
    coding. A frame that the output repeats has no event. The trace has no samples.";

/// The cost formula, for each cost.
const COST: &str = "distortion × 2^24 + λ × rate";

/// A row of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// What the row is.
    pub label: String,
    /// What the encoder did.
    pub detail: String,
}

fn tree(tree: BlockTree) -> &'static str {
    match tree {
        BlockTree::Shared => "shared tree",
        BlockTree::Luma => "luma tree",
        BlockTree::Chroma => "chroma tree",
    }
}

/// A block identity in words.
#[must_use]
pub fn block(id: &BlockId) -> String {
    format!(
        "Tile {}, {}, {} × {} at x {}, y {}",
        id.tile,
        tree(id.tree),
        id.coded.width,
        id.coded.height,
        id.coded.x,
        id.coded.y
    )
}

const fn frame_type(kind: TraceFrameType) -> &'static str {
    match kind {
        TraceFrameType::Key => "key",
        TraceFrameType::Inter => "inter",
    }
}

fn coding_title(coding: &TraceCoding) -> String {
    format!(
        "Input frame {} · coding {} · attempt {}",
        count(number(coding.frame.display_index)),
        count(number(coding.frame.coding_index)),
        coding.frame.attempt
    )
}

/// The name of a frame coding in a saved bookmark. Bookmarks from before
/// protocol 80 counted from 0, so this name states its base.
#[must_use]
pub fn saved_coding(coding: &TraceCoding) -> String {
    let frame = &coding.frame;
    format!(
        "Input frame index {} · coding index {} (from zero) · attempt {}",
        frame.display_index, frame.coding_index, frame.attempt
    )
}

/// The row of a frame coding.
#[must_use]
pub fn coding_row(coding: &TraceCoding) -> Row {
    let frame = &coding.frame;
    let outcome = match frame.outcome {
        TraceFrameOutcome::Recoded => "replaced".to_owned(),
        TraceFrameOutcome::Committed {
            frame_type: kind,
            tip_output: true,
            ..
        } => format!("committed, {}, TIP output", frame_type(kind)),
        TraceFrameOutcome::Committed {
            frame_type: kind, ..
        } => format!("committed, {}", frame_type(kind)),
    };
    Row {
        label: coding_title(coding),
        detail: format!(
            "q {} · {} bits · {outcome}",
            frame.qindex,
            count(frame.bits)
        ),
    }
}

/// The row of a superblock search.
#[must_use]
pub fn superblock_row(row: &TraceSuperblockRow) -> Row {
    Row {
        label: block(&row.search.block),
        detail: format!(
            "q {} · {} events",
            row.search.qindex,
            count(row.events.into())
        ),
    }
}

const fn partition_outcome(outcome: TracePartitionOutcome) -> (&'static str, &'static str) {
    match outcome {
        TracePartitionOutcome::Selected => ("Selected", "The node search returned this shape."),
        TracePartitionOutcome::Rejected => (
            "Rejected",
            "The search coded this shape and returned another one.",
        ),
        TracePartitionOutcome::OverBound => (
            "Over bound",
            "The search stopped this shape when its cost reached the bound.",
        ),
        TracePartitionOutcome::Replayed => (
            "Replayed",
            "The search coded again the tree that an earlier search of this node selected.",
        ),
        TracePartitionOutcome::PrunedExtendedMargin => (
            "Pruned",
            "Not tried. The cost that gates an extended shape was missing, or outside the preset's margin of the best cost.",
        ),
        TracePartitionOutcome::PrunedEarlyExit => (
            "Pruned",
            "Not tried. The unsplit cost did not exceed the best split cost.",
        ),
        TracePartitionOutcome::PrunedNoneBreakout => (
            "Pruned",
            "Not tried. The unsplit leaf was under the preset's breakout thresholds.",
        ),
    }
}

const fn mode_outcome(outcome: Option<TraceModeOutcome>) -> (&'static str, &'static str) {
    match outcome {
        Some(TraceModeOutcome::Selected) => (
            "Selected",
            "The least cost of its comparison. A later comparison of the leaf can replace it.",
        ),
        Some(TraceModeOutcome::Rejected) => {
            ("Rejected", "Another trial of the comparison cost less.")
        }
        Some(TraceModeOutcome::Advanced) => (
            "Advanced",
            "The candidate went to the next stage of the search.",
        ),
        Some(TraceModeOutcome::Pruned) => (
            "Pruned",
            "The candidate did not go to the next stage of the search.",
        ),
        None => (
            "Not recorded",
            "The encoder did not record what the search did with this trial.",
        ),
    }
}

const fn stage(stage: TraceStage) -> &'static str {
    match stage {
        TraceStage::Deadzone => "deadzone",
        TraceStage::Full => "full",
        TraceStage::Estimated => "estimated",
    }
}

fn planes(planes: [bool; 3]) -> String {
    let names: Vec<_> = ["Y", "U", "V"]
        .into_iter()
        .zip(planes)
        .filter_map(|(name, on)| on.then_some(name))
        .collect();
    names.join(", ")
}

/// The row of a block event.
#[must_use]
pub fn event_row(event: &TraceEvent) -> Row {
    match event {
        TraceEvent::Partition(trial) => Row {
            label: format!(
                "Partition trial · {} · {}",
                trial.partition.name(),
                size(&trial.block)
            ),
            detail: partition_outcome(trial.outcome).0.to_owned(),
        },
        TraceEvent::Mode(trial) => Row {
            label: format!(
                "Mode trial · {} · {}",
                prediction_name(&trial.candidate.prediction),
                size(&trial.block)
            ),
            detail: format!(
                "{} · {} {}",
                mode_outcome(trial.outcome).0,
                stage(trial.stage),
                planes(trial.planes)
            ),
        },
        TraceEvent::Committed(node) => Row {
            label: format!(
                "Committed · {} · {}",
                match node.data {
                    TraceCommittedData::Partition(shape) => shape.name().to_owned(),
                    TraceCommittedData::Block(candidate) =>
                        prediction_name(&candidate.prediction).to_owned(),
                },
                size(&node.block)
            ),
            detail: "In the output".to_owned(),
        },
        TraceEvent::Frame(_) | TraceEvent::Superblock(_) => Row {
            label: "Not a block event".to_owned(),
            detail: String::new(),
        },
    }
}

fn size(id: &BlockId) -> String {
    format!(
        "{} × {} at {}, {}",
        id.coded.width, id.coded.height, id.coded.x, id.coded.y
    )
}

const fn prediction_name(prediction: &TracePrediction) -> &'static str {
    match prediction {
        TracePrediction::Intra(_) => "intra",
        TracePrediction::IntraBlockCopy { .. } => "intra block copy",
        TracePrediction::Single(_) => "inter",
        TracePrediction::Compound(_) => "compound",
        TracePrediction::Warp(_) => "warp",
        TracePrediction::SkipMode { .. } => "skip mode",
    }
}

/// A leaf choice in words.
#[must_use]
pub fn candidate(candidate: &TraceCandidate) -> String {
    let vector = |v: studio_domain::blocks::BlockVector| format!("({}, {})/8", v.col, v.row);
    let prediction = match &candidate.prediction {
        TracePrediction::Intra(intra) => {
            let chroma = match intra.chroma {
                TraceChroma::Mode { mode } => mode.name().to_owned(),
                TraceChroma::Cfl { alpha_u, alpha_v } => {
                    format!("UV_CFL_PRED alpha {alpha_u}, {alpha_v}")
                }
                TraceChroma::CflDerived => "UV_CFL_PRED derived".to_owned(),
                TraceChroma::Mhccp { direction } => format!("UV_CFL_PRED MHCCP {direction}"),
            };
            let mut text = format!(
                "Intra {} angle delta {}, chroma {chroma}, MRL {}",
                intra.y_mode.name(),
                intra.angle_delta,
                intra.mrl_index
            );
            if let Some(dip) = intra.dip {
                let _ = write!(text, ", DIP mode {}", dip.mode);
            }
            if let Some(colors) = intra.palette_colors {
                let _ = write!(text, ", palette with {colors} luma colors");
            }
            text
        }
        TracePrediction::IntraBlockCopy { vector: v, drl, .. } => {
            format!("Intra block copy, vector {}, DRL {drl}", vector(*v))
        }
        TracePrediction::Single(single) => format!(
            "Inter, reference {}, {}, DRL {}, vector {}, {}{}",
            single.reference,
            single.mode.name(),
            single.drl,
            vector(single.vector),
            single.filter.name(),
            if single.interintra.is_some() {
                ", inter-intra"
            } else {
                ""
            }
        ),
        TracePrediction::Compound(compound) => format!(
            "Compound, references {} and {}, {}, vectors {} and {}, {}",
            compound.references[0],
            compound.references[1],
            compound.mode.name(),
            vector(compound.vectors[0]),
            vector(compound.vectors[1]),
            match compound.blend {
                TraceBlend::Average { cwp } => format!("average, weight {cwp}"),
                TraceBlend::Wedge { index, .. } => format!("wedge {index}"),
                TraceBlend::DiffWeighted { .. } => "difference-weighted".to_owned(),
            }
        ),
        TracePrediction::Warp(warp) => format!(
            "Warp, reference {}, {}",
            warp.reference,
            match warp.model {
                TraceWarpModel::Candidate => "WARPMV",
                TraceWarpModel::Local => "WARP_NEWMV LOCALWARP",
                TraceWarpModel::Extend => "WARP_NEWMV EXTENDWARP",
                TraceWarpModel::Delta { .. } => "WARP_NEWMV DELTAWARP",
            }
        ),
        TracePrediction::SkipMode { drl } => format!("Skip mode, DRL {drl}"),
    };
    format!(
        "{prediction}. Transform partition {}{}.",
        candidate.tx_partition.name(),
        if candidate.lossless_tx_size {
            ", lossless_tx_size"
        } else {
            ""
        }
    )
}

/// The multiplier in Q16 as a decimal and as the recorded integer.
fn lambda(lambda_q16: u64) -> String {
    // Four decimal digits of the fraction, truncated. The Q16 integer is exact.
    let whole = lambda_q16 >> 16;
    let fraction = (lambda_q16 & 0xffff) * 10_000 / 65_536;
    format!("{}.{fraction:04} (Q16 {})", count(whole), count(lambda_q16))
}

/// Rate, distortion and cost facts of a trial.
fn costs(facts: &mut Vec<Fact>, cost: &TraceCost, lambda_q16: Option<u64>) {
    let whole = cost.rate / 256;
    let fraction = (cost.rate % 256) * 100 / 256;
    facts.push((
        "Rate",
        format!(
            "{}.{fraction:02} bits, estimated by the search. Not measured. ({} in units of 1/256 bit)",
            count(whole),
            count(cost.rate)
        ),
    ));
    facts.push((
        "Distortion",
        format!(
            "{}: the sum of squared sample errors, or its estimate at the estimated stage.",
            count(cost.distortion)
        ),
    ));
    facts.push((
        "Cost",
        format!(
            "{} = {COST}. λ is {}.",
            cost.cost,
            lambda_q16.map_or_else(|| "the λ of the superblock".to_owned(), lambda)
        ),
    ));
}

/// The facts of a coding. `stopped` says that the capture stopped in it.
#[must_use]
pub fn coding_facts(coding: &TraceCoding, stopped: bool) -> Vec<Fact> {
    let frame = &coding.frame;
    let mut facts = vec![
        ("Frame", coding_title(coding)),
        (
            "Type",
            format!(
                "Planned {}, layer {} of the mini-GOP, {}-bit",
                frame_type(frame.planned_type),
                frame.layer,
                frame.bit_depth
            ),
        ),
        ("Quantizer", format!("base_q_idx {}", frame.qindex)),
        (
            "Measured bits",
            format!(
                "{} bits: the measured size of this coding",
                count(frame.bits)
            ),
        ),
        (
            "Most bits allowed",
            frame.buffer_room_bits.map_or_else(
                || "Not recorded. This rate control mode has no limit for one frame.".to_owned(),
                |room| format!("{} bits", count(room)),
            ),
        ),
        (
            "Lookahead",
            format!(
                "Complexity {}, floor {}, quantizer change {}",
                count(frame.complexity),
                count(frame.min_complexity),
                frame.qindex_offset
            ),
        ),
    ];
    let outcome = match frame.outcome {
        TraceFrameOutcome::Recoded => {
            if frame
                .buffer_room_bits
                .is_some_and(|room| frame.bits <= room)
            {
                "Replaced. The coding took less than half the allowed bits after an earlier overshoot. The encoder coded the frame again at a finer quantizer. This coding is not in the output, and its blocks are not recorded."
                    .to_owned()
            } else {
                "Replaced. The coding took more bits than allowed. The encoder coded the frame again at a coarser quantizer. This coding is not in the output, and its blocks are not recorded."
                    .to_owned()
            }
        }
        TraceFrameOutcome::Committed {
            frame_type: kind,
            packet,
            offset,
            tip_output,
        } => {
            let bytes = coding.bytes.map_or_else(
                || "Studio did not find these bytes in the output.".to_owned(),
                |range| {
                    format!(
                        "Output bytes {} to {}.",
                        count(range.offset),
                        count(range.offset.saturating_add(range.len.saturating_sub(1)))
                    )
                },
            );
            let tip = if tip_output {
                " It is a TIP_FRAME_AS_OUTPUT frame and codes no block."
            } else {
                ""
            };
            format!(
                "Committed. Frame type {}, in packet {} at byte {} of the packet. {bytes}{tip}",
                frame_type(kind),
                count(packet),
                count(offset)
            )
        }
    };
    facts.push(("Outcome", outcome));
    let mut events = format!(
        "{} recorded events in {} superblock searches",
        count(coding.events),
        count(coding.superblocks.into())
    );
    if stopped {
        events.push_str(
            ". The capture stopped in this coding. Its later events are not in the trace.",
        );
    }
    facts.push(("Events", events));
    facts
}

/// The facts of a superblock search.
#[must_use]
pub fn superblock_facts(row: &TraceSuperblockRow) -> Vec<Fact> {
    vec![
        ("Superblock", block(&row.search.block)),
        ("Quantizer", format!("qindex {}", row.search.qindex)),
        ("λ", lambda(row.search.lambda_q16)),
        (
            "Segment",
            row.search.segment.map_or_else(
                || "No segmentation".to_owned(),
                |segment| segment.to_string(),
            ),
        ),
        (
            "Events",
            format!("{} block events", count(row.events.into())),
        ),
    ]
}

fn partition_facts(trial: &TracePartitionTrial, lambda_q16: Option<u64>) -> Vec<Fact> {
    let (outcome, why) = partition_outcome(trial.outcome);
    let mut facts = vec![
        (
            "Event",
            "Partition trial: a shape that the node search considered. The output can code another shape at this node.".to_owned(),
        ),
        ("Node", block(&trial.block)),
        ("Shape", trial.partition.name().to_owned()),
        ("Outcome", format!("{outcome}. {why}")),
    ];
    match &trial.cost {
        Some(cost) => {
            costs(&mut facts, cost, lambda_q16);
            facts.push((
                "Compare with",
                "Partition trials of this node only.".to_owned(),
            ));
        }
        None => facts.push((
            "Cost",
            "Not recorded. The search has no cost for this shape.".to_owned(),
        )),
    }
    facts
}

fn mode_facts(trial: &TraceModeTrial, lambda_q16: Option<u64>) -> Vec<Fact> {
    let (outcome, why) = mode_outcome(trial.outcome);
    let stage_text = match trial.stage {
        TraceStage::Deadzone => {
            "Deadzone: a DCT_DCT trial with the deadzone quantizer. The cost is approximate."
        }
        TraceStage::Full => "Full: a trial with the preset's transform and quantizer search.",
        TraceStage::Estimated => {
            "Estimated: a score of the prediction without a transform or entropy coding. The rate, the distortion and the cost are estimates."
        }
    };
    let mut facts = vec![
        (
            "Event",
            "Mode trial: a rate-distortion trial of one candidate of a leaf.".to_owned(),
        ),
        ("Leaf", block(&trial.block)),
        ("Candidate", candidate(&trial.candidate)),
        ("Stage", stage_text.to_owned()),
        ("Planes", planes(trial.planes)),
        ("Outcome", format!("{outcome}. {why}")),
    ];
    costs(&mut facts, &trial.cost, lambda_q16);
    facts.push((
        "Compare with",
        format!(
            "Mode trials of this leaf with the {} stage and planes {} only. {} costs are not comparable.",
            stage(trial.stage),
            planes(trial.planes),
            match trial.stage {
                TraceStage::Deadzone => "Full-stage and estimated",
                TraceStage::Full => "Deadzone-stage and estimated",
                TraceStage::Estimated => "Deadzone-stage and full-stage",
            }
        ),
    ));
    facts
}

/// The facts of a block event, with the λ of its superblock.
#[must_use]
pub fn event_facts(
    event: &TraceEvent,
    coding: Option<&TraceCoding>,
    lambda_q16: Option<u64>,
) -> Vec<Fact> {
    match event {
        TraceEvent::Partition(trial) => partition_facts(trial, lambda_q16),
        TraceEvent::Mode(trial) => mode_facts(trial, lambda_q16),
        TraceEvent::Committed(node) => {
            let codes = match node.data {
                TraceCommittedData::Partition(shape) => format!("Partition {}", shape.name()),
                TraceCommittedData::Block(choice) => {
                    format!("Coding block. {}", candidate(&choice))
                }
            };
            let decoder = coding.and_then(|coding| coding.bytes).map_or_else(
                || "Studio did not find the bytes of this coding in the output.".to_owned(),
                |range| {
                    format!(
                        "Decoder block evidence gives this node the same identity in the coded frame in output bytes {} to {}.",
                        count(range.offset),
                        count(range.offset.saturating_add(range.len.saturating_sub(1)))
                    )
                },
            );
            vec![
                (
                    "Event",
                    "Committed node: the output codes this node.".to_owned(),
                ),
                ("Node", block(&node.block)),
                ("Codes", codes),
                ("Decoder", decoder),
                (
                    "Measured bits",
                    "Not recorded for a block. Only the coding of the frame has measured bits."
                        .to_owned(),
                ),
            ]
        }
        TraceEvent::Frame(_) | TraceEvent::Superblock(_) => Vec::new(),
    }
}

/// What the trace has for a decoded block, in words. It states what the
/// trace has and what the capture asked for. It does not guess a cause.
#[must_use]
pub fn located(location: &TraceLocation, summary: &TraceSummary) -> (String, bool) {
    let decoded = block(&location.block);
    let mut facts = String::new();
    if summary.status != TraceStatus::Complete {
        facts.push_str(" The trace is partial.");
    }
    if location.coding.is_some() && summary.request.region.is_some() {
        facts.push_str(" The capture asked for a region of the picture.");
    }
    if location.superblock.is_some() && !summary.request.kinds.committed_blocks {
        facts.push_str(" The capture did not ask for committed nodes.");
    }
    match (location.coding, location.superblock, location.committed) {
        (None, _, _) => (
            format!(
                "Decoded block {decoded}: no committed coding of the trace holds the coded frame at byte {}. The trace has no decision for this frame.{facts}",
                count(location.coded_offset)
            ),
            true,
        ),
        (Some(_), None, _) => (
            format!(
                "Decoded block {decoded}: the trace has the coding of this frame, but no search of the superblock that holds the block.{facts}"
            ),
            true,
        ),
        (Some(_), Some(_), None) => (
            format!(
                "Decoded block {decoded}: the trace has no committed node with this identity. {} trials name exactly this node.{facts}",
                count(location.trials)
            ),
            true,
        ),
        (Some(_), Some(_), Some(_)) => (
            format!(
                "Decoded block {decoded}: the trace has its committed node and {} trials of exactly this node. Trials of other shapes in the superblock are in the list without the node filter.",
                count(location.trials)
            ),
            false,
        ),
    }
}

/// The trace status in words.
#[must_use]
pub fn status(summary: &TraceSummary) -> (String, bool) {
    match summary.status {
        TraceStatus::Complete => (
            "Complete. The trace has each event of its request.".to_owned(),
            false,
        ),
        TraceStatus::Partial(_) => (
            format!(
                "Partial. The capture stopped. {} events of the traced frames are not in the trace, and later frames are not traced.",
                count(summary.dropped_events)
            ),
            true,
        ),
        TraceStatus::Dropped(_) => ("Empty. The trace has no event.".to_owned(), true),
    }
}

/// Whether the capture stopped in `coding`: the last coding of a trace that
/// is not complete.
#[must_use]
pub fn stopped_in(
    summary: &TraceSummary,
    codings: &Listing<TraceCoding>,
    coding: &TraceCoding,
) -> bool {
    summary.status != TraceStatus::Complete
        && codings.total.is_some_and(|total| coding.index + 1 == total)
}

/// "Row 5 of 120", or the wait for the first page.
#[must_use]
pub fn position<T>(listing: &Listing<T>) -> String {
    match (listing.total, listing.selected) {
        (None, _) => "Reading…".to_owned(),
        (Some(0), _) => "No rows".to_owned(),
        (Some(total), None) => format!("{} rows", count(total)),
        (Some(total), Some(at)) => format!("Row {} of {}", count(at + 1), count(total)),
    }
}

/// "Rows 1 to 32 of 120": the rows that the explanation lists.
fn listed<T>(listing: &Listing<T>) -> String {
    let mut rows = listing.page().map(|(at, _)| at);
    let Some(first) = rows.next() else {
        return position(listing);
    };
    format!(
        "Rows {} to {} of {}",
        count(first + 1),
        count(rows.last().unwrap_or(first) + 1),
        count(listing.total.unwrap_or(0))
    )
}

/// The name of the output that the trace names: the sidecar name without
/// its extension. Never a folder.
#[must_use]
pub fn output_name(summary: &TraceSummary) -> String {
    let name = summary
        .sidecar
        .to_path_buf()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    clean(&name, MAX_LABEL, false)
}

fn section(text: &mut String, title: &str, facts: &[Fact]) {
    let _ = writeln!(text, "\n{title}");
    for (label, value) in facts {
        let _ = writeln!(text, "  {label}: {}", clean(value, usize::MAX, false));
    }
}

/// The plain text explanation of the selection, with its provenance. It
/// names files by name only and holds no media. `source` says what the
/// check compared of the source.
#[must_use]
pub fn explanation(
    decisions: &Decisions,
    app_version: &str,
    source: crate::trace::SourceMatch,
) -> Option<String> {
    let summary = &decisions.attached()?.summary;
    let coding = decisions.codings.current()?;
    let mut text = String::from("Splot Studio encoder decision explanation\n");
    let (status_text, _) = status(summary);
    section(
        &mut text,
        "Provenance",
        &[
            ("Studio", app_version.to_owned()),
            ("Splot", summary.codec_revision.clone()),
            ("Trace schema", summary.schema.to_string()),
            ("Output", output_name(summary)),
            (
                "Output SHA-256",
                format!(
                    "{} ({} bytes)",
                    summary.output.sha256,
                    count(summary.output.bytes)
                ),
            ),
            ("Status", status_text),
            (
                "Evidence",
                format!(
                    "In this session, Studio compared the trace with the job. The output matched \
                     by SHA-256 digest and size. The source matched by {}, not by its content. \
                     The settings and the codec revision matched.",
                    source.text()
                ),
            ),
        ],
    );
    if let Some(location) = decisions.located() {
        section(
            &mut text,
            "Decoded block",
            &[("Link", located(location, summary).0)],
        );
    }
    section(
        &mut text,
        "Frame coding",
        &coding_facts(coding, stopped_in(summary, &decisions.codings, coding)),
    );
    let superblock = decisions
        .superblocks
        .current()
        .filter(|_| decisions.superblocks.of == Some(coding.index));
    if let Some(superblock) = superblock {
        section(
            &mut text,
            "Superblock search",
            &superblock_facts(superblock),
        );
        if let Some(row) = decisions
            .events
            .current()
            .filter(|_| decisions.events.of == Some(superblock.index))
        {
            section(
                &mut text,
                "Event",
                &event_facts(&row.event, Some(coding), Some(superblock.search.lambda_q16)),
            );
        }
        let filter = decisions.filter();
        let mut shown = vec![(
            "Shown",
            format!(
                "{}. Kinds: partition trials {}, mode trials {}, committed nodes {}{}.",
                listed(&decisions.events),
                yes(filter.partition_trials),
                yes(filter.mode_trials),
                yes(filter.committed),
                filter
                    .block
                    .map_or_default(|node| format!(", only node {}", block(&node)))
            ),
        )];
        for (_, row) in decisions.events.page() {
            let line = event_row(&row.event);
            shown.push((
                "Event",
                format!("{} {}: {}", row.index, line.label, line.detail),
            ));
        }
        section(&mut text, "Event list", &shown);
    }
    section(
        &mut text,
        "Not recorded",
        &[("Encoder", NOT_RECORDED.to_owned())],
    );
    Some(text)
}

const fn yes(on: bool) -> &'static str {
    if on { "shown" } else { "hidden" }
}
