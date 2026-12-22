// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The current crop and its matching rows, as shown by Slint.

use std::any::Any;
use std::fmt::Write as _;
use std::sync::Arc;

use slint::{Color, ComponentHandle as _, Model, ModelRc, ModelTracker};
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockPrediction, BlockRecord, BlockRect, BlockTree, IntraPredictor,
};
use studio_domain::preview::SamplePlane;

use super::{
    blocks::{prediction_text, rect},
    picture::fact,
    refill,
};
use crate::analysis::block_map::geometry;
use crate::analysis::block_overlay::{Listing, Mode, Overlay, sample_rect};
use crate::ui::{AppWindow, BlockOutline, BlockOverlay, Fact, OverlayRow};

mod paint;

const TABLE_ROWS: usize = 10;

/// Wires the drawing of the outlines. The callbacks are pure: Slint asks again
/// only when the outlines or the painted size change.
pub(crate) fn bind_drawing(window: &AppWindow) {
    let view = window.global::<BlockOverlay>();
    view.on_paint(|outlines, width, height, scale| {
        scene(&outlines).map_or_else(slint::Image::default, |scene| {
            let buffer = paint::draw(&scene.outlines, scene.samples(), (width, height), scale);
            slint::Image::from_rgba8_premultiplied(buffer)
        })
    });
    view.on_labels(|outlines, width, height| {
        super::model(scene(&outlines).map_or_else(Vec::new, |scene| scene.labels((width, height))))
    });
}

pub(super) fn render(view: &BlockOverlay<'_>, overlay: &Overlay) {
    view.set_mode(overlay.mode as i32);
    view.set_plane(match overlay.plane {
        None => 0,
        Some(SamplePlane::Y) => 1,
        Some(SamplePlane::U) => 2,
        Some(SamplePlane::V) => 3,
    });
    view.set_tool(overlay.tool);
    view.set_can_pick(overlay.picture.is_some());
    view.set_busy(overlay.busy());
    view.set_has_selected(overlay.selected_record().is_some());
    view.set_can_select_parent(overlay.can_select_parent());
    let status = status(overlay);
    let complete = !overlay.busy()
        && overlay.notice.is_none()
        && overlay
            .map()
            .is_some_and(|map| map.coverage() == BlockCoverage::Complete);
    view.set_notice(if complete { "" } else { &status }.into());
    view.set_status(status.into());
    view.set_legend(match overlay.mode {
        Mode::Off => "",
        Mode::Partitions => "SB is a superblock. P is a partition. B is a coding block. SB/B is an unsplit superblock.",
        Mode::Transforms => "Y, U and V identify the transform plane. Select a transform for its details.",
        Mode::Quantizer => "Q shows the decoder's effective qindex before plane adjustments. Select a small region to read its value.",
        Mode::Segment => "S shows the decoded segment ID.",
        Mode::Tools => "+ means used. − means unused. ? means the decoder could not provide this fact.",
    }.into());

    if let Some(picture) = overlay.picture {
        let (width, height) = picture.viewport.size();
        view.set_sample_width(as_int(width));
        view.set_sample_height(as_int(height));
    }
    let listing = overlay.listing();
    let count = listing.as_ref().map_or(0, |listing| listing.len());
    let selected = listing
        .as_ref()
        .and_then(|listing| overlay.selected_row(listing));
    let first = selected.map_or(0, |row| row / TABLE_ROWS * TABLE_ROWS);
    let rows: Vec<_> = (first..count)
        .take(TABLE_ROWS)
        .filter_map(|row| {
            let record = listing.as_ref()?.record(row)?;
            Some(OverlayRow {
                label: format!("{} · {}", row_label(overlay, record), identity(record)).into(),
                detail: rect(geometry(record)).into(),
                selected: Some(row) == selected,
            })
        })
        .collect();
    view.set_first_row(as_int(first));
    view.set_row_count(as_int(count));
    if let Some(rows) = refill(&view.get_rows(), rows) {
        view.set_rows(rows);
    }
    view.set_picked(picked(overlay).into());
    let (title, summary, facts) = describe(overlay);
    view.set_title(title.into());
    view.set_summary(summary.into());
    if let Some(facts) = refill(&view.get_facts(), facts) {
        view.set_facts(facts);
    }

    let shown = view.get_outlines();
    match listing {
        Some(listing) => {
            let key = SceneKey {
                selected: selected.and_then(|row| listing.rows.get(row).copied()),
                tool: overlay.tool,
                listing,
            };
            if scene(&shown).is_none_or(|scene| scene.key != key) {
                view.set_outlines(ModelRc::new(Scene::new(key, overlay)));
            }
        }
        None if scene(&shown).is_some() => view.set_outlines(ModelRc::default()),
        None => {}
    }
}

