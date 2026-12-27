// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes an [`AppState`] into the window. The window only ever receives
//! display strings and plain flags; [`render`] is used for every change of
//! phase, [`render_counters`] for progress ticks.

mod analysis;
pub(crate) mod block_motion;
mod block_overlay;
pub(crate) mod blocks;
pub(crate) mod buffer;
mod coefficients;
mod compare;
mod compare_pictures;
mod decisions;
pub(crate) mod entropy;
pub(crate) mod evidence;
mod experiment;
mod investigation;
pub(crate) mod layers;
mod metrics;
pub(crate) mod picture;
mod references;
pub(crate) mod scopes;
pub(crate) mod semantic;
pub(crate) mod stages;
pub(crate) mod statistics;
pub(crate) mod timeline;
mod trace;

use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

use slint::{ComponentHandle, Image, Model, ModelRc, ModelTracker, SharedString, VecModel};
use studio_domain::job::FailureCode;
use studio_domain::preview::{SampleColor, SamplePlane};
use studio_domain::settings::OutputKind;

use crate::activity::{self, Phase};
use crate::engine::Picture;
use crate::jobs::Job;
use crate::present::preview::{NO_TIME, frame_of};
use crate::present::queue::{self as text, RowKind};
use crate::present::{self, Tone as ToneText};
use crate::preview::{Dirty, Preview, StageState as Stage};
use crate::queue::{Ending, Item, ItemState};
use crate::session::int;
use crate::simple::{self, Priority, Quality};
use crate::state::{AppState, Mode, RelatedPreview, Severity};
use crate::workspace::Workspace;
use studio_ui::{
    Advanced, AppWindow, BlockMotionView, CheckRow, Fact, FilmstripCellState, FilmstripItem,
    FilmstripUi, JobRow, JobView, Notice, PixelReading, Playback, QueueRow, RowState, Share,
    SourceView, StageState, Tone, ViewMode, WorkspaceView,
};

pub use analysis::render_analysis;
pub(crate) use block_overlay::bind_drawing as bind_block_drawing;
pub use compare::{
    render_canvases, render_compare, render_compare_actions, render_first_difference,
};
pub use compare_pictures::render_compare_pictures;
pub use decisions::render_decisions;
pub use experiment::render_experiment;
pub(crate) use experiment::{quality_name, quality_text};
pub use investigation::render_investigation;
pub(crate) use investigation::{show_bookmark, show_report_line, show_result_source};
pub use metrics::render_metrics;
pub use picture::render_picture;
pub(crate) use scopes::bind_drawing as bind_scope_drawing;
pub use timeline::report as frame_report;
pub use trace::render_trace;

/// How many files the confirmation names before "and N more files".
const SHEET_FILES: usize = 5;

/// What Blocks and Stages say when the engine finds no frame at the
/// selected element, such as a temporal delimiter.
const NO_CODED_PICTURE: &str = "The selected element starts no picture. Step to a picture, or select a tile group in Bitstream.";

/// Pushes the whole state into the window.
///
/// Public so renderer snapshots can show a state without running workers.
pub fn render(window: &AppWindow, state: &AppState, now: Instant) {
    let workspace = state.workspace();
    window.set_workspace(match workspace {
        Workspace::Encode => WorkspaceView::Encode,
        Workspace::Analyze => WorkspaceView::Analyze,
        Workspace::Compare => WorkspaceView::Compare,
    });
    window.set_workspace_title(workspace.label().into());
    window.set_workspace_index(
        Workspace::OFFERED
            .iter()
            .position(|w| *w == workspace)
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(0),
    );
    window.set_can_analyze_result(state.analyzable().is_some());
    window.set_can_compare_result(state.can_compare());
    let mode = state.mode();
    window.set_view_mode(match mode {
        Mode::Empty => ViewMode::Empty,
        Mode::Single => ViewMode::Single,
        Mode::List => ViewMode::List,
    });
    render_settings(window, state);
    render_notices(window, state);
    window.set_can_add(state.confirmation().is_none());
    window.set_can_remove(state.active().is_none());
    window.set_list_title(text::files(state.items().len()).into());
    window.set_rows(model(state.items().iter().map(row).collect()));
    window.set_selected_row(
        state
            .chosen_index()
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1),
    );
    let selected = state.selected();
    render_source(window, state, selected);
    window.set_empty_caption(present::empty_caption(state.capabilities()).into());
    window.set_media_tool_line(present::media_tool(state.capabilities()).into());
    render_confirmation(window, state);
    render_related(window, state);
    render_destination(window, state, selected);
    render_primary(window, state);
    render_detail(window, mode, selected);

    match state.focus() {
        Some(item) if item.state().is_active() || mode == Mode::Single => {
            render_job(window, state, item, now);
        }
        _ => {
            window.set_job_view(JobView::None);
            window.set_run_position(SharedString::new());
        }
    }
}

