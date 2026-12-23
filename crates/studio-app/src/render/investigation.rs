// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the investigation into the window's `Investigation` global, as
//! display strings.

use slint::ComponentHandle;

use super::{model, page, refill};
use crate::investigation::Source;
use crate::investigation::offline::Report;
use crate::investigation::{CanvasPair, Target, document_of, mismatch_location, trace_of};
use crate::present::analysis::offset;
use crate::session::{Session, int};
use studio_ui::{AppWindow, BookmarkRow, Investigation, ResultSourceRow};

/// Pushes the notes, one page of the bookmarks and the status of the last action.
///
/// A bookmark is usable only while an open document holds its file. That
/// changes with the Analyze documents, so draw this after they change too.
///
/// Public so UI tests can show a state.
pub fn render_investigation(window: &AppWindow, session: &Session) {
    let investigation = session.investigation();
    let record = investigation.record();
    let global = window.global::<Investigation>();
    global.set_has_pair(record.trace_pair.is_some());
    render_result(&global, session);
    render_offline(&global, session);
    global.set_label(
        match record.bookmarks.len() {
            0 => "Investigation".to_owned(),
            n => format!("Investigation \u{b7} {n}"),
        }
        .into(),
    );
    // Setting the text again would move the caret of the editor.
    if global.get_notes() != record.notes.as_str() {
        global.set_notes(record.notes.as_str().into());
    }
    render_bookmarks(&global, session, None);
    let refusal = session.bookmark_refusal();
    global.set_can_bookmark(refusal.is_none());
    global.set_bookmark_hint(refusal.unwrap_or_default().into());
    let (status, problem) = investigation.status().unwrap_or_default();
    global.set_status(status.into());
    global.set_status_problem(problem);
}

/// Shows the page of the bookmark at `at`.
pub(crate) fn show_bookmark(window: &AppWindow, session: &Session, at: usize) {
    render_bookmarks(&window.global::<Investigation>(), session, Some(at));
}

/// Pushes the page of the bookmark at `at`, or else the page that the window shows.
fn render_bookmarks(global: &Investigation<'_>, session: &Session, at: Option<usize>) {
    let investigation = session.investigation();
    let record = investigation.record();
    let total = record.bookmarks.len();
    let count = int(total);
    let before = global.get_bookmark_count();
    let opened = global.get_generation() != investigation.generation();
    let at = match at {
        Some(at) => at,
        None if opened => 0,
        // A new bookmark shows its page.
        None if before > 0 && count > before => total - 1,
        None => usize::try_from(global.get_bookmark_first()).unwrap_or(0),
    };
    let page = page(at, total);
    let rows = record.bookmarks[page.clone()]
        .iter()
        .map(|mark| {
            let (title, usable, state) = match &mark.target {
                Target::Stream {
                    name,
                    offset: byte,
                    element,
                    output,
                    ..
                } => {
                    let output =
                        output.map_or_else(String::new, |n| format!(" \u{b7} output {}", crate::present::number(n)));
                    let usable = document_of(session.analysis(), &mark.target).is_some();
                    (
                        format!("{name} \u{b7} {element} \u{b7} byte {}{output}", offset(*byte)),
                        usable,
                        if usable {
                            "Verified. A stream with this content is open."
                        } else {
                            "Not verified. No open stream has this content. Open the stream in Analyze."
                        },
                    )
                }
                Target::Canvases { pair, .. } => (pair.label(), true, canvas_state(session, pair)),
                Target::Mismatch { name, result } => {
                    // The saved locator is evidence only after a new scan
                    // confirms it, as in the report.
                    let usable = session.first_difference() == Some(result.as_ref());
                    let mut title = format!("{name} \u{b7} first difference");
                    if usable {
                        title = format!("{title} \u{b7} {}", mismatch_location(result));
                    }
                    (
                        title,
                        usable,
                        if usable {
                            "Verified. The current scan confirms this bookmark."
                        } else {
                            "Open the comparison for this bookmark and run Find First Difference."
                        },
                    )
                }
                Target::Decision { name, element, .. } => {
                    let usable = trace_of(session.decisions(), &mark.target);
                    (
                        format!("{name} \u{b7} encoder decision \u{b7} {element}"),
                        usable,
                        if usable {
                            "Verified. The attached decision trace is of this output and this capture request."
                        } else {
                            "Not verified. No attached decision trace is of this output and capture request. Use Verify Trace on its converted file."
                        },
                    )
                }
            };
            BookmarkRow {
                title: title.into(),
                state: state.into(),
                note: mark.note.as_str().into(),
                workspace: match mark.target {
                    Target::Mismatch { .. } | Target::Canvases { .. } => "Compare",
                    Target::Stream { .. } | Target::Decision { .. } => "Analyze",
                }
                .into(),
                usable,
            }
        })
        .collect();
    // A note field that the user edited does not follow its row, so other bookmarks need new rows.
    let moved = opened || count != before || int(page.start) != global.get_bookmark_first();
    global.set_generation(investigation.generation());
    global.set_bookmark_first(int(page.start));
    global.set_bookmark_after(int(total - page.end));
    let rows = if moved {
        Some(model(rows))
    } else {
        refill(&global.get_bookmarks(), rows)
    };
    if let Some(rows) = rows {
        global.set_bookmarks(rows);
    }
}

fn canvas_state(session: &Session, pair: &CanvasPair) -> &'static str {
    if session
        .canvas_result()
        .is_some_and(|(current, _)| current == pair)
    {
        "Verified in Compare. Open to check both sources again."
    } else {
        "Open to verify both canvases and compare the sample."
    }
}

