// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Present the verified range and its bounded match page.

use std::fmt::Write;

use slint::{ComponentHandle, SharedString};
use studio_domain::statistics::{
    BlockFilter, BlockHit, CapturePolicy, MAX_COST_PAGES, MAX_STATISTICS_FRAMES, Statistics,
    StatisticsEnd, Tool, ToolCounts,
};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, Input, InspectDetail, StatisticsInput};
use crate::present::number;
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
    ui.on_timeline(action(StatisticsInput::Timeline));
    ui.on_inspect(action(StatisticsInput::Inspect(InspectDetail::Summary)));
    ui.on_symbols(action(StatisticsInput::Inspect(InspectDetail::Entropy)));
    let select = send.clone();
    ui.on_select_hit(move |index| {
        if let Ok(index) = u64::try_from(index) {
            select(Input::Statistics(StatisticsInput::Select(index)));
        }
    });
    let configure = send.clone();
    ui.on_configure(move |tool, budget| {
        if let Some((tool, pages)) = settings(tool, budget) {
            configure(Input::Statistics(StatisticsInput::Configure(tool, pages)));
        }
    });
    ui.on_read(move |start, tool, budget| {
        let Some((tool, cost_pages)) = settings(tool, budget) else {
            return;
        };
        let Ok(first) = start.parse() else { return };
        send(Input::Statistics(StatisticsInput::Read(
            CapturePolicy {
                first,
                cost_pages,
                ..CapturePolicy::default()
            },
            BlockFilter {
                tool,
                ..BlockFilter::default()
            },
        )));
    });
}

fn settings(tool: i32, budget: i32) -> Option<(Option<Tool>, u32)> {
    let (_, tool) = *TOOLS.get(usize::try_from(tool).ok()?)?;
    let pages = *[0, 1, MAX_COST_PAGES].get(usize::try_from(budget).ok()?)?;
    Some((tool, pages))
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
    ui.set_can_run(view.key.is_some() && view.pending.is_none() && view.report.is_none());
    ui.set_can_cancel(view.running() && !view.stopping);

    let Some(key) = &view.key else {
        clear(&ui);
        ui.set_next(SharedString::new());
        ui.set_previous(SharedString::new());
        ui.set_status("Complete a verified frame timeline before you run a query.".into());
        return;
    };
    let policy = key.policy;
    let tool = key.filter.and_then(|f| f.tool);
    let (draft, pages) = view.draft.unwrap_or((tool, policy.cost_pages));
    let index = |choice| {
        TOOLS
            .iter()
            .position(|(_, t)| *t == choice)
            .unwrap_or_default()
    };
    ui.set_tool(i32::try_from(index(draft)).unwrap_or_default());
    ui.set_budget(match pages {
        0 => 0,
        1 => 1,
        _ => 2,
    });
    ui.set_first(policy.first.to_string().into());
    let size = u64::from(MAX_STATISTICS_FRAMES);
    ui.set_previous(if policy.first == 0 {
        SharedString::new()
    } else {
        policy.first.saturating_sub(size).to_string().into()
    });
    let next = view.report.as_ref().map_or_else(
        || policy.first.saturating_add(size),
        |report| {
            report
                .frames
                .last()
                .map_or(policy.first, |frame| frame.ordinal.saturating_add(1))
        },
    );
    ui.set_next(if next > policy.first && next < view.coded {
        next.to_string().into()
    } else {
        SharedString::new()
    });
    let Some(report) = view.report.as_deref() else {
        clear(&ui);
        ui.set_status(if view.notice.is_empty() {
            format!("{} coded frames · {}. Run a query for up to {size} frames. The filter selects matches only.", view.coded, selection_name(key.selection)).into()
        } else { view.notice.as_str().into() });
        return;
    };
    let end = match report.end {
        StatisticsEnd::EndOfStream => "end of stream",
        StatisticsEnd::FrameLimit => "frame limit",
        StatisticsEnd::CaptureStopped => "capture stopped",
        StatisticsEnd::Cancelled => "cancelled",
    };
    ui.set_status(
        format!(
            "{} · from coded frame {} · {} of {} frames · {:?} ({end}) · {}. {}",
            selection_name(key.selection),
            number(policy.first),
            report.frames.len(),
            report.coded,
            report.coverage(),
            TOOLS[index(tool)].0,
            view.notice
        )
        .into(),
    );
    let b = report.bytes;
    ui.set_bytes(format!("{} total = {} wrapper + {} length prefixes + {} OBU headers + {} payloads + {} unclassified. Of {} OBU bytes, {} assigned and {} unassigned.", b.timeline.file, b.wrapper, b.prefixes, b.headers, b.payloads, b.timeline.unclassified, b.timeline.obu, b.timeline.assigned_obu, b.timeline.unassigned_obu).into());
    ui.set_usage(usage(report).into());
    ui.set_costs(costs(report).into());
    matches_and_export(&ui, view, report);
}

