// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native measurements share the foreground picture worker.

use super::*;

const PIXEL: SampleRect = SampleRect {
    x: 0,
    y: 0,
    width: 1,
    height: 1,
};

#[test]
fn native_scopes_require_consistent_complete_pages_and_a_live_generation() {
    use studio_domain::preview::scopes::{PAGE_COLUMNS, SignalScope};
    use studio_domain::protocol::{Envelope, write_message};
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let commands = preview.start_scope(PIXEL, None);
    let Command::PictureScope {
        generation, query, ..
    } = &only(&commands).command
    else {
        unreachable!("scope request")
    };
    let mut query = **query;
    assert_eq!(query.nominal(), None);
    let page = SignalScope {
        hdr: None,
        histogram: vec![u32::MAX; 1024],
        columns: vec![[1023, 1023]; PAGE_COLUMNS],
    };
    let envelope = Envelope::new(
        u64::MAX,
        Event::PictureScope {
            generation: u64::MAX,
            query: Box::new(query),
            first: u32::MAX,
            page,
        },
    );
    assert!(write_message(&mut Vec::new(), &envelope).is_ok());
    let mut valid = SignalScope {
        hdr: None,
        histogram: vec![0; 1024],
        columns: vec![[940, 940]],
    };
    valid.histogram[940] = 1;
    preview.input(Input::CancelScope);
    preview.scope_answer(*generation, &query, 0, valid.clone());
    assert!(preview.scope_result().is_none());
    for first in [1, 0] {
        let commands = preview.start_scope(PIXEL, None);
        let id = only(&commands).request_id;
        let mut bad = valid.clone();
        if first == 0 {
            bad.histogram[940] = 2;
        }
        preview.scope_answer(id, &query, first, bad);
        assert!(matches!(preview.scope_result(), Some((_, _, Err(_)))));
    }
    let commands = preview.start_scope(PIXEL, None);
    preview.scope_answer(only(&commands).request_id, &query, 0, valid);
    assert!(matches!(preview.scope_result(), Some((_, _, Ok(_)))));
    preview.start_scope(PIXEL, None);
    preview.process_ended("worker stopped", false);
    assert!(!preview.scope_running());
    assert!(preview.scope_result().is_none());
    query.info.color = Some(studio_domain::preview::PictureColor {
        matrix: 9,
        primaries: 9,
        transfer: 2,
        full_range: false,
    });
    assert_eq!(query.nominal(), Some(64..=940));
    query.plane = SamplePlane::V;
    assert_eq!(query.nominal(), Some(64..=960));
    if let Some(color) = &mut query.info.color {
        color.full_range = true;
    }
    assert_eq!(query.nominal(), Some(0..=1023));
}

#[test]
fn scope_pages_stay_hidden_until_the_last_column_and_survive_zoom() {
    use studio_domain::preview::scopes::{PAGE_COLUMNS, SignalScope};
    let (mut preview, opening) = shown(document_subject(7));
    let mut image = output_picture(only(&opening).request_id, 0, None);
    image.header.frame_width = 3840;
    let Some(info) = image.header.document_info.as_mut() else {
        unreachable!()
    };
    info.y.width = 3840;
    info.coded_width = 3844;
    for rect in [&mut info.u, &mut info.v].into_iter().flatten() {
        rect.width = 1920;
    }
    preview.picture(image);
    let region = SampleRect {
        x: 0,
        y: 0,
        width: 3840,
        height: 1,
    };
    let effects = preview.start_scope(region, None);
    let Command::PictureScope {
        generation, query, ..
    } = &only(&effects).command
    else {
        unreachable!()
    };
    let mut histogram = vec![0; 1024];
    histogram[64] = 3840;
    preview.scope_answer(
        *generation,
        query,
        0,
        SignalScope {
            hdr: None,
            histogram,
            columns: vec![[64, 64]; PAGE_COLUMNS],
        },
    );
    assert!(preview.waiting() && preview.scope_result().is_none());
    preview.scope_answer(
        *generation,
        query,
        u32::try_from(PAGE_COLUMNS).unwrap_or_default(),
        SignalScope {
            hdr: None,
            histogram: vec![],
            columns: vec![[64, 64]; 3840 - PAGE_COLUMNS],
        },
    );
    assert!(!preview.waiting());
    preview.input(Input::Zoom(2));
    assert!(
        matches!(preview.scope_result(),Some((_,_,Ok(data))) if data.columns.len()==3840 && data.histogram[64]==3840)
    );
    preview.input(Input::Grain(GrainPolicy::Skip));
    assert!(preview.scope_result().is_none());
}