fn render_result(global: &Investigation<'_>, session: &Session) {
    if let Some(result) = session.investigation().result() {
        let matches = session.investigation_build_matches();
        let trust = if matches && result.sources_match() {
            "The report lists this Studio build. The SHA-256 values matched at relink. The report's origin is unverified."
        } else if matches {
            "The report lists this Studio build. Its origin is unverified. Relink the sources to check their SHA-256 values."
        } else {
            "Studio could not match the build listed in the report. The report's origin is unverified."
        };
        global.set_result_verdict(result.verdict().into());
        let opened = global.get_result_summary() != result.summary();
        global.set_result_summary(result.summary().into());
        global.set_result_policy(result.policy_details().into());
        global.set_result_build(result.build_identity().into());
        global.set_result_trust(trust.into());
        global.set_result_notes(result.report_notes().into());
        if let Some(record) = result.detail() {
            global.set_result_record(record.heading.into());
            global.set_result_detail(record.description.into());
            global.set_result_position(record.position.into());
        } else {
            clear_record(global);
        }
        global.set_result_previous(result.can_step(false));
        global.set_result_next(result.can_step(true));
        let first = if opened {
            0
        } else {
            global.get_result_source_first()
        };
        render_result_sources(global, result.sources(), first);
    } else {
        global.set_result_verdict("".into());
        global.set_result_summary("".into());
        global.set_result_policy("".into());
        global.set_result_build("".into());
        clear_record(global);
        global.set_result_trust("".into());
        global.set_result_notes("".into());
        render_result_sources(global, &[], 0);
        global.set_result_next(false);
        global.set_result_previous(false);
    }
}

/// Shows the page of the result sources that has the source at `at`.
pub(crate) fn show_result_source(window: &AppWindow, session: &Session, at: i32) {
    if let Some(result) = session.investigation().result() {
        render_result_sources(&window.global::<Investigation>(), result.sources(), at);
    }
}

fn render_result_sources(global: &Investigation<'_>, sources: &[Source], at: i32) {
    let page = page(usize::try_from(at).unwrap_or(0), sources.len());
    global.set_result_source_first(int(page.start));
    global.set_result_source_after(int(sources.len() - page.end));
    let rows = sources[page]
        .iter()
        .map(|source| ResultSourceRow {
            label: source.label.as_str().into(),
            identity: source.identity().into(),
            state: source.state().into(),
            can_relink: source.whole_digest().is_some(),
        })
        .collect();
    if let Some(model) = refill(&global.get_result_sources(), rows) {
        global.set_result_sources(model);
    }
}

fn clear_record(global: &Investigation<'_>) {
    global.set_result_record("".into());
    global.set_result_detail("".into());
    global.set_result_position("".into());
}

/// Shows the page of the report preview that has `line`.
pub(crate) fn show_report_line(window: &AppWindow, session: &Session, line: i32) {
    let preview = session.investigation().report_preview();
    render_report_text(&window.global::<Investigation>(), preview, line);
}

fn render_report_text(global: &Investigation<'_>, preview: Option<&Report>, line: i32) {
    let line = usize::try_from(line).unwrap_or(0);
    let (text, shown) = preview.map_or(("", 0..0), |report| report.page(line));
    global.set_preview_after(int(preview.map_or(0, Report::lines) - shown.end));
    global.set_preview_first(int(shown.start));
    global.set_preview_shown(int(shown.len()));
    if global.get_preview_text() != text {
        global.set_preview_text(text.into());
    }
}

fn render_offline(global: &Investigation<'_>, session: &Session) {
    let investigation = session.investigation();
    let preview = investigation.report_preview();
    render_report_text(global, preview, global.get_preview_first());
    global.set_html_fits(preview.is_some_and(|r| r.html_fits));
    global.set_crop_fits(preview.is_some_and(|r| r.crop_fits));
    let crop = preview.and_then(|report| report.crop.as_ref());
    let caption = crop.map_or("", |crop| crop.caption.as_str());
    if global.get_crop_caption() != caption {
        global.set_crop_caption(caption.into());
        global.set_crop_picture(crop.map_or_else(slint::Image::default, |crop| {
            slint::Image::from_rgb8(
                slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(
                    &crop.rgb,
                    crop.width,
                    crop.height,
                ),
            )
        }));
    }
    let opened = investigation.offline.as_deref();
    let target = session.report_document();
    let can_replay = target.is_ok_and(|(_, l)| {
        l.operation
            .as_ref()
            .is_some_and(|op| op.compatible(session.codec_revision()))
    });
    let status = opened.map_or_else(String::new, |report| {
        let identity = report.source().map_or_else(String::new, |d| {
            format!("{} bytes · SHA-256 {}. ", d.bytes, d.sha256)
        });
        let state = match target {
            Err(why)=>why,
            Ok((_,locator)) if locator.operation.is_some() && !can_replay => {
                "The Studio build or protocol differs. Select Element to visit the verified byte without replay."
            }
            Ok(_)=>"An open stream matches. Studio checks the file again before each selection.",
        };
        format!("{identity}{state}")
    });
    global.set_offline_status(status.into());
    global.set_offline_notes(opened.map_or("", |r| r.notes.as_str()).into());
    global.set_can_relink_report(
        opened.is_some_and(|r| r.for_source(r.source(), session.codec_revision()).is_ok()),
    );
    global.set_has_report_finding(target.is_ok_and(|(_, l)| l.finding.is_some()));
    global.set_report_operation(can_replay);
    global.set_has_report_element(target.is_ok_and(|(_, l)| l.offset.is_some()));
    global.set_has_report_scope(target.is_ok_and(|(_, l)| l.scope.is_some()));
    global.set_has_report_sample(target.is_ok_and(|(_, l)| l.sample.is_some()));
}
