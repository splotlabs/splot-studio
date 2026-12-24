// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use slint::{ComponentHandle, SharedString};
use studio_domain::layers::{LayerDecodeSelection, LayerDecodeStatus};

use super::{Same, lazy, model};
use crate::analysis::layers::{LayerInspector, selection_name};
use crate::analysis::{Document, Input, LayerInput};
use studio_ui::{AppWindow, LayerDetail, Layers};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let global = window.global::<Layers>();
    let on = |input: fn(i32) -> LayerInput| {
        let send = send.clone();
        move |index| send(Input::Layer(input(index)))
    };
    global.on_select(on(LayerInput::Select));
    global.on_move(on(LayerInput::Move));
    global.on_show_canvas(on(LayerInput::Canvas));
    global.on_open_origin(on(LayerInput::Origin));
    global.on_request_point(on(LayerInput::Decode));
    global.on_metadata_findings({
        let send = send.clone();
        move || send(Input::Layer(LayerInput::MetadataFindings))
    });
    global.on_reset_point(move || send(Input::Layer(LayerInput::DecodeDefault)));
}

pub(super) fn render(window: &AppWindow, document: Option<&Document>) {
    let target = window.global::<Layers>();
    let Some(doc) = document.filter(|doc| doc.summary().is_some()) else {
        if !target.get_document().is_empty() {
            target.set_document(SharedString::default());
            target.set_shown(false);
            target.set_has_hdr(false);
            target.set_rows(model(Vec::new()));
            target.set_title(SharedString::default());
            target.set_summary(SharedString::default());
            target.set_status(SharedString::default());
            target.set_request(SharedString::default());
            target.set_decode(SharedString::default());
            target.set_can_reset(false);
        }
        return;
    };
    let state = &doc.layers;
    let id = doc.id().to_string();
    target.set_shown(state.shown);
    if !state.shown {
        // The next look at the panel starts with these records.
        return;
    }
    if state.loading() && target.get_document() == id.as_str() {
        // The records of the previous picture stay until the next ones arrive,
        // so a step does not blank the panel. The top bar says when it is late.
        return;
    }
    target.set_document(id.into());
    let (title, summary) = headline(state);
    target.set_title(title.into());
    target.set_summary(summary.into());
    target.set_status(status(state).into());
    target.set_request(
        format!(
            "Requested playback point · {}",
            selection_name(state.selection)
        )
        .into(),
    );
    target.set_can_reset(state.selection != LayerDecodeSelection::Default);
    target.set_decode(
        match state.decode.as_ref() {
            Some(LayerDecodeStatus::Active) => {
                "Playback produced a picture for this request.".into()
            }
            Some(LayerDecodeStatus::Rejected(reason)) => {
                format!("Playback rejected this request. {reason}")
            }
            Some(LayerDecodeStatus::Pending) | None => {
                "Playback has yet to produce a picture for this request.".into()
            }
        }
        .into(),
    );
    let page = state.current.as_ref();
    let ready = !state.loading() && state.error.is_none();
    target.set_has_hdr(page.is_some_and(|p| p.has_hdr) && ready);
    let count = page.map_or(0, |page| page.rows.len());
    let key = (
        page.map(|page| Same(page.rows.clone())),
        state.selection,
        ready,
    );
    if let Some(rows) = lazy(
        &target.get_rows(),
        key,
        count,
        |(rows, selection, ready), at| {
            let row = rows.as_ref()?.0.get(at)?;
            Some(LayerDetail {
                label: row.label.as_str().into(),
                value: row.value.as_str().into(),
                line: row.value.replace('\n', " · ").into(),
                context: row.context.as_str().into(),
                origin: row
                    .origin
                    .map_or_else(String::new, |origin| format!("Show OBU at byte {origin}"))
                    .into(),
                can_show_canvas: row.canvas.is_some() && *ready,
                can_request: row.request.is_some_and(|request| request != *selection),
            })
        },
    ) {
        target.set_rows(rows);
    }
    target.set_selected(i32::try_from(state.record).unwrap_or(i32::MAX));
}

/// The answer in plain words. Problems replace it with their own text.
fn headline(state: &LayerInspector) -> (String, String) {
    let playback = match (&state.decode, state.selection) {
        (Some(LayerDecodeStatus::Rejected(reason)), _) => {
            format!("The decoder cannot play this choice. {reason}")
        }
        (_, LayerDecodeSelection::Default) => "Playback uses the stream's default layers.".into(),
        (_, selection) => format!("Playback uses {}.", selection_name(selection)),
    };
    let title = if state.error.is_some() {
        return ("The layers are unavailable".into(), status(state));
    } else if state.loading() {
        "Reading layers…".into()
    } else if let Some(page) = &state.current {
        match page.present {
            0 => "Layers and metadata".into(),
            1 => "One picture layer".into(),
            count => format!("{count} picture layers"),
        }
    } else {
        return ("No picture selected".into(), status(state));
    };
    (title, playback)
}

pub(crate) fn status(state: &LayerInspector) -> String {
    if let Some(reason) = &state.error {
        return reason.clone();
    }
    if let Some(page) = &state.current {
        let evidence = &page.evidence;
        let unit = evidence.temporal_unit.map_or_else(
            || "Temporal unit unavailable".into(),
            |unit| format!("Temporal unit {unit}"),
        );
        let mut message = format!("OBU at byte {} · {unit}", evidence.offset);
        if !evidence.metadata_complete {
            message.push_str(". Effective metadata coverage is incomplete.");
        }
        if let Some(reason) = &evidence.membership_reason {
            message.push_str(". ");
            message.push_str(reason);
        }
        if evidence.catalog_limited {
            message.push_str(
                ". The list leaves out later declarations to limit memory. To read one, select its \
                 OBU and open Syntax.",
            );
        }
        if page.total == 0 {
            message.push_str(". No layer facts are available here.");
        }
        return message;
    }
    if state.loading() {
        "Reading layer evidence at the selected OBU.".into()
    } else {
        "Select an OBU to inspect its layer and metadata context.".into()
    }
}