fn scene(outlines: &ModelRc<BlockOutline>) -> Option<&Scene> {
    outlines.as_any().downcast_ref()
}

/// What decides the outlines and their colors.
struct SceneKey {
    listing: Arc<Listing>,
    selected: Option<usize>,
    tool: i32,
}

impl PartialEq for SceneKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.listing, &other.listing)
            && self.selected == other.selected
            && self.tool == other.tool
    }
}

/// The outlines in painter's order. A whole frame has too many for one Slint
/// element each, so [`paint`] draws them, and Slint gets the labels.
struct Scene {
    key: SceneKey,
    outlines: Vec<Outline>,
}

/// One outline in samples of the painted crop.
#[derive(Clone, Copy)]
struct Outline {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    line: Color,
    tint: Color,
    strong: bool,
    selected: bool,
    label: Option<Badge>,
}

/// The short text in the corner of an outline.
#[derive(Clone, Copy)]
enum Badge {
    Text(&'static str),
    Quantizer(u32),
    Segment(u8),
}

impl Scene {
    fn new(key: SceneKey, overlay: &Overlay) -> Self {
        let listing = &key.listing;
        let records = listing.map.records();
        let mut drawn: Vec<Option<Outline>> = vec![None; records.len()];
        // The top outline owns the label when nodes share one origin. Such
        // nodes are neighbors in the list, and the smallest one is on top.
        let mut owner: Option<usize> = None;
        for &index in &listing.rows {
            let Some(next) = outline(overlay, listing, index, key.selected) else {
                continue;
            };
            let area = |item: Outline| {
                (
                    item.selected,
                    -i64::from(item.width) * i64::from(item.height),
                )
            };
            if let Some(top) = owner
                && let Some(other) = drawn[top]
                && (other.x, other.y) == (next.x, next.y)
            {
                let loser = if area(next) >= area(other) {
                    top
                } else {
                    index
                };
                drawn[index] = Some(next);
                if let Some(item) = &mut drawn[loser] {
                    item.label = None;
                }
                if loser == top {
                    owner = Some(index);
                }
            } else {
                drawn[index] = Some(next);
                owner = Some(index);
            }
        }
        let selected = key.selected.and_then(|index| drawn[index].take());
        let outlines = listing
            .map
            .paint_order()
            .iter()
            .filter_map(|&index| drawn[index as usize])
            .chain(selected)
            .collect();
        Self { key, outlines }
    }

    /// The outlines that need Slint elements: those that can hold a label, and
    /// the selected one with its ring. `size` is the painted size.
    fn labels(&self, size: (f32, f32)) -> Vec<BlockOutline> {
        let (width, height) = self.samples();
        self.outlines
            .iter()
            .filter_map(|item| {
                let mut row = item.row();
                // Slint measures the text and hides a label that does not
                // fit. No caption is smaller than this.
                let least = 8.0 + 4.0 * as_float(as_int(row.label.chars().count()));
                let fits = item.label.is_some()
                    && size.0 * as_float(item.width) / width >= least
                    && size.1 * as_float(item.height) / height >= 16.0;
                if !fits {
                    row.label = slint::SharedString::new();
                }
                (fits || item.selected).then_some(row)
            })
            .collect()
    }