fn matches_and_export(
    ui: &StatisticsUi<'_>,
    view: &crate::analysis::statistics::View,
    report: &Statistics,
) {
    let key = &report.key;
    let hits = report.hits.unwrap_or_default();
    ui.set_matches(format!("{} of {} examined · {} unknown · {} retained · {:?} index. Only this page is in the export.", hits.matched, hits.examined, hits.unknown, hits.retained, report.hit_coverage()).into());
    ui.set_retained(i32::try_from(hits.retained).unwrap_or_default());
    ui.set_selected(i32::try_from(view.selected).unwrap_or_default());
    ui.set_picture(view.hit().is_some_and(|h| h.output.is_some()));
    ui.set_frame(
        view.hit()
            .map_or_else(String::new, |hit| {
                format!("Hit {} · {}", view.selected, detail(hit))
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
                    label: format!("Hit {index}").into(),
                    detail: detail(*hit).into(),
                }
            })
        })
        .collect();
    if let Some(rows) = super::refill(&ui.get_hits(), rows) {
        ui.set_hits(rows);
    }
    if view.pending.is_some() {
        ui.set_report(SharedString::new());
        ui.set_snapshot_id(SharedString::new());
        return;
    }
    let id = format!(
        "{}-{}-{}-{}",
        key.document,
        key.scan,
        view.job.unwrap_or_default(),
        view.selected
    );
    if ui.get_snapshot_id() != id {
        ui.set_export_status(SharedString::new());
        ui.set_snapshot_id(id.into());
        if let Ok(json) = serde_json::to_string(&report.export(view.page.as_deref(), view.selected))
        {
            ui.set_report(json.into());
        } else {
            ui.set_report(SharedString::new());
            ui.set_export_status("Cannot prepare the statistics report.".into());
        }
    }
}

fn clear(ui: &StatisticsUi<'_>) {
    ui.set_report(SharedString::new());
    ui.set_snapshot_id(SharedString::new());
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
    for frame in &report.frames {
        if frame.coverage != studio_domain::blocks::BlockCoverage::Complete {
            let _ = write!(
                usage,
                "\nCoded {} · {:?} · {} leaves captured",
                number(frame.ordinal),
                frame.coverage,
                frame.blocks
            );
        }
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
    if report.key.policy.cost_pages == 0 {
        return "Not requested. Select a cost page limit to replay entropy operations.".into();
    }
    let priced: u64 = report.frames.iter().map(|f| u64::from(f.cost.priced)).sum();
    let observed: u64 = report
        .frames
        .iter()
        .map(|f| u64::from(f.cost.observed))
        .sum();
    let total: u128 = report
        .frames
        .iter()
        .map(|f| u128::from(f.cost.microbits))
        .sum();
    let value = if priced > 0 {
        format!("{total} microbits")
    } else {
        "No priced operations".into()
    };
    format!(
        "{:?} · {value} · {priced} of {observed} operations priced · {} pages. No block allocation for shared syntax, padding or termination.",
        report.cost_coverage(),
        report.pages
    )
}
