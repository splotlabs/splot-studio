// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the investigation into the window's `Investigation` global, as
//! display strings.

use slint::ComponentHandle;

use super::{model, refill};
use crate::investigation::{Target, document_of, mismatch_location, trace_of};
use crate::present::analysis::offset;
use crate::session::Session;
use crate::ui::{AppWindow, BookmarkRow, Investigation};

/// Pushes the notes, the bookmarks and the status of the last action.
///
/// A bookmark is usable only while an open document holds its file. That
/// changes with the Analyze documents, so draw this after they change too.
///
/// Public so UI tests can show a state.
pub fn render_investigation(window: &AppWindow, session: &Session) {
    let investigation = session.investigation();
    let record = investigation.record();
    let global = window.global::<Investigation>();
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
    let rows = record
        .bookmarks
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
                        output.map_or_else(String::new, |n| format!(" \u{b7} output {n}"));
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
                Target::Mismatch { name, result } => {
                    let usable = session.first_difference() == Some(result.as_ref());
                    (
                        format!("{name} \u{b7} first difference \u{b7} {}", mismatch_location(result)),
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
                    Target::Mismatch { .. } => "Compare",
                    Target::Stream { .. } | Target::Decision { .. } => "Analyze",
                }
                .into(),
                usable,
            }
        })
        .collect();
    if global.get_generation() != investigation.generation() {
        global.set_generation(investigation.generation());
        global.set_bookmarks(model(rows));
    } else if let Some(model) = refill(&global.get_bookmarks(), rows) {
        global.set_bookmarks(model);
    }
    let refusal = session.bookmark_refusal();
    global.set_can_bookmark(refusal.is_none());
    global.set_bookmark_hint(refusal.unwrap_or_default().into());
    let (status, problem) = investigation.status().unwrap_or_default();
    global.set_status(status.into());
    global.set_status_problem(problem);
}
