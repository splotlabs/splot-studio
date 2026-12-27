// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Present the verified range and its match page. The texts of a report are
//! made once, because it can hold every frame of a long stream.

use std::fmt::Write;

use slint::{ComponentHandle, SharedString};
use studio_domain::blocks::BlockTree;
use studio_domain::statistics::{BlockHit, Cost, Statistics, StatisticsEnd, Tool, ToolCounts};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, FrameRange, Input, InspectDetail, StatisticsInput};
use crate::present::{count, number};
use crate::render::entropy::about_bits;
use crate::render::timeline::fact;
use studio_ui::{AppWindow, Fact, HitRow, StatisticsGroup, StatisticsUi};

const TOOLS: [(&str, Option<Tool>); 8] = [
    ("All blocks", None),
    ("Intra", Some(Tool::Intra)),
    ("Inter", Some(Tool::Inter)),
    ("Intra copy", Some(Tool::IntraCopy)),
    ("CfL", Some(Tool::Cfl)),
    ("BAWP", Some(Tool::Bawp)),
    ("Adaptive MVD", Some(Tool::AdaptiveMvd)),
    ("Skip mode", Some(Tool::SkipMode)),
];

const FRAMES: [FrameRange; 3] = [
    FrameRange::All,
    FrameRange::FromSelected,
    FrameRange::Selected,
];
/// Incomplete frames that the summary names. The JSON file has them all.
const NAMED_FRAMES: usize = 8;

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let ui = window.global::<StatisticsUi>();
    ui.set_tools(super::model(
        TOOLS
            .iter()
            .map(|(name, _)| SharedString::from(*name))
            .collect(),
    ));
    let action = |input| {
        let send = send.clone();
        move || send(Input::Statistics(input))
    };
    ui.on_cancel(action(StatisticsInput::Cancel));
    ui.on_resume(action(StatisticsInput::Continue));
    ui.on_timeline(action(StatisticsInput::Timeline));
    ui.on_inspect(action(StatisticsInput::Inspect(InspectDetail::Summary)));
    ui.on_symbols(action(StatisticsInput::Inspect(InspectDetail::Entropy)));
    let view = send.clone();
    ui.on_view(move |first, rows| {
        if let (Ok(first), Ok(rows)) = (u64::try_from(first), u32::try_from(rows)) {
            view(Input::Statistics(StatisticsInput::View { first, rows }));
        }
    });
    let select = send.clone();
    ui.on_select_hit(move |index| {
        if let Ok(index) = u64::try_from(index) {
            select(Input::Statistics(StatisticsInput::Select(index)));
        }
    });
    ui.on_configure(move |tool, costs, frames| {
        if let (Some((_, tool)), Some(&frames)) = (choice(&TOOLS, tool), choice(&FRAMES, frames)) {
            send(Input::Statistics(StatisticsInput::Configure(
                *tool,
                costs == 1,
                frames,
            )));
        }
    });
}

fn choice<T>(choices: &[T], index: i32) -> Option<&T> {
    choices.get(usize::try_from(index).ok()?)
}

fn position<T: PartialEq>(choices: &[T], value: &T) -> i32 {
    choices
        .iter()
        .position(|choice| choice == value)
        .and_then(|at| i32::try_from(at).ok())
        .unwrap_or_default()
}

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let ui = window.global::<StatisticsUi>();
    let view = analysis.shown().map(|doc| &doc.timeline().statistics);
    let Some(view) = view.filter(|view| view.visible) else {
        clear(&ui);
        return;
    };
    ui.set_busy(view.pending.is_some());
    ui.set_can_cancel(view.running() && !view.stopping);
    ui.set_progress(view.fraction());

    let Some(key) = &view.key else {
        clear(&ui);
        ui.set_can_run(false);
        ui.set_status(
            "Coding tools need all frames of a verified source. Read them in Frames first.".into(),
        );
        return;
    };
    let tool = key.filter.and_then(|f| f.tool);
    let (draft, costs) = view.draft.unwrap_or((tool, key.policy.costs));
    ui.set_tool(position(&TOOLS.map(|(_, tool)| tool), &draft));
    ui.set_costs_choice(costs.into());
    ui.set_frames_choice(position(&FRAMES, &view.frames));
    ui.set_status(view.notice.as_str().into());
    let Some(report) = view.report.as_deref() else {
        clear(&ui);
        ui.set_can_run(view.pending.is_none());
        return;
    };
    let resumable = report.resumes_at().is_some();
    ui.set_can_resume(view.pending.is_none() && resumable);
    ui.set_can_run(view.pending.is_none() && (resumable || view.frames != FrameRange::All));
    let id = format!(
        "{}-{}-{}-{}",
        key.document,
        key.scan,
        view.job.unwrap_or_default(),
        view.running()
    );
    if ui.get_report_id() != id {
        ui.set_report_id(id.into());
        ui.set_export_status(SharedString::new());
        describe(&ui, report, view.running());
    }
    matches(&ui, view);
}