fn render_related(window: &AppWindow, state: &AppState) {
    window.set_job_can_generate_pass(state.can_generate_pass());
    let refusal = state.related_refusal();
    window.set_job_actions_enabled(refusal.is_none());
    window.set_job_actions_reason(refusal.unwrap_or_default().into());
    let (title, detail, ready, failed) = match state.related() {
        Some(RelatedPreview::Checking) => ("Checking job compatibility…", "", false, false),
        Some(RelatedPreview::Cancelling) => {
            ("Finishing the compatibility check…", "", false, false)
        }
        Some(RelatedPreview::Ready { title, detail }) => {
            (title.as_str(), detail.as_str(), true, false)
        }
        Some(RelatedPreview::Failed(detail)) => {
            ("Cannot use these settings", detail.as_str(), false, true)
        }
        None => ("", "", false, false),
    };
    window.set_job_related_title(title.into());
    window.set_job_related_detail(detail.into());
    window.set_job_related_ready(ready);
    window.set_job_related_failed(failed);
}

fn render_settings(window: &AppWindow, state: &AppState) {
    let view = state.settings_view();
    let settings = view.settings;
    window.set_output_index(AppState::output_index(settings.output));
    window.set_preset(i32::from(settings.preset.get()));
    window.set_crf(i32::from(settings.crf.get()));
    window.set_rate_overridden(view.quality_is_overridden());
    window.set_quality_index(simple::index(&Quality::ALL, view.quality()));
    let priority = view.priority();
    window.set_priority_index(simple::index(&Priority::ALL, priority));
    let priority_caption =
        priority.map_or("A speed preset set in Advanced.", Priority::description);
    window.set_priority_caption(priority_caption.into());
    let changed = state.visible_option_request().values.len();
    window
        .global::<Advanced>()
        .set_changed(i32::try_from(changed).unwrap_or(i32::MAX));
    window.set_locked(view.read_only);
    let note = match (state.mode(), view.read_only, state.selected()) {
        (Mode::List, true, Some(item)) => text::settings_note(item),
        _ => String::new(),
    };
    window.set_settings_note(note.into());
}

fn render_notices(window: &AppWindow, state: &AppState) {
    let mut notices = Vec::new();
    if let Some(reason) = state.save_error() {
        notices.push(notice(text::save_failed(reason), ToneText::Warning));
    }
    if let Some(reason) = state.graphics_lost() {
        notices.push(notice(reason.to_owned(), ToneText::Warning));
    }
    if let Some(problem) = state.journal_problem() {
        let (line, t) = text::journal_problem(problem);
        notices.push(notice(line, t));
    }
    if let Some(restored) = state.restored() {
        notices.push(notice(text::restored(restored), ToneText::Neutral));
    }
    for fate in state.kept_staged() {
        notices.push(notice(text::kept_staged(fate), ToneText::Warning));
    }
    window.set_notices(model(notices));
}

fn notice(line: String, t: ToneText) -> Notice {
    Notice {
        text: line.into(),
        tone: tone(t),
    }
}

fn row(item: &Item) -> QueueRow {
    let (kind, state_text) = text::row_state(item);
    let (action, action_description) = text::row_action(item);
    let fraction = item.activity().and_then(activity::Activity::fraction);
    QueueRow {
        name: present::file_name(item.source()).into(),
        line: text::row_line(item).into(),
        state: match kind {
            RowKind::Probing => RowState::Probing,
            RowKind::Waiting => RowState::Waiting,
            RowKind::Unreadable => RowState::Unreadable,
            RowKind::Converting => RowState::Converting,
            RowKind::Done => RowState::Done,
            RowKind::Failed => RowState::Failed,
            RowKind::Cancelled => RowState::Cancelled,
            RowKind::Interrupted => RowState::Interrupted,
        },
        state_text: state_text.into(),
        action: action.into(),
        action_description: action_description.into(),
        progress_known: fraction.is_some(),
        progress: fraction.unwrap_or(0.0),
        accessible: text::row_accessible(item).into(),
    }
}

