// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents the decoder records of the selected coded frame.

use std::any::Any;
use std::fmt::Write as _;
use std::sync::Arc;

use slint::{ComponentHandle, Model, ModelRc, ModelTracker};
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockMotion, BlockPrediction, BlockRecord, BlockRect,
    BlockTree, BlockVector, IntraAngleDelta, IntraPredictor,
};

use super::{model, references::output_text};
use crate::analysis::{Document, Input, block_map::FrameMap, blocks::TAB};
use crate::present;
use crate::ui::{AppWindow, BlockTableRow, Blocks, Share};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    super::stages::bind(window, send.clone());
    let blocks = window.global::<Blocks>();
    blocks.on_inspect({
        let send = send.clone();
        move || send(Input::InspectBlocks)
    });
    blocks.on_cancel(move || send(Input::StopBlocks));
}

pub(super) fn render_document(view: &Blocks<'_>, document: Option<&Document>) {
    let document = document.filter(|doc| doc.evidence.tab == TAB && !doc.layers.shown);
    let busy = document.is_some_and(|doc| doc.blocks.busy());
    let stopping = document.is_some_and(|doc| doc.blocks.stopping());
    let ready = document.is_some_and(Document::block_query_ready);
    let map = document.filter(|_| ready).and_then(Document::block_map);
    let evidence = map.map(|map| map.evidence().as_ref());
    view.set_busy(busy);
    view.set_stopping(stopping);
    // Complete and permanent answers have nothing more to read.
    let unfinished = evidence.map_or_else(
        || document.is_some_and(|doc| doc.blocks.notice().is_some()),
        |evidence| {
            matches!(
                evidence.coverage,
                BlockCoverage::Cancelled
                    | BlockCoverage::DecodeFailed
                    | BlockCoverage::AllocationFailed
            )
        },
    );
    view.set_can_inspect(ready && !busy && unfinished);
    let status = if let Some(evidence) = evidence {
        let count = evidence.records.len();
        match evidence.coverage {
            BlockCoverage::Complete => format!("{count} decoder records in the requested scope."),
            BlockCoverage::Truncated => format!(
                "Partial result. A capture limit stopped the query after {count} decoder records."
            ),
            BlockCoverage::Cancelled => {
                format!("Inspection stopped. {count} decoder records are available.")
            }
            BlockCoverage::FrameNotFound => super::NO_CODED_PICTURE.to_owned(),
            BlockCoverage::Unavailable => {
                "The decoder could not provide block evidence for this frame.".to_owned()
            }
            BlockCoverage::DecodeFailed => format!(
                "The decoder failed during inspection. {count} partial records are available."
            ),
            BlockCoverage::AllocationFailed => format!(
                "The decoder ran out of space for evidence. {count} partial records are available."
            ),
        }
    } else if let Some(notice) = document.and_then(|doc| doc.blocks.notice()) {
        notice.to_owned()
    } else if stopping {
        "Stopping block inspection. The current decode unit must finish.".to_owned()
    } else if busy {
        "Decoding the selected frame and its prerequisites…".to_owned()
    } else if ready {
        String::new()
    } else {
        "Select an indexed coded frame in the timeline or OBU list.".to_owned()
    };
    let shown = view.get_rows();
    let unchanged = match (shown.as_any().downcast_ref::<Rows>(), map) {
        (Some(rows), Some(map)) => Arc::ptr_eq(&rows.0, map),
        _ => false,
    };
    // The answer comes from all the records, so it changes only with them.
    if !unchanged {
        let waiting = busy || document.is_some_and(|doc| doc.timeline().resolving());
        let (title, summary) = headline(evidence, waiting, ready, &status);
        view.set_title(title.into());
        view.set_summary(summary.into());
        view.set_shares(model(evidence.map_or_default(shares)));
        view.set_rows(map.map_or_default(|map| ModelRc::new(Rows(map.clone()))));
    }
    view.set_status(status.into());
    let context = document.zip(evidence).and_then(|(doc, evidence)| {
        evidence.frame.map(|frame| {
            format!(
                "Coded byte {}. Sequence byte {}. Layers X{}/M{}/T{}. Replay prefix totals {} bytes. {} Q shows the block qindex before plane adjustments.",
                frame.coded_offset,
                frame.sequence_offset,
                frame.layers.extended,
                frame.layers.embedded,
                frame.layers.temporal,
                evidence.replayed_through,
                output_text(doc, frame.coded_offset),
            )
        })
    });
    view.set_context(context.unwrap_or_default().into());
}

