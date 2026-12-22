// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::layers::{LayerDecodeSelection, LayerEvidence, LayerFact, LayerRow, LayerScope};

use super::{Command, Effect, Event, Input, LayerInput, doc, opened};

#[test]
fn a_cancelled_layer_read_cannot_replace_the_new_anchor() {
    let (mut analysis, engine) = opened(4);
    let selected = analysis.input(Input::RowClicked(0));
    engine.settle(&mut analysis, selected);
    let first = analysis.input(Input::EvidenceView(3));
    let inspection = layer_request(&first, 0);

    let moved = analysis.input(Input::RowClicked(2));
    assert!(moved.iter().any(|effect| matches!(
        effect.command,
        Command::AnalysisCancelLayers {
            document: 1,
            inspection: cancelled
        } if cancelled == inspection
    )));
    assert!(
        moved
            .iter()
            .all(|effect| !matches!(effect.command, Command::AnalysisLayers { .. })),
        "the first read has yet to finish"
    );
    engine.settle(&mut analysis, moved);

    // A successful result can race the cancel acknowledgement.
    let current = analysis.event(inspection, ready(1, 0, 1));
    assert!(doc(&analysis).layers.current.is_none());
    let current_id = layer_request(&current, 2);
    assert_eq!(analysis.event(current_id, ready(2, 2, 19)), Vec::new());
    assert!(doc(&analysis).layers.current.is_none());
    assert_eq!(analysis.event(current_id, ready(1, 2, 19)), Vec::new());
    assert_eq!(
        doc(&analysis)
            .layers
            .current
            .as_ref()
            .map(|page| page.evidence.offset),
        Some(19)
    );
    assert_eq!(analysis.event(inspection, ready(1, 0, 1)), Vec::new());
    assert_eq!(
        doc(&analysis)
            .layers
            .current
            .as_ref()
            .map(|page| page.evidence.offset),
        Some(19)
    );
}

/// The point of the operating-point set 0 that a record declares.
fn point(point: u8) -> LayerDecodeSelection {
    LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point,
    }
}

#[test]
fn another_request_keeps_the_selected_record() {
    let (mut analysis, engine) = opened(4);
    let selected = analysis.input(Input::RowClicked(0));
    engine.settle(&mut analysis, selected);
    let mut read = analysis.input(Input::EvidenceView(3));
    // Each step: the request, its operating points, the record that is then
    // selected, and the next input.
    let decode = |at| Input::Layer(LayerInput::Decode(at));
    let steps = [
        (
            LayerDecodeSelection::Default,
            vec![0, 1, 2, 3],
            0,
            Input::Layer(LayerInput::Select(2)),
        ),
        (LayerDecodeSelection::Default, vec![], 2, decode(2)),
        (
            point(2),
            vec![9, 8, 0, 1, 2],
            4,
            Input::Layer(LayerInput::DecodeDefault),
        ),
        (LayerDecodeSelection::Default, vec![0, 2], 1, decode(0)),
        (
            point(0),
            vec![0],
            0,
            Input::Layer(LayerInput::DecodeDefault),
        ),
    ];
    for (selection, points, record, next) in steps {
        if !points.is_empty() {
            answer(&mut analysis, &read, selection, &points);
        }
        let layers = &doc(&analysis).layers;
        assert_eq!(layers.record, record, "{points:?}");
        let rows = layers.current.as_ref().map_or(0, |page| page.rows.len());
        assert!(record < rows, "{points:?}");
        read = analysis.input(next);
    }
}

/// Answers a read of the layers with one record for each operating point.
fn answer(
    analysis: &mut super::Analysis,
    read: &[Effect],
    selection: LayerDecodeSelection,
    points: &[u8],
) {
    let request = |effects: &[Effect], wanted: fn(&Command) -> bool| {
        let found = effects.iter().find(|effect| wanted(&effect.command));
        found.map_or_else(|| unreachable!("no layer read"), |effect| effect.request_id)
    };
    let inspection = request(read, |c| matches!(c, Command::AnalysisLayers { .. }));
    let mut first = ready(1, 0, 1);
    if let Event::AnalysisLayersReady {
        evidence, total, ..
    } = &mut first
    {
        evidence.selection = selection;
        *total = points.len() as u64;
    }
    let page = analysis.event(inspection, first);
    let page = request(&page, |c| matches!(c, Command::AnalysisLayerPage { .. }));
    let rows = points.iter().map(|point| LayerRow {
        scope: LayerScope::Global,
        origin: Some(u64::from(*point)),
        fact: LayerFact::OperatingPoint {
            set: 0,
            point: Some(*point),
            reset: false,
            xlayer_map: None,
            profiles: Vec::new(),
            layers: Vec::new(),
            layer_info_mode: None,
            priority: None,
            intent: None,
            reserved: None,
        },
    });
    let answer = Event::AnalysisLayerPage {
        document: 1,
        inspection,
        first: 0,
        total: points.len() as u64,
        rows: rows.collect(),
    };
    assert_eq!(analysis.event(page, answer), Vec::new());
}

pub(super) fn layer_request(effects: &[Effect], element: u64) -> u64 {
    effects
        .iter()
        .find_map(|effect| {
            matches!(effect.command, Command::AnalysisLayers {
            document: 1,
            element: selected,
            selection: LayerDecodeSelection::Default,
        } if selected == element)
            .then_some(effect.request_id)
        })
        .unwrap_or_else(|| unreachable!("expected layer inspection for element {element}"))
}

pub(super) fn ready(document: u64, element: u64, offset: u64) -> Event {
    Event::AnalysisLayersReady {
        document,
        evidence: Box::new(LayerEvidence {
            element,
            offset,
            temporal_unit: Some(0),
            selection: LayerDecodeSelection::Default,
            membership_reason: None,
            metadata_complete: true,
            catalog_limited: false,
        }),
        total: 0,
    }
}