/// The selected file's name, facts and track choice. In one-file mode
/// that is the one file, exactly as before the queue existed.
fn render_source(window: &AppWindow, state: &AppState, selected: Option<&Item>) {
    let (name, path) = selected.map_or_else(Default::default, |i| {
        (
            present::file_name(i.source()),
            i.source().display().to_string(),
        )
    });
    window.set_source_name(name.into());
    window.set_source_path(path.into());
    let facts = selected.and_then(Item::facts);
    window.set_source_line(present::source_line(facts, selected.and_then(Item::size)).into());
    let view = match selected.map(Item::state) {
        None => SourceView::None,
        Some(ItemState::Probing) => SourceView::Probing,
        Some(ItemState::Unreadable) => SourceView::Unreadable,
        Some(_) => SourceView::Ready,
    };
    window.set_source_view(view);
    let failure = selected
        .filter(|i| i.state() == ItemState::Unreadable)
        .and_then(Item::probe_failure);
    let (problem, problem_tone) = failure.map_or((String::new(), Tone::Neutral), |f| {
        let t = if f.code == Some(FailureCode::MediaToolMissing) {
            Tone::Warning
        } else {
            Tone::Error
        };
        (present::probe_problem(f), t)
    });
    window.set_source_problem(problem.into());
    window.set_source_problem_tone(problem_tone);
    let rows: Vec<Fact> = facts
        .map_or_else(Vec::new, present::facts)
        .into_iter()
        .map(|(label, value)| picture::fact(label, value))
        .collect();
    window.set_source_facts(model(rows));
    let summary = facts.map_or_else(String::new, |f| {
        present::omission_summary(&f.omissions, crate::source::attached_pictures(f))
    });
    // One file shows what is left out under its card, always; a row says
    // "video only" and Advanced names what for the selected file.
    let (summary, listed) = match state.mode() {
        Mode::List => (String::new(), summary),
        Mode::Empty | Mode::Single => (summary, String::new()),
    };
    let disclosures: Vec<SharedString> = std::iter::once(listed)
        .filter(|s| !s.is_empty())
        .chain(
            facts
                .map_or(&[][..], |f| f.disclosures.as_slice())
                .iter()
                .map(|&d| present::disclosure(d).to_owned()),
        )
        .map(SharedString::from)
        .collect();
    window.set_source_disclosures(model(disclosures));
    window.set_omission_summary(summary.into());

    let picker = state.track_picker();
    window.set_has_track_picker(picker.is_some());
    let (labels, index, note) = picker.map_or_else(
        || (Vec::new(), -1, String::new()),
        |p| {
            (
                p.tracks
                    .iter()
                    .map(|t| SharedString::from(present::track(t)))
                    .collect(),
                p.selected.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1),
                present::attached_note(&p.attached),
            )
        },
    );
    window.set_track_labels(model(labels));
    window.set_track_index(index);
    window.set_track_note(note.into());
}

/// Shows or closes the video-only confirmation to match the state.
fn render_confirmation(window: &AppWindow, state: &AppState) {
    match state.confirmation() {
        Some(c) => {
            let (body, items) = match c.asked.as_slice() {
                [one] => (
                    present::omission_question(&one.omissions, one.attached_pictures, c.output),
                    Vec::new(),
                ),
                many => (
                    text::omission_question_many(many.len(), c.output),
                    text::omission_lines(many, SHEET_FILES),
                ),
            };
            window.set_sheet_body(body.into());
            window.set_sheet_items(model(items.into_iter().map(SharedString::from).collect()));
            if !window.get_sheet_open() {
                window.invoke_show_sheet();
            }
        }
        None if window.get_sheet_open() => window.invoke_close_sheet(),
        None if !state.convert_waits() => window.invoke_clear_sheet_invoker(),
        None => {}
    }
}

fn render_destination(window: &AppWindow, state: &AppState, selected: Option<&Item>) {
    let destination = selected.map(Item::destination);
    window.set_has_destination(destination.is_some());
    window.set_destination_editable(state.destination_editable());
    window.set_destination_path(
        destination
            .map_or_else(String::new, |d| d.path.display().to_string())
            .into(),
    );
    window.set_destination_help(
        match destination {
            None => "",
            Some(d) if d.chosen => "Chosen by you. An existing file is never replaced.",
            Some(_) => "Next to the source. An existing file is never replaced.",
        }
        .into(),
    );
    // The line above Convert names the one file's output; a list names
    // each in Advanced.
    let line = match (state.mode(), destination) {
        (Mode::Single, Some(d)) if d.chosen => format!("Saves video only to {}", d.path.display()),
        (Mode::Single, Some(d)) => format!(
            "Saves video only as {}, next to the source",
            present::file_name(&d.path)
        ),
        _ => String::new(),
    };
    window.set_destination_line(line.into());
    let editable = selected
        .is_some_and(|i| i.state() == ItemState::Waiting || i.state() == ItemState::Probing);
    window.set_destination_warning(
        if editable && destination.is_some_and(|d| d.exists) {
            "A file already exists here. Choose another name, or move that file away."
        } else {
            ""
        }
        .into(),
    );
}

