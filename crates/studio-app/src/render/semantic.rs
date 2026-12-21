// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Shared wording for the selected observation and offline reports.

use slint::ComponentHandle as _;
use std::fmt::Write as _;
use studio_domain::blocks::{BlockCoverage, BlockData, BlockPrediction, BlockReference};
use studio_domain::compare::headers::{FieldFact, FieldScope, HeaderMatch, HeaderRole};
use studio_domain::compare::regions::{CoefficientComparison, Correspondence, Facts, RegionReport};
use studio_domain::compare::{AlignmentBasis, Side};

use super::{blocks, evidence::value_text};
use crate::compare::semantic::Selection;
use crate::session::{Session, semantic::Evidence};
use crate::ui::{AppWindow, Semantic, SemanticView};

fn field(fact: Option<&FieldFact>) -> String {
    match fact {
        None => "No observation".into(),
        Some(FieldFact::Ambiguous) => "Ambiguous field".into(),
        Some(FieldFact::Absent(condition, value)) => value.map_or_else(
            || format!("Absent · {condition}"),
            |v| format!("Inferred {} · {condition}", value_text(v)),
        ),
        Some(FieldFact::Signaled(name, value, span)) => {
            let mut text = format!("Signaled {} · {name}", value_text(*value));
            if let Some(span) = span {
                let _ = write!(
                    text,
                    " · file bit {} · {} bits",
                    span.start.file_bit, span.bit_len
                );
            }
            text
        }
    }
}

fn reference(item: BlockReference) -> String {
    match item {
        BlockReference::Tip => "TIP".into(),
        BlockReference::Frame {
            list_index,
            slot,
            scaled,
        } => format!(
            "list {list_index}, slot {slot}, {}",
            match scaled {
                Some(true) => "scaled",
                Some(false) => "unscaled",
                None => "scaling unknown",
            }
        ),
    }
}