    fn samples(&self) -> (f32, f32) {
        let (width, height) = self.key.listing.viewport().size();
        let float = |value| as_float(as_int(value).max(1));
        (float(width), float(height))
    }
}

impl Outline {
    fn row(self) -> BlockOutline {
        BlockOutline {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            line: self.line,
            tint: self.tint,
            strong: self.strong,
            selected: self.selected,
            label: match self.label {
                None => slint::SharedString::new(),
                Some(Badge::Text(text)) => text.into(),
                Some(Badge::Quantizer(qindex)) => slint::format!("Q {qindex}"),
                Some(Badge::Segment(segment)) => slint::format!("S {segment}"),
            },
        }
    }
}

impl Model for Scene {
    type Data = BlockOutline;

    fn row_count(&self) -> usize {
        self.outlines.len()
    }

    fn row_data(&self, row: usize) -> Option<BlockOutline> {
        self.outlines.get(row).map(|item| item.row())
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        // A scene never changes. Another scene replaces it.
        &()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn status(overlay: &Overlay) -> String {
    if overlay.picture.is_none() {
        return "Decoder evidence requires a paused picture with a coded frame location."
            .to_owned();
    }
    if let Some(notice) = &overlay.notice {
        return notice.clone();
    }
    let Some(map) = overlay.map() else {
        return if overlay.busy() {
            "Reading decoder evidence. Studio can decode earlier frames first."
        } else {
            "No decoder evidence for this picture."
        }
        .to_owned();
    };
    if overlay.busy() {
        return "Reading the coefficients of the selected transform…".to_owned();
    }
    match map.coverage() {
        BlockCoverage::Complete => {
            let shown = overlay.listing().map_or(0, |listing| listing.len());
            format!(
                "Complete frame · {shown} regions in view ({} decoder records).",
                map.records().len()
            )
        }
        BlockCoverage::Truncated => {
            "The capture reached its limit. Some regions are uncaptured.".to_owned()
        }
        BlockCoverage::Cancelled => "Capture stopped. Some regions may be uncaptured.".to_owned(),
        BlockCoverage::DecodeFailed => {
            "The decoder failed during capture. Some regions may be uncaptured.".to_owned()
        }
        BlockCoverage::AllocationFailed => {
            "The decoder ran out of space for evidence. Some regions may be uncaptured.".to_owned()
        }
        BlockCoverage::Unavailable | BlockCoverage::FrameNotFound => {
            "Block evidence is unavailable for this picture.".to_owned()
        }
    }
}

fn label(record: &BlockRecord) -> String {
    match &record.data {
        BlockData::Partition { split } if record.parent.is_none() => format!("Superblock {split}"),
        BlockData::Partition { split } => format!("Partition {split}"),
        BlockData::Coding { .. } if record.parent.is_none() => {
            "Superblock · Coding block".to_owned()
        }
        BlockData::Coding { .. } => "Coding block".to_owned(),
        BlockData::Transform { transform } => {
            format!("{} transform", plane_label(transform.id.plane))
        }
        BlockData::Motion { .. } => "Motion".to_owned(),
    }
}

fn row_label(overlay: &Overlay, record: &BlockRecord) -> String {
    match (&record.data, overlay.mode) {
        (BlockData::Coding { qindex, .. }, Mode::Quantizer) => format!("Q {qindex}"),
        (BlockData::Coding { segment, .. }, Mode::Segment) => format!("Segment {segment}"),
        (BlockData::Coding { prediction, .. }, Mode::Tools) => {
            tool_use(overlay, prediction.as_ref())
                .map_or("Unavailable", |used| if used { "Used" } else { "Unused" })
                .to_owned()
        }
        _ => label(record),
    }
}

fn identity(record: &BlockRecord) -> String {
    let tree = match record.id.tree {
        BlockTree::Shared => "shared tree",
        BlockTree::Luma => "luma tree",
        BlockTree::Chroma => "chroma tree",
    };
    format!("Tile {} · {tree}", record.id.tile)
}

pub(super) const fn plane_name(plane: SamplePlane) -> &'static str {
    match plane {
        SamplePlane::Y => "luma",
        SamplePlane::U => "U",
        SamplePlane::V => "V",
    }
}

/// The selected block in plain words, and its facts.
fn describe(overlay: &Overlay) -> (String, String, Vec<Fact>) {
    let Some(record) = overlay.selected_record() else {
        let title = match overlay.mode {
            Mode::Off => "",
            Mode::Partitions => "How the picture splits into blocks",
            Mode::Transforms => "How the residual is transformed",
            Mode::Quantizer => "How finely each block is coded",
            Mode::Segment => "Which segment each block uses",
            Mode::Tools => "Which blocks use this tool",
        };
        let hint = if overlay.picture.is_some() {
            "Click a block in the picture to see its details."
        } else {
            ""
        };
        return (title.to_owned(), hint.to_owned(), Vec::new());
    };
    let area = geometry(record);
    let place = |rect: BlockRect| format!("({}, {})", rect.x, rect.y);
    let size = |rect: BlockRect| format!("{} × {}", rect.width, rect.height);
    let mut facts = vec![fact("Position", place(area))];
    let (title, summary) = match &record.data {
        BlockData::Coding {
            prediction,
            segment,
            qindex,
            ..
        } => {
            if overlay.mode == Mode::Tools {
                let state = tool_use(overlay, prediction.as_ref())
                    .map_or("Unavailable", |used| if used { "Used" } else { "Not used" });
                facts.push(fact("Selected tool", state));
            }
            facts.push(fact("Quantizer", qindex.to_string()));
            facts.push(fact("Segment", segment.to_string()));
            let summary = match prediction {
                Some(BlockPrediction::Intra { .. }) => {
                    "Predicted from its neighbors in this picture."
                }
                Some(BlockPrediction::Inter { .. }) => "Predicted from other pictures.",
                Some(BlockPrediction::IntraBlockCopy) => {
                    "Copied from an earlier part of this picture."
                }
                None => "Its prediction is unavailable.",
            };
            (format!("{} coding block", size(area)), summary.to_owned())
        }
        BlockData::Partition { split } => {
            facts.push(fact("Partition type", split.as_str()));
            let name = if record.parent.is_none() {
                "superblock"
            } else {
                "partition"
            };
            (
                format!("{} {name}", size(area)),
                "Contains smaller blocks. Click inside it to select one.".to_owned(),
            )
        }
        BlockData::Transform { transform } => {
            let plane = plane_name(transform.id.plane);
            let summary = match overlay.selected_transform_details() {
                Some(detail) if detail.has_coefficients => {
                    facts.push(fact(
                        "Type",
                        detail.plane_tx_type.as_deref().unwrap_or("Unavailable"),
                    ));
                    facts.push(fact("Lossless", if detail.lossless { "Yes" } else { "No" }));
                    "Adds decoded detail to the prediction."
                }
                Some(detail) => {
                    facts.push(fact("Lossless", if detail.lossless { "Yes" } else { "No" }));
                    "All coefficients are zero. The prediction stays as it is."
                }
                None if overlay.busy() => "Reading transform details…",
                None => "Transform details are unavailable.",
            };
            (
                format!("{} {plane} transform", size(transform.id.coded)),
                summary.to_owned(),
            )
        }
        BlockData::Motion { .. } => (label(record), String::new()),
    };
    facts.push(fact(
        "Covers",
        match record.id.tree {
            BlockTree::Shared => "Luma and chroma",
            BlockTree::Luma => "Luma only",
            BlockTree::Chroma => "Chroma only",
        },
    ));
    match record.visible {
        Some(visible) if visible == area => {}
        Some(visible) => facts.push(fact(
            "Visible part",
            format!("{} at {}", size(visible), place(visible)),
        )),
        None => facts.push(fact("Visible part", "None")),
    }
    if let Some(parent) = record.parent {
        facts.push(fact(
            "Inside",
            format!("{} at {}", size(parent.coded), place(parent.coded)),
        ));
    }
    facts.push(fact("Tile", record.id.tile.to_string()));
    (title, summary, facts)
}

fn picked(overlay: &Overlay) -> String {
    let (Some(record), Some(selected)) = (overlay.selected_record(), overlay.selected) else {
        return "Select a region in the picture or in the list.".to_owned();
    };
    let frame = selected.frame;
    let mut text = format!(
        "{} · {}\nCoded frame at byte {} · X{}/M{}/T{}\nCoded luma {}",
        label(record),
        identity(record),
        frame.coded_offset,
        frame.layers.extended,
        frame.layers.embedded,
        frame.layers.temporal,
        rect(geometry(record))
    );
    if let Some(visible) = record.visible.filter(|v| *v != geometry(record)) {
        let _ = write!(text, "\nVisible luma {}", rect(visible));
    }
    if let Some(parent) = record.parent {
        let _ = write!(text, "\nPartition parent {}", rect(parent.coded));
    }
    match &record.data {
        BlockData::Coding {
            prediction,
            segment,
            qindex,
            ..
        } => {
            let prediction = prediction.as_ref();
            let _ = write!(
                text,
                "\nDecoder qindex {qindex} before plane adjustments · Segment {segment}\n{}",
                prediction_text(prediction).replace('\n', " · ")
            );
            if overlay.mode == Mode::Tools {
                let state = tool_use(overlay, prediction)
                    .map_or("Unavailable", |used| if used { "Used" } else { "Unused" });
                let _ = write!(text, "\nSelected tool · {state}");
            }
        }
        BlockData::Transform { transform } => {
            let _ = write!(
                text,
                "\nNative {} {}",
                plane_label(transform.id.plane),
                rect(transform.id.coded)
            );
            append_transform_details(&mut text, overlay);
        }
        _ => {}
    }
    text
}

fn append_transform_details(text: &mut String, overlay: &Overlay) {
    let detail = overlay.selected_transform_details();
    if let Some(detail) = detail {
        let coefficients = if detail.has_coefficients {
            "Present"
        } else {
            "Zero"
        };
        let transform_type = if detail.has_coefficients {
            detail.plane_tx_type.as_deref().unwrap_or("Unavailable")
        } else {
            "Unused"
        };
        let segment = if detail.lossless {
            "Lossless segment"
        } else {
            "Lossy segment"
        };
        let _ = write!(
            text,
            "\nResolved PlaneTxType {transform_type} · Coefficients {coefficients} · {segment}"
        );
    } else if overlay.busy() {
        text.push_str("\nReading transform details…");
    } else {
        text.push_str("\nTransform details are unavailable.");
    }
}

fn outline(
    overlay: &Overlay,
    listing: &Listing,
    index: usize,
    selected: Option<usize>,
) -> Option<Outline> {
    let record = listing.map.records().get(index)?;
    let region = listing.viewport().project(sample_rect(geometry(record)))?;
    let transparent = Color::from_argb_u8(0, 0, 0, 0);
    let cyan = Color::from_argb_u8(230, 129, 243, 241);
    let lavender = Color::from_argb_u8(240, 184, 158, 255);
    let amber = Color::from_argb_u8(240, 255, 213, 119);
    let (line, tint, strong, label) = match (&record.data, overlay.mode) {
        (BlockData::Partition { .. }, Mode::Partitions) if record.parent.is_none() => {
            (amber, transparent, true, Badge::Text("SB"))
        }
        (BlockData::Partition { .. }, Mode::Partitions) => {
            (lavender, transparent, false, Badge::Text("P"))
        }
        (BlockData::Coding { .. }, Mode::Partitions) if record.parent.is_none() => {
            (amber, transparent, true, Badge::Text("SB/B"))
        }
        (BlockData::Coding { .. }, Mode::Partitions) => {
            (cyan, transparent, false, Badge::Text("B"))
        }
        (BlockData::Transform { transform }, Mode::Transforms) => (
            cyan,
            transparent,
            false,
            Badge::Text(plane_label(transform.id.plane)),
        ),
        (BlockData::Coding { qindex, .. }, Mode::Quantizer) => (
            cyan,
            Color::from_argb_u8(38, 18, 190, 221),
            false,
            Badge::Quantizer(*qindex),
        ),
        (BlockData::Coding { segment, .. }, Mode::Segment) => {
            let colors = [
                0x001c_bcdf,
                0x009b_74f3,
                0x00f2_c467,
                0x00ea_7676,
                0x0078_df98,
                0x007d_90f3,
                0x00f5_87cd,
                0x00ad_ce6c,
            ];
            let color = *colors.get(usize::from(*segment))?;
            (
                Color::from_argb_encoded(0xe000_0000 | color),
                Color::from_argb_encoded(0x3800_0000 | color),
                false,
                Badge::Segment(*segment),
            )
        }
        (BlockData::Coding { prediction, .. }, Mode::Tools) => {
            match tool_use(overlay, prediction.as_ref()) {
                Some(true) => (
                    amber,
                    Color::from_argb_u8(66, 246, 185, 54),
                    true,
                    Badge::Text("+"),
                ),
                Some(false) => (
                    cyan,
                    Color::from_argb_u8(29, 18, 190, 221),
                    false,
                    Badge::Text("−"),
                ),
                None => (
                    lavender,
                    Color::from_argb_u8(46, 154, 112, 223),
                    false,
                    Badge::Text("?"),
                ),
            }
        }
        _ => return None,
    };
    Some(Outline {
        x: i32::try_from(region.x).ok()?,
        y: i32::try_from(region.y).ok()?,
        width: i32::try_from(region.width).ok()?,
        height: i32::try_from(region.height).ok()?,
        line,
        tint,
        strong,
        label: Some(label),
        selected: Some(index) == selected,
    })
}

fn tool_use(overlay: &Overlay, prediction: Option<&BlockPrediction>) -> Option<bool> {
    use IntraPredictor::{ChromaFromLuma, Dip, Palette};
    let prediction = prediction?;
    if overlay.tool == 0 {
        return Some(matches!(prediction, BlockPrediction::IntraBlockCopy));
    }
    let plane = overlay.active_plane()?;
    if matches!(
        (plane, overlay.tool),
        (SamplePlane::Y, 3) | (SamplePlane::U | SamplePlane::V, 2)
    ) {
        return None;
    }
    let BlockPrediction::Intra { luma, chroma } = prediction else {
        return Some(false);
    };
    let predictor = match plane {
        SamplePlane::Y => luma.as_ref()?,
        SamplePlane::U | SamplePlane::V => chroma.as_ref()?,
    };
    Some(matches!(
        (overlay.tool, predictor),
        (1, Palette { .. }) | (2, Dip { .. }) | (3, ChromaFromLuma { .. })
    ))
}

const fn plane_label(plane: SamplePlane) -> &'static str {
    match plane {
        SamplePlane::Y => "Y",
        SamplePlane::U => "U",
        SamplePlane::V => "V",
    }
}

fn as_int(value: impl TryInto<i32>) -> i32 {
    value.try_into().unwrap_or(i32::MAX)
}

/// Sample coordinates are far below the exact integers of `f32`.
#[allow(clippy::cast_precision_loss)]
const fn as_float(value: i32) -> f32 {
    value as f32
}