fn render_primary(window: &AppWindow, state: &AppState) {
    let mode = state.mode();
    let blocker = state.blocker();
    window.set_can_encode(blocker.is_none());
    window.set_encode_status_tone(match blocker.as_ref().map(|b| b.severity) {
        Some(Severity::Problem) => Tone::Error,
        Some(Severity::Warning) => Tone::Warning,
        Some(Severity::Info) | None => Tone::Neutral,
    });
    let startable = state.startable_count();
    window.set_primary_text(text::primary(mode == Mode::Single, startable, state.paused()).into());
    // The restored-list notice already says what came back.
    let summary = if mode == Mode::List && !state.running() && state.restored().is_none() {
        text::summary(state.items())
    } else {
        String::new()
    };
    // After a run, the summary replaces "nothing waiting".
    let quiet = !summary.is_empty() && startable == 0;
    window.set_show_primary(mode != Mode::List || !quiet);
    window.set_can_clear_finished(
        mode == Mode::List
            && state
                .items()
                .iter()
                .any(|i| i.state() == ItemState::Completed),
    );
    window.set_summary_text(summary.into());
    let status = match blocker {
        Some(_) if quiet => String::new(),
        Some(b) => b.text,
        None => match (mode, state.selected()) {
            (Mode::Single, Some(item)) => format!(
                "Ready to convert to {}",
                present::file_name(&item.destination().path)
            ),
            _ => String::new(),
        },
    };
    window.set_encode_status(status.into());
}

/// The selected row's result, under Advanced, in the list only (one file
/// shows it in the activity area instead).
fn render_detail(window: &AppWindow, mode: Mode, selected: Option<&Item>) {
    let item = selected.filter(|i| mode == Mode::List && i.ending().is_some());
    let (headline, t) = item.map_or((String::new(), ToneText::Neutral), text::headline);
    window.set_detail_headline(headline.into());
    window.set_detail_tone(tone(t));
    window.set_detail_text(
        item.map_or_else(String::new, |i| text::detail(i, "Retry"))
            .into(),
    );
    window.set_detail_checks(model(item.map_or_else(Vec::new, checks)));
}

