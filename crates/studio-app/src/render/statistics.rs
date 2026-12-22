// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Present the verified range and its match page. The texts of a report are
//! made once, because it can hold every frame of a long stream.

use std::fmt::Write;

use slint::{ComponentHandle, SharedString};
use studio_domain::statistics::{BlockHit, Cost, Statistics, StatisticsEnd, Tool, ToolCounts};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, FrameRange, Input, InspectDetail, StatisticsInput};
use crate::present::{count, number};
use crate::ui::{AppWindow, HitRow, StatisticsUi};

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

/// Cost pages by the index of the choice. A page holds the symbols of a block.
const COSTS: [Option<u64>; 3] = [Some(0), Some(1), None];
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
    ui.on_toggle(action(StatisticsInput::Toggle));
    ui.on_cancel(action(StatisticsInput::Cancel));
    ui.on_resume(action(StatisticsInput::Continue));
    ui.on_timeline(action(StatisticsInput::Timeline));
    ui.on_inspect(action(StatisticsInput::Inspect(InspectDetail::Summary)));
    ui.on_symbols(action(StatisticsInput::Inspect(InspectDetail::Entropy)));
    let select = send.clone();
    ui.on_select_hit(move |index| {
        if let Ok(index) = u64::try_from(index) {
            select(Input::Statistics(StatisticsInput::Select(index)));
        }
    });
    ui.on_configure(move |tool, costs, frames| {
        if let (Some((_, tool)), Some(&costs), Some(&frames)) = (
            choice(&TOOLS, tool),
            choice(&COSTS, costs),
            choice(&FRAMES, frames),
        ) {
            send(Input::Statistics(StatisticsInput::Configure(
                *tool, costs, frames,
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
    ui.set_shown(view.is_some_and(|view| view.visible));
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
        ui.set_status("Complete a verified frame timeline before you run a query.".into());
        return;
    };
    let tool = key.filter.and_then(|f| f.tool);
    let (draft, costs) = view.draft.unwrap_or((tool, key.policy.cost_pages));
    ui.set_tool(position(&TOOLS.map(|(_, tool)| tool), &draft));
    ui.set_costs_choice(position(&COSTS, &costs));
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
    let key = &report.key;
    let tool = key.filter.and_then(|f| f.tool);
    let frames = format!(
        "{} of {} coded frames",
        count(report.frames.len() as u64),
        count(report.coded)
    );
    let end = match &report.end {
        _ if running => format!("Shows the first {frames}."),
        StatisticsEnd::EndOfStream if key.policy.first == 0 => format!("Read {frames}."),
        StatisticsEnd::EndOfStream | StatisticsEnd::EndOfRange => {
            let first = number(key.policy.first);
            format!("Read {frames}, from coded frame {first}.")
        }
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
    let name = TOOLS
        .iter()
        .find(|(_, choice)| *choice == tool)
        .map_or("", |(name, _)| name);
    ui.set_result(
        format!(
            "{end} {} · {:?} · {name}.",
            selection_name(key.selection),
            report.coverage(),
        )
        .into(),
    );
    let b = report.bytes;
    ui.set_bytes(format!("{} total = {} wrapper + {} length prefixes + {} OBU headers + {} payloads + {} unclassified. Of {} OBU bytes, {} assigned and {} unassigned.", b.timeline.file, b.wrapper, b.prefixes, b.headers, b.payloads, b.timeline.unclassified, b.timeline.obu, b.timeline.assigned_obu, b.timeline.unassigned_obu).into());
    ui.set_usage(usage(report).into());
    ui.set_costs(costs(report).into());
    ui.set_matches(matches_line(report).into());
    let retained = report.hits.unwrap_or_default().retained;
    ui.set_retained(i32::try_from(retained).unwrap_or(i32::MAX));
}

pub(crate) fn matches_line(report: &Statistics) -> String {
    let hits = report.hits.unwrap_or_default();
    let mut matches = format!(
        "{} of {} examined · {} unknown · {:?} index. Only this page is in the export.",
        hits.matched,
        hits.examined,
        hits.unknown,
        report.hit_coverage()
    );
    if hits.retained < hits.matched {
        let _ = write!(
            matches,
            " The list stops at {} matches to limit memory. Choose one coding tool, or select a later frame and read from it, to list the rest.",
            count(hits.retained)
        );
    }
    matches
}

fn matches(ui: &StatisticsUi<'_>, view: &crate::analysis::statistics::View) {
    ui.set_selected(i32::try_from(view.selected).unwrap_or_default());
    ui.set_picture(view.hit().is_some_and(|h| h.output.is_some()));
    ui.set_frame(
        view.hit()
            .map_or_else(String::new, |hit| {
                format!("Hit {} · {}", number(view.selected), detail(hit))
            })
            .into(),
    );
    let rows = view
        .page
        .iter()
        .flat_map(|page| {
            page.hits.iter().enumerate().map(|(i, hit)| {
                let index = page.first + i as u64;
                HitRow {
                    index: i32::try_from(index).unwrap_or_default(),
                    label: format!("Hit {}", number(index)).into(),
                    detail: detail(*hit).into(),
                }
            })
        })
        .collect();
    if let Some(rows) = super::refill(&ui.get_hits(), rows) {
        ui.set_hits(rows);
    }
    ui.set_can_save(view.pending.is_none());
}

fn clear(ui: &StatisticsUi<'_>) {
    ui.set_can_save(false);
    ui.set_can_resume(false);
    ui.set_report_id(SharedString::new());
    ui.set_result(SharedString::new());
    ui.set_bytes(SharedString::new());
    ui.set_usage(SharedString::new());
    ui.set_costs(SharedString::new());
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
    let estimate = hit.block_microbits.map_or_else(
        || "no complete estimate".into(),
        |value| format!("{value} microbits estimated"),
    );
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

fn usage(report: &Statistics) -> String {
    let lines: Vec<_> = [
        ("Shared", report.shared),
        ("Luma", report.luma),
        ("Chroma", report.chroma),
    ]
    .into_iter()
    .filter(|(_, t)| t.blocks != 0)
    .map(|(name, counts)| tree(name, counts))
    .collect();
    let mut usage = if lines.is_empty() {
        "No coding leaves captured.".into()
    } else {
        lines.join("\n")
    };
    let mut partial = report
        .frames
        .iter()
        .filter(|frame| frame.coverage != studio_domain::blocks::BlockCoverage::Complete);
    for frame in partial.by_ref().take(NAMED_FRAMES) {
        let _ = write!(
            usage,
            "\nCoded {} · {:?} · {} leaves captured",
            number(frame.ordinal),
            frame.coverage,
            frame.blocks
        );
    }
    let more = partial.count();
    if more > 0 {
        let _ = write!(
            usage,
            "\n{} more frames are not complete. The JSON file names each one.",
            count(more as u64)
        );
    }
    let next = report
        .frames
        .last()
        .map_or(report.key.policy.first, |frame| {
            frame.ordinal.saturating_add(1)
        });
    if report.key.policy.stride > 1 {
        let _ = write!(
            usage,
            "\nSample interval {} coded frames.",
            report.key.policy.stride
        );
    }
    if next < report.coded {
        let _ = write!(
            usage,
            "\nCoded {}–{} outside this capture.",
            number(next),
            report.coded
        );
    }
    usage
}

fn tree(name: &str, t: ToolCounts) -> String {
    let mut line = format!(
        "{name} tree · {} blocks · {} intra · {} inter · {} intra copy",
        t.blocks, t.intra, t.inter, t.intra_copy
    );
    if t.chroma_predictors > 0 {
        let _ = write!(
            line,
            " · CfL {}/{} chroma predictors",
            t.cfl, t.chroma_predictors
        );
    }
    if t.inter > 0 {
        let _ = write!(
            line,
            "\nInter blocks ({}) · BAWP {} · adaptive MVD {} · skip mode {}",
            t.inter, t.bawp, t.adaptive_mvd, t.skip_mode
        );
    }
    line
}

fn costs(report: &Statistics) -> String {
    if !report.key.policy.reads_costs() {
        return "Not requested. Choose Block costs to replay entropy operations.".into();
    }
    let c = &report.costs;
    let groups = [c.y, c.u, c.v, c.shared_uv, c.block];
    let sum = |value: fn(&Cost) -> u64| groups.iter().map(value).sum::<u64>();
    let (observed, priced, total) = (
        sum(|cost| cost.observed),
        sum(|cost| cost.priced),
        sum(|cost| cost.microbits),
    );
    let value = if priced > 0 {
        format!("{total} microbits")
    } else {
        "No priced operations".into()
    };
    format!(
        "{:?} · {value} · {priced} of {observed} operations priced · {} block costs. No block allocation for shared syntax, padding or termination.",
        report.cost_coverage(),
        report.pages
    )
}