/// One row for each record. A frame can have more than a hundred thousand, so
/// a row gets its text when the list shows it.
struct Rows(Arc<FrameMap>);

impl Model for Rows {
    type Data = BlockTableRow;

    fn row_count(&self) -> usize {
        self.0.table().len()
    }

    fn row_data(&self, index: usize) -> Option<BlockTableRow> {
        let at = *self.0.table().get(index)? as usize;
        self.0.records().get(at).map(row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        // The records never change. Another capture replaces them.
        &()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The coding blocks of the luma or shared tree: each covers its picture area
/// once.
fn blocks(
    evidence: &BlockEvidence,
) -> impl Iterator<Item = (&BlockRecord, Option<&BlockPrediction>, u32)> {
    evidence
        .records
        .iter()
        .filter_map(|record| match &record.data {
            BlockData::Coding {
                prediction, qindex, ..
            } if record.id.tree != BlockTree::Chroma => {
                Some((record, prediction.as_ref(), *qindex))
            }
            _ => None,
        })
}

/// The answer in plain words. Problems replace it with their own text.
fn headline(
    evidence: Option<&BlockEvidence>,
    busy: bool,
    ready: bool,
    status: &str,
) -> (String, String) {
    let Some(evidence) = evidence else {
        let title = if busy {
            "Reading blocks…"
        } else if ready {
            "The blocks are not read"
        } else {
            "No picture selected"
        };
        return (title.to_owned(), status.to_owned());
    };
    let count = blocks(evidence).count();
    let noun = if count == 1 { "block" } else { "blocks" };
    let title = if evidence.coverage == BlockCoverage::FrameNotFound {
        "No blocks here".to_owned()
    } else {
        format!("{} coding {noun}", present::count(count as u64))
    };
    if evidence.coverage != BlockCoverage::Complete {
        return (title, status.to_owned());
    }
    let mut parts = Vec::new();
    let side = |rect: BlockRect| (u64::from(rect.width) * u64::from(rect.height), rect);
    let sizes = || blocks(evidence).map(|(record, ..)| side(record.id.coded));
    if let Some(((small, least), (large, most))) = sizes()
        .min_by_key(|(area, _)| *area)
        .zip(sizes().max_by_key(|(area, _)| *area))
    {
        parts.push(if small == large {
            let each = if sizes().nth(1).is_some() {
                "Each is "
            } else {
                ""
            };
            format!("{each}{} × {}", most.width, most.height)
        } else {
            format!(
                "From {} × {} to {} × {}",
                least.width, least.height, most.width, most.height
            )
        });
    }
    let quantizers = || blocks(evidence).map(|(.., q)| q);
    if let Some((low, high)) = quantizers().min().zip(quantizers().max()) {
        parts.push(if low == high {
            format!("Quantizer {low}")
        } else {
            format!("Quantizer {low} to {high}")
        });
    }
    (title, parts.join(" · "))
}

/// How much of the visible picture area each kind of prediction covers, the
/// largest first.
fn shares(evidence: &BlockEvidence) -> Vec<Share> {
    let mut areas = [
        ("From this picture (intra)", 0_u64),
        ("From other pictures (inter)", 0),
        ("Copied within this picture", 0),
        ("Prediction unavailable", 0),
    ];
    for (record, prediction, _) in blocks(evidence) {
        let kind = match prediction {
            Some(BlockPrediction::Intra { .. }) => 0,
            Some(BlockPrediction::Inter { .. }) => 1,
            Some(BlockPrediction::IntraBlockCopy) => 2,
            None => 3,
        };
        areas[kind].1 += record
            .visible
            .map_or(0, |rect| u64::from(rect.width) * u64::from(rect.height));
    }
    areas.sort_by_key(|(_, area)| std::cmp::Reverse(*area));
    super::shares(&areas, |_, percent| percent)
}

pub(super) fn row(record: &BlockRecord) -> BlockTableRow {
    let tree = match record.id.tree {
        // One tree for all planes is the usual case.
        BlockTree::Shared => "",
        BlockTree::Luma => " · Luma tree",
        BlockTree::Chroma => " · Chroma tree",
    };
    let mut identity = format!("Tile {}{tree}", record.id.tile);
    let (kind, prediction, quantizer) = match &record.data {
        BlockData::Partition { split } => ("Partition", split.clone(), String::new()),
        BlockData::Coding {
            has_chroma,
            prediction,
            qindex,
            segment,
        } => {
            let _ = write!(identity, " · Segment {segment}");
            let mut prediction = one_line(&prediction_text(prediction.as_ref()));
            if *has_chroma && record.id.tree == BlockTree::Shared {
                prediction.push_str(" · Chroma");
            }
            ("Coding block", prediction, format!("Q {qindex}"))
        }
        BlockData::Motion { motion } => ("Motion", one_line(&motion_text(*motion)), String::new()),
        BlockData::Transform { transform } => (
            "Transform",
            format!("{:?} {}", transform.id.plane, rect(transform.id.coded)),
            String::new(),
        ),
    };
    if let Some(parent) = record.parent {
        let _ = write!(identity, " · In {}", rect(parent.coded));
    }
    match record.visible {
        Some(visible) if visible == record.id.coded => {}
        Some(visible) => {
            let _ = write!(identity, " · Visible {}", rect(visible));
        }
        None => identity.push_str(" · Outside view"),
    }
    BlockTableRow {
        title: format!("{kind} {}", rect(record.id.coded)).into(),
        prediction: prediction.into(),
        quantizer: quantizer.into(),
        identity: identity.into(),
    }
}

fn one_line(text: &str) -> String {
    text.replace('\n', " · ")
}

pub(super) fn rect(rect: BlockRect) -> String {
    format!("({}, {}) {}×{}", rect.x, rect.y, rect.width, rect.height)
}

pub(super) fn prediction_text(prediction: Option<&BlockPrediction>) -> String {
    match prediction {
        Some(BlockPrediction::Intra { luma, chroma }) => {
            let mut text = "Intra".to_owned();
            if let Some(luma) = luma {
                text.push_str("\nY ");
                text.push_str(&intra_text(luma));
            }
            if let Some(chroma) = chroma {
                text.push_str("\nUV ");
                text.push_str(&intra_text(chroma));
            }
            text
        }
        Some(BlockPrediction::Inter {
            mode, inter_intra, ..
        }) => match inter_intra {
            Some(intra) => format!("Inter\n{mode}\nInter-intra {intra}"),
            None => format!("Inter\n{mode}"),
        },
        Some(BlockPrediction::IntraBlockCopy) => "Intra block copy".to_owned(),
        None => "Unavailable".to_owned(),
    }
}

fn intra_text(predictor: &IntraPredictor) -> String {
    match predictor {
        IntraPredictor::Mode {
            name,
            reference_line,
            angle_delta,
            ..
        } => {
            let mut text = reference_line
                .filter(|line| *line > 0)
                .map_or_else(|| name.clone(), |line| format!("{name}, line {line}"));
            let delta = match angle_delta {
                Some(IntraAngleDelta::DecodedLuma(delta)) => format!("Y mode delta {delta}"),
                Some(IntraAngleDelta::ChromaFromLuma(delta)) => format!("Y supplies delta {delta}"),
                Some(IntraAngleDelta::ChromaDerived(delta)) => format!("Derived delta {delta}"),
                Some(IntraAngleDelta::DpcmZero) => "DPCM delta 0".to_owned(),
                None => return text,
            };
            text.push('\n');
            text.push_str(&delta);
            text
        }
        IntraPredictor::Palette { colors } => format!("Palette ({colors} colors)"),
        IntraPredictor::Dip { mode, .. } => format!("DIP {mode}"),
        IntraPredictor::ChromaFromLuma { mode, .. } => format!("CfL {mode}"),
    }
}

fn motion_text(motion: BlockMotion) -> String {
    let vector = |vector: BlockVector| format!("({}, {})", vector.col, vector.row);
    match motion {
        BlockMotion::Inter { vectors, .. } => {
            let vectors = vectors.map(|value| value.map_or_else(|| "—".to_owned(), vector));
            format!("Base motion (⅛)\n{} / {}", vectors[0], vectors[1])
        }
        BlockMotion::IntraBlockCopy { vector: copy, .. } => {
            format!("Copy vector (⅛)\n{}", vector(copy))
        }
    }
}