fn checks(item: &Item) -> Vec<CheckRow> {
    match item.ending() {
        Some(Ending::Completed(report)) => report
            .checks
            .iter()
            .map(|c| {
                let (name, outcome, detail, t) = present::check(c);
                CheckRow {
                    name: name.into(),
                    outcome: outcome.into(),
                    detail: detail.into(),
                    tone: tone(t),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The activity area for `item`: the converting file, or the one file.
fn render_job(window: &AppWindow, state: &AppState, item: &Item, now: Instant) {
    let view = match (item.state(), item.activity().map(activity::Activity::phase)) {
        (ItemState::Running | ItemState::Publishing, Some(Phase::Cancelling { .. })) => {
            JobView::Cancelling
        }
        (ItemState::Running | ItemState::Publishing, _) => JobView::Running,
        // While the one file is read again after it ended, what happened
        // last stays in view, as before there was a queue.
        _ => match item.ending() {
            Some(Ending::Completed(_)) if item.state() == ItemState::Completed => {
                JobView::Completed
            }
            Some(Ending::Completed(_)) | None => JobView::None,
            Some(Ending::Cancelled) => JobView::Cancelled,
            Some(Ending::Failed(_)) => JobView::Failed,
            Some(Ending::Lost { .. }) => JobView::Lost,
            Some(Ending::Interrupted(_)) => JobView::Interrupted,
        },
    };
    let (headline, headline_tone) = text::headline(item);
    window.set_job_view(view);
    window.set_job_headline(headline.into());
    window.set_job_tone(tone(headline_tone));
    let detail = if item.state().is_active() {
        item.activity().map_or_default(present::detail)
    } else {
        text::detail(item, "Convert")
    };
    window.set_job_detail(detail.into());
    window.set_job_checks(model(checks(item)));
    if item.state() != ItemState::Completed {
        window.set_reveal_error(SharedString::new());
    }
    let position = match state.run_position() {
        Some(p) if state.mode() == Mode::List => text::position(p),
        _ => String::new(),
    };
    window.set_run_position(position.into());
    render_counters(window, state, now);
}

/// Updates only the counters, the progress bar, the elapsed time and the
/// converting row's progress.
pub fn render_counters(window: &AppWindow, state: &AppState, now: Instant) {
    let Some(item) = state.focus() else {
        return;
    };
    if let Some(index) = state.items().iter().position(|i| i.id() == item.id()) {
        let rows = window.get_rows();
        if index < rows.row_count() {
            rows.set_row_data(index, row(item));
        }
    }
    let Some(activity) = item.activity() else {
        window.set_progress_known(false);
        window.set_elapsed_text(SharedString::new());
        return;
    };
    let fraction = activity.fraction();
    window.set_progress_known(fraction.is_some());
    window.set_progress_fraction(fraction.unwrap_or(0.0));
    window.set_progress_text(present::progress_text(activity).into());
    window.set_progress_line(present::counters(activity).into());
    window.set_elapsed_text(present::elapsed(activity.elapsed(now)).into());
}

/// Pushes what `dirty` names of the picture area and the row thumbnails.
/// The pixels are not copied: the image shares the picture's buffer.
///
/// Public so renderer snapshots can show pictures without an engine.
pub fn render_preview(window: &AppWindow, state: &AppState, preview: &Preview, dirty: Dirty) {
    render_stage(window, state, preview, dirty, |picture| {
        window.global::<Playback>().set_image(image(picture));
    });
}

pub(crate) fn render_stage(
    window: &AppWindow,
    state: &AppState,
    preview: &Preview,
    dirty: Dirty,
    show: impl FnOnce(Option<&Picture>),
) {
    if dirty.picture || dirty.view {
        scopes::render(window, preview);
        let view = preview.view();
        let playback = window.global::<Playback>();
        if dirty.picture {
            let (columns, rows) = view.picture.as_ref().map_or((0, 0), |picture| {
                let h = &picture.header;
                crate::preview::sample_grid(
                    h.view,
                    (h.frame_width, h.frame_height),
                    (h.width, h.height),
                )
            });
            playback.set_grid_width(i32::try_from(columns).unwrap_or_default());
            playback.set_grid_height(i32::try_from(rows).unwrap_or_default());
            show(view.picture.as_ref());
        }
        playback.set_state(match view.state {
            Stage::None => StageState::None,
            Stage::Loading => StageState::Loading,
            Stage::Picture => StageState::Picture,
            Stage::Unavailable => StageState::Unavailable,
        });
        playback.set_native(view.native);
        playback.set_badge(view.badge.into());
        playback.set_hint(view.hint.into());
        playback.set_message(view.message.into());
        playback.set_accessible(view.accessible.into());
        playback.set_transport(view.transport);
        playback.set_navigable(view.navigable);
        playback.set_frames(i32::try_from(view.frames).unwrap_or(i32::MAX));
        // Exact below 2^24 frames, which is over six days at 30 fps.
        #[allow(clippy::cast_precision_loss)]
        playback.set_position(view.position as f32);
        let hold = |held, text: &str| room(held, text, view.playing);
        // As wide as the last frame, so nothing moves at frame 10 or 100.
        let last = view
            .frames
            .checked_sub(1)
            .map(|last| frame_of(last, Some(view.frames)))
            .filter(|last| last.len() > view.frame_text.len());
        let frame = last.as_ref().unwrap_or(&view.frame_text);
        playback.set_frame_room(hold(playback.get_frame_room(), frame));
        playback.set_number_room(hold(playback.get_number_room(), &view.output_number));
        // A late picture, or one without a time, must not move the slider.
        let still = view.playing || view.time_text == NO_TIME || !view.decode_work.is_empty();
        playback.set_time_room(room(playback.get_time_room(), &view.time_text, still));
        playback.set_frame_text(view.frame_text.into());
        playback.set_output_number(view.output_number.into());
        playback.set_time_text(view.time_text.into());
        playback.set_can_retry(view.can_retry);
        playback.set_can_play(view.can_play);
        playback.set_playing(view.playing);
        playback.set_play_note(view.play_note.into());
        playback.set_assumes_rate(view.assumes_rate);
        playback.set_seek_error(view.seek_error.into());
        playback.set_can_compare(view.can_compare);
        playback.set_comparing(view.comparing);
        playback.set_can_native(view.can_native);
        playback.set_native_on(view.native_on);
        render_viewer(&playback, view.viewer);
    }
    if dirty.thumbs {
        if state.workspace() == Workspace::Encode {
            let rows = state
                .items()
                .iter()
                .map(|i| image(preview.thumbnail(i.id())))
                .collect();
            if let Some(model) = refill(&window.get_row_thumbs(), rows) {
                window.set_row_thumbs(model);
            }
        } else if window.get_row_thumbs().row_count() != 0 {
            window.set_row_thumbs(ModelRc::default());
        }
        render_filmstrip(window, preview);
    }
    if dirty.view {
        let motion = window.global::<BlockMotionView>();
        let (picture, message) = match preview.reference_preview() {
            Some(Ok(picture)) => (Some(picture), ""),
            Some(Err(message)) => (None, message),
            None if preview.reference_preview_pending() => {
                (None, "Decoding the reference preview…")
            }
            None => (None, ""),
        };
        motion.set_preview_picture(image(picture));
        motion.set_preview_status(message.into());
    }
}

fn render_viewer(playback: &Playback<'_>, viewer: crate::preview::ViewerView) {
    playback.set_surface(viewer.surface);
    playback.set_chroma(viewer.chroma);
    playback.set_tool(viewer.tool);
    playback.set_zoom(viewer.zoom);
    playback.set_magnification(viewer.magnification);
    playback.set_can_zoom_out(viewer.can_zoom_out);
    playback.set_can_zoom_in(viewer.can_zoom_in);
    playback.set_grain(viewer.grain);
    playback.set_canvas(viewer.canvas);
    playback.set_viewer_geometry(viewer.geometry.into());
    playback.set_viewer_policy(viewer.policy.into());
    playback.set_sample_title(viewer.sample_title.into());
    playback.set_can_sample(viewer.can_sample);
    playback.set_sample_text(viewer.sample_text.into());
    playback.set_can_choose_input(viewer.can_choose_input);
    // The coordinates change together with the values that they belong to.
    let point = viewer
        .reading
        .map(|(point, _)| point)
        .or(viewer.sample_point);
    playback.set_sample_x(point.map_or_else(String::new, |p| p.x.to_string()).into());
    playback.set_sample_y(point.map_or_else(String::new, |p| p.y.to_string()).into());
    playback.set_pixel(pixel_reading(
        viewer.reading.map(|(_, color)| color),
        viewer.bit_depth,
    ));
    let cell = |at: Option<u32>| at.and_then(|at| i32::try_from(at).ok()).unwrap_or(-1);
    playback.set_sample_column(cell(viewer.sample_cell.map(|at| at.0)));
    playback.set_sample_row(cell(viewer.sample_cell.map(|at| at.1)));
    playback.set_sample_copy(viewer.sample_copy.into());
    playback.set_has_sample_selection(viewer.sample_point.is_some());
}

/// The values of one pixel. A dash stands for a missing value.
fn pixel_reading(color: Option<SampleColor>, bit_depth: u8) -> PixelReading {
    let Some(color) = color else {
        return PixelReading::default();
    };
    let channel = |at: usize| {
        color
            .rgb
            .map_or_else(|| "—".into(), |rgb| rgb[at].to_string().into())
    };
    let code = |plane| {
        color
            .code(plane)
            .map_or_else(|| "—".into(), |code| code.to_string().into())
    };
    let [r, g, b] = color.rgb.unwrap_or_default();
    PixelReading {
        known: true,
        r: channel(0),
        g: channel(1),
        b: channel(2),
        y: code(SamplePlane::Y),
        u: code(SamplePlane::U),
        v: code(SamplePlane::V),
        has_color: color.rgb.is_some(),
        color: slint::Color::from_rgb_u8(r, g, b),
        depth: format!("{bit_depth}-bit").into(),
    }
}

/// Pushes the Analyze thumbnail filmstrip state into `FilmstripUi`.
pub fn render_filmstrip(window: &AppWindow, preview: &Preview) {
    let ui = window.global::<FilmstripUi>();
    let strip = preview.filmstrip();
    ui.set_available(strip.available);
    ui.set_total(i32::try_from(strip.total).unwrap_or(i32::MAX));
    ui.set_first_visible(i32::try_from(strip.first_visible).unwrap_or(i32::MAX));
    ui.set_following(strip.following);
    ui.set_playing_cell(
        strip
            .playing
            .and_then(|at| i32::try_from(at).ok())
            .unwrap_or(-1),
    );
    ui.set_status_room(room(
        ui.get_status_room(),
        &strip.status,
        preview.view().playing,
    ));
    ui.set_status(strip.status.into());
    let items: Vec<FilmstripItem> = strip
        .items
        .into_iter()
        .map(|item| FilmstripItem {
            ordinal: i32::try_from(item.ordinal).unwrap_or(i32::MAX),
            label: item.label.into(),
            time_text: item.time_text.into(),
            rap: item.rap,
            redisplay: item.redisplay,
            committed: item.committed,
            pending: item.pending,
            state: match item.state {
                crate::preview::FilmstripCellState::Queued => FilmstripCellState::Queued,
                crate::preview::FilmstripCellState::Decoding => FilmstripCellState::Decoding,
                crate::preview::FilmstripCellState::Picture => FilmstripCellState::Picture,
                crate::preview::FilmstripCellState::Unavailable => FilmstripCellState::Unavailable,
            },
            image: image(item.picture),
            accessible: item.accessible.into(),
        })
        .collect();
    if let Some(model) = refill(&ui.get_items(), items) {
        ui.set_items(model);
    }
}

/// The text that gives a label its width. While `still`, a text that is not
/// longer keeps it, so that the layout does not change with each picture.
fn room(held: SharedString, text: &str, still: bool) -> SharedString {
    if still && held.chars().count() >= text.chars().count() {
        held
    } else {
        text.into()
    }
}

fn image(picture: Option<&Picture>) -> Image {
    picture.map_or_else(Image::default, |p| Image::from_rgb8(p.rgb()))
}

/// The labels of the output kinds, in [`OutputKind::ALL`] order.
#[must_use]
pub fn output_labels() -> ModelRc<SharedString> {
    model(OutputKind::ALL.iter().map(|k| k.label().into()).collect())
}

pub(crate) const fn tone(tone: ToneText) -> Tone {
    match tone {
        ToneText::Neutral => Tone::Neutral,
        ToneText::Success => Tone::Success,
        ToneText::Warning => Tone::Warning,
        ToneText::Error => Tone::Error,
    }
}

fn job_key(job: &Job<'_>) -> SharedString {
    use crate::jobs::Work;

    match job.work {
        Work::Convert(item) => format!("convert:{}", item.id()).into(),
        Work::Scope(id) => format!("scope:{id}").into(),
        Work::Inspect(_, doc) => format!("inspect:{}", doc.id()).into(),
        Work::Validate(file) => format!("validate:{}", file.id).into(),
        Work::Export(file) => format!("export:{}", file.id).into(),
        Work::Compare(_) => "compare".into(),
        Work::Measure(_) => "measure".into(),
        Work::Difference(_) => "difference".into(),
    }
}

fn focused_job_action_live(row: &JobRow, action: &str, actions_enabled: bool) -> bool {
    match action {
        "show" => row.can_show,
        "cancel" => row.can_cancel,
        "remove" => row.can_remove,
        "export" => row.can_export,
        "result" => row.can_open_result,
        "trace" => row.can_trace,
        "benchmark" => row.can_benchmark,
        "settings" => row.can_change_settings && actions_enabled,
        "pass" => row.can_encode_with_pass && actions_enabled,
        _ => true,
    }
}

/// The most rows of a long list that the window has at once. Each row has its own controls, so
/// thousands of them would make every frame slow. A pager gives the other rows.
const PAGE_ROWS: usize = 100;

/// The rows of the page that has row `at`, or of the last page of a shorter list.
fn page(at: usize, total: usize) -> std::ops::Range<usize> {
    let first = at.min(total.saturating_sub(1)) / PAGE_ROWS * PAGE_ROWS;
    first..total.min(first + PAGE_ROWS)
}

/// Pushes the Jobs entry and one page of the list, the one that has the row `jobs-first`.
/// Rows are reconciled by stable job identity
/// so insertions, removals, and updates never rebind a focused row to a
/// different job, and focus moves to Close only when the focused job or its
/// focused action control leaves the page.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_jobs(window: &AppWindow, jobs: &[Job<'_>]) {
    let (label, description) = present::jobs::entry(jobs);
    window.set_jobs_label(label.into());
    window.set_jobs_description(description.into());
    let at = usize::try_from(window.get_jobs_first()).unwrap_or_else(|_| {
        jobs.iter()
            .position(|job| job.state == crate::jobs::State::Running)
            .or_else(|| jobs.iter().position(|job| job.state.is_active()))
            .unwrap_or(0)
    });
    let page = page(at, jobs.len());
    window.set_jobs_first(int(page.start));
    window.set_jobs_after(int(jobs.len() - page.end));
    let rows: Vec<JobRow> = jobs[page]
        .iter()
        .map(|job| {
            let line = present::jobs::line(job);
            let kind = line.kind;
            JobRow {
                key: job_key(job),
                accessible: format!("{kind} {}. {}. {}", line.name, line.state, line.detail).into(),
                kind: kind.into(),
                name: line.name.into(),
                state: line.state.into(),
                tone: tone(line.tone),
                detail: line.detail.into(),
                progress_known: line.fraction.is_some(),
                progress: line.fraction.unwrap_or(0.0),
                can_cancel: job.can_cancel(),
                can_show: job.can_show(),
                can_export: job.can_export(),
                can_remove: job.can_remove(),
                can_change_settings: job.can_change_settings(),
                can_encode_with_pass: job.can_encode_with_pass(),
                can_open_result: job.has_result(),
                can_benchmark: matches!(job.work, crate::jobs::Work::Export(file) if file.benchmark().is_some_and(|b| b.report_sha256.is_some())),
                can_trace: matches!(job.work, crate::jobs::Work::Convert(item) if crate::state::trace_digest(item).is_some()),
            }
        })
        .collect();
    let focused_key = window.get_focused_job_key();
    let focused_action = window.get_focused_job_action();
    let actions_enabled = window.get_job_actions_enabled();
    let focused_gone = !focused_key.is_empty()
        && !rows.iter().any(|row| {
            row.key == focused_key
                && focused_job_action_live(row, focused_action.as_str(), actions_enabled)
        });
    let new_len = rows.len();
    let shown = window.get_jobs();
    if let Some(vec) = shown.as_any().downcast_ref::<VecModel<JobRow>>() {
        for (index, row) in rows.into_iter().enumerate() {
            let found = (index..vec.row_count()).find(|&at| {
                vec.row_data(at)
                    .is_some_and(|existing| existing.key == row.key)
            });
            if let Some(at) = found {
                for _ in index..at {
                    vec.remove(index);
                }
                if vec.row_data(index).as_ref() != Some(&row) {
                    vec.set_row_data(index, row);
                }
            } else {
                vec.insert(index, row);
            }
        }
        while vec.row_count() > new_len {
            vec.remove(vec.row_count() - 1);
        }
    } else {
        window.set_jobs(model(rows));
    }
    if focused_gone {
        window.set_focused_job_key(SharedString::default());
        window.set_focused_job_action(SharedString::default());
        window.set_jobs_rescue_focus_seq(window.get_jobs_rescue_focus_seq().wrapping_add(1));
    }
}

/// The nonzero parts of a whole, in the order of `parts`. `text` gets the amount and
/// the percentage of a part.
fn shares(parts: &[(&str, u64)], text: impl Fn(u64, String) -> String) -> Vec<Share> {
    let total: u64 = parts.iter().map(|(_, amount)| amount).sum();
    parts
        .iter()
        .filter(|(_, amount)| *amount > 0)
        .map(|(label, amount)| {
            // A bar and a whole percent need no more than this precision.
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let fraction = (*amount as f64 / total as f64) as f32;
            let percent = match u128::from(*amount) * 100 / u128::from(total) {
                0 => "under 1%".to_owned(),
                whole => format!("{whole}%"),
            };
            Share {
                label: (*label).into(),
                value: text(*amount, percent).into(),
                fraction,
            }
        })
        .collect()
}

pub(crate) fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

/// Puts `rows` into `current`, a model made by [`model`], when it has as
/// many: only the rows that differ are set, so the window keeps its row
/// items and assistive technology is told only of the rows that changed. A
/// new model replaces it otherwise, and is returned to be set.
pub(crate) fn refill<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    rows: Vec<T>,
) -> Option<ModelRc<T>> {
    if current.row_count() != rows.len() {
        return Some(model(rows));
    }
    for (at, row) in rows.into_iter().enumerate() {
        if current.row_data(at).as_ref() != Some(&row) {
            current.set_row_data(at, row);
        }
    }
    None
}

/// Rows that get their text when a list shows them: a table can have more
/// than a hundred thousand. `key` holds the data and says when they change.
struct Lazy<K, T> {
    key: K,
    count: usize,
    row: fn(&K, usize) -> Option<T>,
}

/// A new model of the rows of `key`, unless `current` already shows them.
fn lazy<K: PartialEq + 'static, T: 'static>(
    current: &ModelRc<T>,
    key: K,
    count: usize,
    row: fn(&K, usize) -> Option<T>,
) -> Option<ModelRc<T>> {
    let shown = current.as_any().downcast_ref::<Lazy<K, T>>();
    (shown.is_none_or(|shown| shown.key != key)).then(|| ModelRc::new(Lazy { key, count, row }))
}

impl<K: 'static, T: 'static> Model for Lazy<K, T> {
    type Data = T;

    fn row_count(&self) -> usize {
        self.count
    }

    fn row_data(&self, row: usize) -> Option<T> {
        (self.row)(&self.key, row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        // The rows never change. Another model replaces them.
        &()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Shared data that is equal only to itself.
struct Same<T: ?Sized>(Arc<T>);

impl<T: ?Sized> PartialEq for Same<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