/// A step must not blank the plots for the time of the next measurement.
#[test]
fn a_step_keeps_the_plots_until_the_next_measurement() {
    use studio_domain::preview::PictureStage;
    use studio_domain::preview::scopes::SignalScope;
    let measured = |code: usize, preview: &mut Preview, effects: &[Effect]| {
        let Command::PictureScope {
            generation, query, ..
        } = &only(effects).command
        else {
            unreachable!("{effects:?}")
        };
        let mut histogram = vec![0; 1024];
        histogram[code] = query.region.width * query.region.height;
        let code = u16::try_from(code).unwrap_or_default();
        let columns = vec![[code, code]; query.region.width as usize];
        let page = SignalScope {
            hdr: None,
            histogram,
            columns,
        };
        preview.scope_answer(*generation, query, 0, page);
    };
    let drawn = |preview: &Preview| {
        let (_, query, data) = preview.scope_drawn()?;
        let data = data.ok()?;
        Some((query.output.ordinal, data.columns.first()?[0]))
    };
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let first = preview.load_scope();
    assert!(preview.scope_busy(), "nothing to draw yet");
    measured(64, &mut preview, &first);
    assert_eq!(drawn(&preview), Some((0, 64)));

    let step = preview.input(Input::Step(1));
    none(preview.load_scope());
    assert_eq!(drawn(&preview), Some((0, 64)));
    assert!(
        preview.scope_result().is_none(),
        "a report has no old plots"
    );
    preview.picture(output_picture(only(&step).request_id, 1, None));
    let next = preview.load_scope();
    assert!(preview.scope_running() && !preview.scope_busy());
    assert_eq!(drawn(&preview), Some((0, 64)));
    // Only a late measurement says that it runs.
    preview.progress(only(&next).request_id, PictureStage::Replay, 1, None);
    assert!(preview.scope_busy());
    measured(70, &mut preview, &next);
    assert_eq!(drawn(&preview), Some((1, 70)));

    // Another plane keeps them too. A cancelled measurement does not.
    let plane = preview.input(Input::Surface(PictureSurface::U));
    assert_eq!(drawn(&preview), Some((1, 70)));
    let mut chroma = output_picture(only(&plane).request_id, 1, None);
    chroma.header.options.surface = PictureSurface::U;
    let Some(info) = chroma.header.document_info.as_ref() else {
        unreachable!()
    };
    let Some(rect) = info.u else { unreachable!() };
    (chroma.header.frame_width, chroma.header.frame_height) = (rect.width, rect.height);
    preview.picture(chroma);
    preview.load_scope();
    assert!(preview.scope_running());
    assert_eq!(drawn(&preview), Some((1, 70)));
    preview.input(Input::CancelScope);
    assert_eq!(drawn(&preview), None);
    none(preview.load_scope());
}

