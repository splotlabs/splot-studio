// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The symbol list of the Entropy tab and the parts of a partial capture.

use studio_domain::blocks::{
    BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery, ENTROPY_SCHEMA,
    EntropyCoding, EntropyEvidence, EntropyState, EntropySymbol, MAX_ENTROPY_EVENTS,
    MICROBITS_PER_BIT,
};
use studio_domain::identity::DecodeLayers;

use super::super::entropy;
use super::*;

/// One-bit reads from the start of `query` to `end` of a scope of 60 reads.
fn reply(document: u64, query: BlockQuery, end: u64, window: u16) -> Event {
    let BlockEvidenceKind::Entropy { scope, start } = query.kind else {
        unreachable!("an entropy query")
    };
    let state = |ordinal: u64| EntropyState {
        range: 32768,
        value: window,
        max_bits: 80 - ordinal.cast_signed(),
        consumed_bits: ordinal,
    };
    let symbols = (start..end).map(|ordinal| EntropySymbol {
        ordinal,
        transform: None,
        syntax: Some(if ordinal % 2 == 0 { "sign" } else { "Golomb" }.to_owned()),
        context: None,
        coding: EntropyCoding::Bypass,
        value: 1,
        bypass_bits: Some(1),
        before: state(ordinal),
        after: state(ordinal + 1),
        normalization_bits: 0,
        cdf: None,
        cdf_after: None,
        estimated_microbits: Some(MICROBITS_PER_BIT),
        range: 0,
        interval: 0,
    });
    Event::AnalysisBlocksReady {
        document,
        evidence: Box::new(BlockEvidence {
            query,
            frame: Some(BlockFrame {
                coded_offset: 9,
                sequence_offset: 0,
                layers: DecodeLayers {
                    extended: 0,
                    embedded: 0,
                    temporal: 0,
                },
            }),
            replayed_through: 18,
            coverage: if end == 60 {
                BlockCoverage::Complete
            } else {
                BlockCoverage::Truncated
            },
            records: Vec::new(),
            coefficients: None,
            stages: Vec::new(),
            operation: None,
            entropy: Some(EntropyEvidence {
                schema: ENTROPY_SCHEMA,
                spec: "1.0.0".to_owned(),
                codec_revision: "a".repeat(40),
                scope,
                start,
                tile_payload_bytes: 10,
                end_ordinal: 60,
                symbols: symbols.collect(),
            }),
        }),
    }
}

#[test]
fn a_partial_capture_continues_only_from_its_own_last_symbol() {
    let (mut analysis, _) = held_pick::answered();
    let start = |query: BlockQuery| match query.kind {
        BlockEvidenceKind::Entropy { start, .. } => start,
        _ => unreachable!("an entropy query"),
    };
    let (request, document, query) =
        block_query(&analysis.input(Input::EvidenceView(entropy::TAB)));
    assert_eq!((start(query), query.max_events), (0, MAX_ENTROPY_EVENTS));
    analysis.event(request, reply(document, query, 50, 7));
    assert_eq!(analysis.entropy.rows.len(), 50);
    assert_eq!(analysis.entropy.next_start(), Some(50));

    // A part whose decoder state does not continue the first part.
    let (request, _, query) = block_query(&analysis.input(Input::Entropy(EntropyInput::ReadNext)));
    assert_eq!(start(query), 50);
    assert!(
        analysis.entropy.rows.is_empty(),
        "no symbols of another part"
    );
    analysis.event(request, reply(document, query, 60, 8));
    assert!(analysis.entropy.capture.is_none());
    assert!(analysis.entropy.notice.is_some());

    let (request, _, query) = block_query(&analysis.input(Input::Entropy(EntropyInput::Read)));
    analysis.event(request, reply(document, query, 50, 7));
    let (request, _, query) = block_query(&analysis.input(Input::Entropy(EntropyInput::ReadNext)));
    analysis.event(request, reply(document, query, 60, 7));
    assert_eq!(analysis.entropy.rows.len(), 10);
    assert_eq!(analysis.entropy.next_start(), None);
    let first = analysis.entropy.selected_symbol();
    assert_eq!(first.map(|symbol| symbol.ordinal), Some(50));
}

#[test]
fn filters_and_moves_keep_the_selected_symbol_in_the_list() {
    let (mut analysis, _) = held_pick::answered();
    let (request, document, query) =
        block_query(&analysis.input(Input::EvidenceView(entropy::TAB)));
    analysis.event(request, reply(document, query, 60, 7));
    for (input, listed, ordinal) in [
        (EntropyInput::Move(i32::MAX), 60, Some(59)),
        (EntropyInput::Move(-5), 60, Some(54)),
        (EntropyInput::Pick(60), 60, Some(54)),
        // The case of a name does not matter.
        (EntropyInput::Search(" GOLOMB ".into()), 30, Some(1)),
        (EntropyInput::Pick(29), 30, Some(59)),
        // Every value is 1. A number also finds an ordinal.
        (EntropyInput::Search("1".into()), 60, Some(0)),
        (EntropyInput::Search("59".into()), 1, Some(59)),
        (EntropyInput::Kind(1), 0, None),
        (EntropyInput::Move(1), 0, None),
        (EntropyInput::Search(String::new()), 0, None),
        (EntropyInput::Kind(2), 60, Some(0)),
    ] {
        let shown = analysis.entropy.reveal;
        analysis.input(Input::Entropy(input.clone()));
        assert_eq!(analysis.entropy.rows.len(), listed, "{input:?}");
        let selected = analysis.entropy.selected_symbol();
        assert_eq!(selected.map(|symbol| symbol.ordinal), ordinal, "{input:?}");
        if !matches!(input, EntropyInput::Pick(_)) {
            assert_ne!(analysis.entropy.reveal, shown, "{input:?}");
        }
    }
}