/// Sets the texts that need each frame of the report.
fn describe(ui: &StatisticsUi<'_>, report: &Statistics, running: bool) {
    let frames = format!(
        "{} of {} coded frames",
        count(report.frames.len() as u64),
        count(report.coded)
    );
    let end = match &report.end {
        _ if running => format!("Shows the first {frames}."),
        StatisticsEnd::EndOfStream | StatisticsEnd::EndOfRange => String::new(),
        StatisticsEnd::Cancelled => {
            format!("Stopped after {frames}. Select Continue to read the rest.")
        }
        StatisticsEnd::CaptureStopped => {
            format!("The decoder stopped after {frames}. Select Continue to try the rest again.")
        }
        StatisticsEnd::Failed { message } => format!(
            "The read failed after {frames}. {message} Select Continue to try the rest again."
        ),
    };
    ui.set_result(end.into());
    ui.set_groups(super::model(groups(report)));
    ui.set_matches(matches_line(report).into());
    let retained = report.hits.unwrap_or_default().retained;
    ui.set_retained(i32::try_from(retained).unwrap_or(i32::MAX));
}

/// How many blocks match, and what the list leaves out.
pub(crate) fn matches_line(report: &Statistics) -> String {
    let hits = report.hits.unwrap_or_default();
    let mut matches = format!("{} of {} blocks", count(hits.matched), count(hits.examined));
    if hits.unknown > 0 {
        let _ = write!(matches, " · {} not known", count(hits.unknown));
    }
    if hits.retained < hits.matched {
        let _ = write!(
            matches,
            " · The list stops at {} matches to limit memory. Choose one coding tool, or select a later frame and read from it, to list the rest.",
            count(hits.retained)
        );
    }
    matches
}

fn matches(ui: &StatisticsUi<'_>, view: &crate::analysis::statistics::View) {
    ui.set_selected(i32::try_from(view.selected).unwrap_or_default());
    let hit = view.hit();
    ui.set_picture(hit.is_some_and(|hit| hit.output.is_some()));
    ui.set_frame(
        hit.map_or_else(String::new, |hit| {
            format!("Match {} · {}", number(view.selected), detail(hit))
        })
        .into(),
    );
    // The page of the selected match is there before the rows in view are.
    let page = view.list.page.as_ref().or(view.page.as_ref());
    ui.set_hits_first(page.map_or(0, |page| i32::try_from(page.first).unwrap_or(i32::MAX)));
    let rows = page.map_or_else(Vec::new, |page| {
        (page.first..)
            .zip(&page.hits)
            .map(|(index, hit)| row(index, *hit))
            .collect()
    });
    if let Some(rows) = super::refill(&ui.get_hits(), rows) {
        ui.set_hits(rows);
    }
    ui.set_can_save(view.pending.is_none());
}

fn row(index: u64, hit: BlockHit) -> HitRow {
    let rect = hit.id.coded;
    HitRow {
        number: count(number(index)).into(),
        frame: count(number(hit.ordinal)).into(),
        output: hit
            .output
            .map_or_else(|| "—".into(), |output| count(number(output)).into()),
        size: format!("{} × {}", rect.width, rect.height).into(),
        position: format!("{}, {}", rect.x, rect.y).into(),
        planes: match hit.id.tree {
            BlockTree::Shared => "All",
            BlockTree::Luma => "Luma",
            BlockTree::Chroma => "Chroma",
        }
        .into(),
        quantizer: slint::format!("{}", hit.qindex),
        cost: hit
            .block_microbits
            .map_or_else(|| "—".into(), |cost| about_bits(cost).into()),
        detail: detail(hit).into(),
    }
}

fn clear(ui: &StatisticsUi<'_>) {
    ui.set_can_save(false);
    ui.set_can_resume(false);
    ui.set_report_id(SharedString::new());
    ui.set_result(SharedString::new());
    if let Some(empty) = super::refill(&ui.get_groups(), Vec::new()) {
        ui.set_groups(empty);
    }
    ui.set_matches(SharedString::new());
    ui.set_frame(SharedString::new());
    ui.set_retained(0);
    ui.set_picture(false);
    if let Some(empty) = super::refill(&ui.get_hits(), Vec::new()) {
        ui.set_hits(empty);
    }
}

fn detail(hit: BlockHit) -> String {
    let rect = hit.id.coded;
    let output = hit.output.map_or_else(
        || "no displayed output".into(),
        |index| format!("output {}", number(index)),
    );
    let estimate = hit
        .block_microbits
        .map_or_else(|| "no complete estimate".into(), about_bits);
    format!(
        "Coded {} · {output} · byte {} · {:?} {}×{} at {}, {} · Q {} · {estimate}",
        number(hit.ordinal),
        hit.frame.coded_offset,
        hit.id.tree,
        rect.width,
        rect.height,
        rect.x,
        rect.y,
        hit.qindex
    )
}