#[test]
fn replacing_a_picture_retires_scope_work_and_never_promotes_partial_evidence() {
    use studio_domain::preview::scopes::SignalScope;
    let full = document_subject(7);
    let mut prefix = full.clone();
    let Subject::Document { digest, .. } = &mut prefix else {
        unreachable!()
    };
    digest.bytes = 100;
    let (mut preview, opening) = shown(prefix);
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let pending = preview.start_scope(PIXEL, None);
    assert_eq!(preview.scope_job(), Some(only(&pending).request_id));
    let resize = preview.input(Input::Resized {
        stage: PictureBox::clamped(320, 180),
        thumb: THUMB,
    });
    let replacement = only(&resize).request_id;
    assert!(!preview.scope_running());
    none(preview.input(Input::CancelScope));
    assert_eq!(preview.document_request_generation(), Some(replacement));
    preview.picture(output_picture(replacement, 0, None));
    assert!(!preview.waiting());

    let request = preview.start_scope(PIXEL, None);
    let Command::PictureScope {
        generation, query, ..
    } = &only(&request).command
    else {
        unreachable!()
    };
    let mut histogram = vec![0; 1024];
    histogram[64] = 1;
    preview.scope_answer(
        *generation,
        query,
        0,
        SignalScope {
            hdr: None,
            histogram,
            columns: vec![[64, 64]],
        },
    );
    assert!(preview.scope_partial());
    assert!(matches!(preview.scope_result(), Some((_, _, Ok(_)))));
    let mut analysis = crate::analysis::Analysis::new();
    analysis.input(crate::analysis::Input::Open(vec![abs("/clip.obu")]));
    let report = crate::investigation::offline::Report::capture(
        String::new(),
        &crate::investigation::Record::default(),
        &analysis,
        &preview,
        None,
        None,
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(report.text().contains("Partial source scan"));
    assert!(!report.text().contains("Histogram and column extrema"));
    let verified = preview.sync(stage(full));
    preview.picture(output_picture(only(&verified).request_id, 0, None));
    assert!(!preview.scope_partial());
    assert!(preview.scope_result().is_none());
}

#[test]
fn thumbnails_resume_after_both_cancel_controls_and_invalid_input() {
    let region = SampleRect {
        x: 0,
        y: 0,
        width: 16,
        height: 16,
    };
    for cancel in [Some(Input::CancelDecode), Some(Input::CancelScope), None] {
        let subject = document_subject(7);
        let (mut preview, opening) = shown(subject.clone());
        preview.picture(output_picture(only(&opening).request_id, 0, None));
        let effects = preview.start_scope(region, None);
        let id = only(&effects).request_id;
        none(preview.sync(Scene {
            stage: Some(subject),
            thumbs: vec![(1, source("next.y4m"))],
        }));
        assert_eq!(preview.scope_job(), Some(id));
        let effects = match cancel {
            Some(cancel) => preview.input(cancel),
            None => preview.start_scope(
                SampleRect {
                    height: 0,
                    ..region
                },
                None,
            ),
        };
        let [stop, poster] = effects.as_slice() else {
            unreachable!("Expected a stop before the queued thumbnail.")
        };
        assert_eq!(stop.request_id, id);
        assert!(matches!(stop.command, Command::StopPlayback));
        assert_eq!(requested(poster).3, THUMB);
        assert!(!preview.scope_running());
        if cancel.is_none() {
            assert!(matches!(preview.scope_result(), Some((_, _, Err(_)))));
        } else {
            assert!(preview.scope_result().is_none());
        }
        preview.picture(answer(poster));
        assert!(preview.thumbnail(1).is_some());
    }
}

#[test]
fn report_replay_refuses_changed_graphs_declarations_and_identity() {
    use crate::investigation::offline::ScopeLocation;
    use studio_domain::layers::{HdrField, LayerFact, LayerRow, LayerScope};
    use studio_domain::preview::scopes::SignalScope;
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let mut query = preview.scope_query().unwrap_or_else(|| unreachable!());
    query.region = SampleRect {
        x: 0,
        y: 0,
        width: 2,
        height: 1,
    };
    let mut data = SignalScope {
        hdr: Some(Box::new(LayerRow {
            origin: Some(22),
            scope: LayerScope::Extended { id: 0 },
            fact: LayerFact::Hdr {
                embedded: 0,
                temporal: 1,
                content_light: HdrField::Absent,
                mastering_display: HdrField::Absent,
            },
        })),
        histogram: vec![0; 1024],
        columns: vec![[16, 16], [1004, 1004]],
    };
    data.histogram[16] = 1;
    data.histogram[1004] = 1;
    let saved = ScopeLocation::new(query, LayerDecodeSelection::Default, &data)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut reversed = data.clone();
    reversed.columns.reverse();
    let mut missing = data.clone();
    missing.hdr = None;
    let mut other = data.clone();
    if let Some(row) = &mut other.hdr {
        row.origin = Some(21);
    }
    for page in [reversed, missing, other] {
        let request = preview.start_scope(query.region, Some(Box::new(saved.clone())));
        preview.scope_answer(only(&request).request_id, &query, 0, page);
        assert!(matches!(preview.scope_result(), Some((_, _, Err(_)))));
        assert!(!preview.scope_repeated());
    }
    let mut wrong = saved;
    wrong.query.output.ordinal = 1;
    none(preview.start_scope(query.region, Some(Box::new(wrong))));
    assert!(matches!(preview.scope_result(), Some((_, _, Err(_)))));
    query.region.x = u32::MAX;
    assert!(!valid_scope(&query));
}

/// The panel has no fields for an area. It measures what the user sees.
#[test]
fn the_shown_panel_measures_the_area_in_view_until_the_user_cancels() {
    #[track_caller]
    fn measured(effects: &[Effect]) -> SampleRect {
        let Command::PictureScope { query, .. } = &only(effects).command else {
            unreachable!("{effects:?}")
        };
        query.region
    }
    let decode = |preview: &mut Preview, effects: &[Effect]| {
        let picture = effects
            .iter()
            .find(|effect| matches!(effect.command, Command::Picture { .. }))
            .unwrap_or_else(|| unreachable!("no picture request: {effects:?}"));
        let (_, _, view, _) = requested(picture);
        let mut image = output_picture(picture.request_id, 0, None);
        image.header.view = view;
        preview.picture(image);
    };
    let resize = |preview: &mut Preview, width| {
        preview.input(Input::Resized {
            stage: PictureBox::clamped(width, 200),
            thumb: PictureBox::clamped(64, 36),
        })
    };
    let (mut preview, opening) = shown(document_subject(7));
    decode(&mut preview, &opening);
    let whole = measured(&preview.load_scope());
    assert_eq!((whole.x, whole.y), (0, 0));
    assert!(preview.load_scope().is_empty(), "one measurement runs");
    // The new size asks for the picture again, which stops the measurement.
    let resized = resize(&mut preview, 320);
    decode(&mut preview, &resized);
    assert_eq!(measured(&preview.load_scope()), whole, "it starts again");
    preview.input(Input::CancelScope);
    assert!(
        preview.load_scope().is_empty(),
        "a cancelled measurement waits for the user"
    );
    assert_eq!(measured(&preview.input(Input::MeasureScope)), whole);
    assert!(preview.input(Input::MeasureScope).is_empty());

    // A zoom measures the part in view, and the whole picture is one choice away.
    let zoomed = preview.input(Input::Zoom(4));
    decode(&mut preview, &zoomed);
    let part = measured(&preview.load_scope());
    assert!(part.x > 0 && part.width < whole.width, "{part:?}");
    assert_eq!(measured(&preview.input(Input::ScopeWhole(true))), whole);
    assert_eq!(measured(&preview.input(Input::ScopeWhole(false))), part);
}