fn block_text(map: &RegionReport, side: Side, row: usize) -> String {
    let Some(region) = map.regions().get(row) else {
        return "No region".into();
    };
    let (capture, index) = match side {
        Side::A => (map.captures()[0], region.a),
        Side::B => (map.captures()[1], region.b),
    };
    let Some(record) = index.and_then(|i| capture.records.get(i)) else {
        return "No unique observation".into();
    };
    let view = blocks::row(record);
    let mut text = [view.title, view.prediction, view.quantizer, view.identity]
        .iter()
        .filter(|part| !part.is_empty())
        .map(|part| part.as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    if let BlockData::Coding {
        prediction: Some(BlockPrediction::Inter { references, .. }),
        ..
    } = &record.data
    {
        for item in references.iter().flatten() {
            let _ = write!(text, " · {}", reference(*item));
        }
    }
    text
}

fn overlaps(map: &RegionReport, left: usize, right: usize, detail: &mut String) {
    // Count distinct partners. The same two records can span several adjacent strips.
    const _: () = assert!(studio_domain::blocks::MAX_BLOCK_RECORDS <= u64::BITS);
    let mut a = 0_u64;
    let mut b = 0_u64;
    for item in map.regions() {
        if let (Some(i), Some(j), Correspondence::Paired { .. }) =
            (item.a, item.b, item.correspondence)
        {
            if i == left {
                b |= 1_u64 << j;
            }
            if j == right {
                a |= 1_u64 << i;
            }
        }
    }
    if b.count_ones() > 1 {
        let _ = writeln!(
            detail,
            "This A record overlaps {} B records in the selection.",
            b.count_ones()
        );
    }
    if a.count_ones() > 1 {
        let _ = writeln!(
            detail,
            "This B record overlaps {} A records in the selection.",
            a.count_ones()
        );
    }
}

fn region_text(map: &RegionReport, row: usize, detail: &mut String) -> String {
    let Some(region) = map.regions().get(row) else {
        return "No region".into();
    };
    let [a, b] = map.captures().map(|capture| capture.coverage);
    let coverage = if a == BlockCoverage::Complete && b == BlockCoverage::Complete {
        "Complete"
    } else {
        "Partial"
    };
    let _ = writeln!(
        detail,
        "{coverage} capture · A {a:?} · B {b:?} · Decoder observations"
    );
    let relation = match region.correspondence {
        Correspondence::OnlyA => "Only A",
        Correspondence::OnlyB => "Only B",
        Correspondence::Unknown => "Unknown",
        Correspondence::Ambiguous => "Ambiguous",
        Correspondence::Paired {
            geometry,
            owner,
            facts,
        } => {
            let _ = writeln!(detail, "Geometry {geometry:?} · Tile or tree {owner:?}");
            if let (Some(left), Some(right)) = (region.a, region.b) {
                overlaps(map, left, right, detail);
            }
            match facts {
                Facts::Partition(split) => {
                    let _ = writeln!(detail, "Split {split:?}");
                    "Partition"
                }
                Facts::Motion(motion) => {
                    let _ = writeln!(detail, "Resolved motion {motion:?}");
                    "Motion"
                }
                Facts::Coding {
                    mode,
                    references,
                    qindex,
                    segment,
                } => {
                    let _ = writeln!(
                        detail,
                        "Mode {mode:?} · Reference slots {references:?} · Q {qindex:?} · Segment {segment:?}"
                    );
                    "Coding block"
                }
                Facts::Transform => "Transform",
            }
        }
    };
    format!("{relation} · {}", blocks::rect(region.rect))
}

fn cells(text: &mut String, result: &CoefficientComparison) {
    match result {
        CoefficientComparison::Unknown([a, b]) => {
            let _ = writeln!(text, "Cell evidence unavailable · A {a:?} · B {b:?}");
        }
        CoefficientComparison::Incompatible => text
            .push_str("The transform domains, scans or scales differ. No cells were compared.\n"),
        CoefficientComparison::Compared {
            width,
            height,
            differences,
        } => {
            let _ = writeln!(
                text,
                "{} changed cells in the {width}×{height} grid · B minus A",
                differences.len()
            );
            for change in differences {
                let _ = writeln!(
                    text,
                    "Raster {} · quantized {:+} · dequantized {:+}",
                    change.raster, change.quantized, change.dequantized
                );
            }
        }
    }
}

fn describe(selection: Selection, evidence: &Evidence) -> (String, String, String) {
    let report = &evidence.headers;
    let basis = match report.basis {
        AlignmentBasis::Provenance => "Common source".into(),
        AlignmentBasis::Timestamps => "Exact timestamps".into(),
        AlignmentBasis::AssumedOffset { offset } => format!("Assumed offset {offset:+}"),
    };
    let scope = match selection.area {
        Some(area) if area.transforms => "Transforms".to_owned(),
        Some(_) => "Blocks".to_owned(),
        None => format!("{:?} header", report.role),
    };
    let mut context = format!("{basis} · {scope} · Grain {:?}", report.grain);
    let mut detail = String::new();
    let row = selection.row as usize;
    let title = if let (Some(map), Some(area)) = (&evidence.regions, selection.area) {
        let _ = write!(
            context,
            " · {:?} · Luma area {}",
            area.plane,
            blocks::rect(area.rect)
        );
        region_text(map, row, &mut detail)
    } else {
        match &report.result {
            HeaderMatch::Ambiguous(reason) => format!("Ambiguous · {reason}"),
            HeaderMatch::Unmatched => "Unmatched output".into(),
            HeaderMatch::Matched { complete, .. } => {
                context.push_str(if *complete {
                    " · Complete modeled syntax"
                } else {
                    " · Partial syntax or unknown fields"
                });
                if let Some(item) = evidence.fields().get(row) {
                    let scope: Vec<_> = item
                        .scope
                        .iter()
                        .map(|part| match part {
                            FieldScope::Structure(name) => name.clone(),
                            FieldScope::Item(name, i) => format!("{name}[{i}]"),
                            FieldScope::Branch(name, flag) => format!("{name} = {flag}"),
                        })
                        .collect();
                    let _ = writeln!(detail, "{}", scope.join(" / "));
                    format!("{:?} · {}", item.relation, item.name)
                } else {
                    "No comparable fields".into()
                }
            }
        }
    };
    for side in [Side::A, Side::B] {
        let Some(header) = evidence.header(side) else {
            let _ = writeln!(detail, "{side} · No matched output");
            continue;
        };
        let obu = &header.obu;
        let _ = writeln!(
            detail,
            "{side} · Output {} · OBU byte {} · Coded byte {} · X{}/M{}/T{} · {:?}",
            header.entry.ordinal,
            obu.header.offset,
            header.entry.coded_offset,
            obu.extended_layer_id.value,
            obu.embedded_layer_id.value,
            obu.temporal_layer_id.value,
            header.selection
        );
        if let Some(map) = &evidence.regions {
            let _ = writeln!(detail, "{}", block_text(map, side, row));
        } else if let Some(item) = evidence.fields().get(row) {
            let _ = writeln!(
                detail,
                "{}",
                field(match side {
                    Side::A => item.a.as_ref(),
                    Side::B => item.b.as_ref(),
                })
            );
        }
    }
    if let Some(result) = &evidence.cells {
        cells(&mut detail, result);
    }
    let total = evidence.total();
    let title = if total > 0 {
        format!(
            "{} of {total} · {title}",
            u64::from(selection.first) + u64::from(selection.row) + 1
        )
    } else {
        title
    };
    (context, title, detail)
}

pub(super) fn render(window: &AppWindow, session: &Session) {
    let available = session.semantic_available();
    let mut view = SemanticView {
        streams: session
            .compare()
            .status()
            .setup()
            .is_some_and(|s| matches!(s.a, studio_domain::compare::Reference::Stream(_))),
        available,
        running: session.semantic_worker().is_some(),
        matched: session
            .compare_position()
            .is_some_and(studio_domain::compare::Position::is_matched),
        notice: if session.compare_position().is_none()
            && let crate::compare::Status::Ready(pair) = session.compare().status()
            && let Err(reason) = pair.alignment()
        {
            format!("Cannot align the outputs. {reason}").into()
        } else if !available && session.semantic_notice().is_empty() {
            "Choose two AV2 streams and pause at an output.".into()
        } else {
            session.semantic_notice().into()
        },
        ..SemanticView::default()
    };
    let panel = window.global::<Semantic>();
    if let Some((selection, evidence)) = session.semantic_evidence() {
        let (context, title, detail) = describe(selection, evidence);
        let previous = panel.get_view();
        if previous.running || previous.context != context.as_str() {
            panel.set_scope_index(match selection.area {
                Some(area) if area.transforms => 4,
                Some(_) => 3,
                None => match selection.role {
                    HeaderRole::Sequence => 0,
                    HeaderRole::Coded => 1,
                    HeaderRole::Showing => 2,
                },
            });
            panel.set_single(selection.area.is_some_and(|area| area.point_only));
        }
        view.context = context.into();
        view.title = title.into();
        view.detail = detail.into();
        let index = selection.row + selection.first;
        view.previous = index > 0;
        view.next = index < evidence.total().saturating_sub(1);
        view.has_a = evidence.headers.a.is_some();
        view.has_b = evidence.headers.b.is_some();
        view.locate = evidence.regions.is_some();
        if let (Some(map), Some(area)) = (&evidence.regions, selection.area)
            && let Some(region) = map.regions().get(selection.row as usize)
            && let Some(edges) = session.compare_pictures().outline(area.plane, region.rect)
        {
            [
                view.region_x,
                view.region_y,
                view.region_width,
                view.region_height,
            ] = edges;
        }
        view.cells = evidence.cells.is_none()
            && evidence
                .regions
                .as_ref()
                .is_some_and(|map| map.coefficients(selection.row as usize).is_ok());
    }
    panel.set_view(view);
}

pub(crate) fn append(text: &mut String, session: &Session) {
    let Some((selection, evidence)) = session.semantic_evidence() else {
        return;
    };
    let (context, title, detail) = describe(selection, evidence);
    let headers = &evidence.headers;
    let _ = writeln!(
        text,
        "\nSelected AV2 evidence · Schema {} · Codec {}",
        headers.schema, headers.codec_revision
    );
    for (side, source) in ["A", "B"].into_iter().zip(&headers.sources) {
        let _ = writeln!(
            text,
            "{side} · SHA-256 {} · {} bytes",
            source.digest.sha256, source.digest.bytes
        );
    }
    let _ = writeln!(text, "{context}\n{title}\n{detail}");
}