fn group(title: &str, note: &str, facts: Vec<Fact>) -> StatisticsGroup {
    StatisticsGroup {
        title: title.into(),
        note: note.into(),
        facts: super::model(facts),
    }
}

fn bytes(value: u64) -> String {
    format!("{} B", count(value))
}

/// The report as short groups of labels and values.
fn groups(report: &Statistics) -> Vec<StatisticsGroup> {
    let mut groups = vec![group("Frames", "", scope(report))];
    for (title, counts) in [
        ("Blocks for luma and chroma", report.shared),
        ("Blocks for luma only", report.luma),
        ("Blocks for chroma only", report.chroma),
    ] {
        if counts.blocks != 0 {
            groups.push(group(title, "", tools(counts)));
        }
    }
    if report.key.policy.costs {
        groups.push(group(
            "Estimated block costs",
            "Shared syntax, padding and termination belong to no block.",
            costs(report),
        ));
    }
    let b = report.bytes;
    groups.push(group(
        "File bytes",
        "",
        vec![
            fact("File", bytes(b.timeline.file)),
            fact("Container", bytes(b.wrapper)),
            fact("Length prefixes", bytes(b.prefixes)),
            fact("OBU headers", bytes(b.headers)),
            fact("OBU payloads", bytes(b.payloads)),
            fact("Not identified", bytes(b.timeline.unclassified)),
            fact("OBUs of frames", bytes(b.timeline.assigned_obu)),
            fact("Other OBUs", bytes(b.timeline.unassigned_obu)),
        ],
    ));
    groups
}

/// What the capture read, and each frame that is not complete.
fn scope(report: &Statistics) -> Vec<Fact> {
    let key = &report.key;
    let mut facts = vec![
        fact(
            "Read",
            format!(
                "{} of {}",
                count(report.frames.len() as u64),
                count(report.coded)
            ),
        ),
        fact("Coverage", format!("{:?}", report.coverage())),
        fact("Operating point", selection_name(key.selection)),
    ];
    if key.policy.stride > 1 {
        facts.push(fact(
            "Interval",
            format!("One of {} frames", count(key.policy.stride.into())),
        ));
    }
    let next = report
        .frames
        .last()
        .map_or(key.policy.first, |frame| frame.ordinal.saturating_add(1));
    let left: Vec<_> = [(1, key.policy.first), (number(next), report.coded)]
        .into_iter()
        .filter(|(first, last)| first <= last)
        .map(|(first, last)| {
            if first == last {
                count(first)
            } else {
                format!("{}–{}", count(first), count(last))
            }
        })
        .collect();
    if !left.is_empty() {
        facts.push(fact("Not read", left.join(", ")));
    }
    let mut partial = report
        .frames
        .iter()
        .filter(|frame| frame.coverage != studio_domain::blocks::BlockCoverage::Complete);
    for frame in partial.by_ref().take(NAMED_FRAMES) {
        facts.push(fact(
            &format!("Frame {}", count(number(frame.ordinal))),
            format!("{:?}, {} blocks", frame.coverage, count(frame.blocks)),
        ));
    }
    let more = partial.count();
    if more > 0 {
        facts.push(fact(
            "More",
            format!(
                "{} frames are not complete. The JSON file names each one.",
                count(more as u64)
            ),
        ));
    }
    facts
}

fn tools(t: ToolCounts) -> Vec<Fact> {
    let mut facts = vec![
        fact("Blocks", count(t.blocks)),
        fact("Intra", count(t.intra)),
        fact("Inter", count(t.inter)),
        fact("Intra copy", count(t.intra_copy)),
    ];
    if t.chroma_predictors > 0 {
        facts.push(fact(
            "CfL",
            format!(
                "{} of {} chroma predictions",
                count(t.cfl),
                count(t.chroma_predictors)
            ),
        ));
    }
    if t.inter > 0 {
        for (label, value) in [
            ("BAWP", t.bawp),
            ("Adaptive MVD", t.adaptive_mvd),
            ("Skip mode", t.skip_mode),
        ] {
            facts.push(fact(
                label,
                format!("{} of {} inter blocks", count(value), count(t.inter)),
            ));
        }
    }
    facts
}

fn costs(report: &Statistics) -> Vec<Fact> {
    let Cost {
        observed,
        priced,
        microbits,
        ..
    } = report.costs.total();
    let value = if priced > 0 {
        about_bits(microbits)
    } else {
        "—".into()
    };
    vec![
        fact("All blocks", value),
        fact(
            "Operations",
            format!("{} of {} have a cost", count(priced), count(observed)),
        ),
        fact("Coverage", format!("{:?}", report.cost_coverage())),
    ]
}
