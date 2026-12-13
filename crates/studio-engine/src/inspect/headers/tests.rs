// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::error::Error;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::thread;

use studio_domain::compare::headers::{FieldRelation, HeaderField};
use studio_domain::compare::{ComparisonSetup, Reference, StreamInput};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, read_event};
use studio_domain::syntax::{SyntaxStatus, SyntaxValue};

use super::*;
use crate::inspect::{Request, Shared, route, work};

type TestResult = Result<(), Box<dyn Error>>;

fn fixture() -> WirePath {
    WirePath::from_path(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/inspect/fixtures/syn-bridge-celu-64x64.ivf"),
    )
}

fn observed() -> Result<Observed, Refusal> {
    let mut doc = Document::open(&fixture(), &|| false)?;
    let digest = doc
        .summary()
        .digest
        .as_deref()
        .cloned()
        .ok_or_else(|| invalid("Missing digest."))?;
    let index = doc.begin_identity(1, GrainPolicy::Skip, LayerDecodeSelection::Default)?;
    let mut file = doc.open_evidence_source()?;
    index.scan(&mut file, Some(&digest), &|| false)?;
    let source = HeaderSource {
        document: 1,
        scan: 1,
        digest,
    };
    read(&mut doc, &source, 1, HeaderRole::Sequence, &|| false)
}

fn signal(name: &str, value: u64) -> SyntaxEvent {
    SyntaxEvent::Signaled {
        name: name.into(),
        descriptor: "f(8)".into(),
        value: SyntaxValue::Unsigned(value),
        span: None,
    }
}

fn trace(base: &Observed, events: Vec<SyntaxEvent>) -> Observed {
    let mut header = base.0.clone();
    header.syntax.retained_events = events.len() as u64;
    header.syntax.observed_elements = events.len() as u64;
    header.syntax.status = SyntaxStatus::Parsed;
    header.syntax.error = None;
    (header, events)
}

fn page(a: &Observed, b: &Observed, first: u32) -> Result<(bool, u32, Vec<HeaderField>), Refusal> {
    let HeaderMatch::Matched {
        complete,
        total,
        fields,
    } = fields::compare(a, b, first, &|| false)?
    else {
        return Err(invalid("Expected a field page."));
    };
    Ok((complete, total, fields))
}

#[test]
fn syntax_keys_keep_provenance_scope_and_capture_limits() -> Result<(), Refusal> {
    let base = observed()?;
    let item = |index| SyntaxEvent::LoopItem {
        name: "i".into(),
        index,
    };
    let inferred = SyntaxEvent::Absent {
        name: "flag".into(),
        condition: "enabled".into(),
        inferred: Some(SyntaxValue::Unsigned(0)),
    };
    let a = trace(
        &base,
        vec![
            item(1),
            signal("mode", 2),
            SyntaxEvent::ExitScope,
            item(0),
            signal("mode", 7),
            SyntaxEvent::ExitScope,
            inferred,
        ],
    );
    let b = trace(
        &base,
        vec![
            signal("flag", 0),
            item(0),
            signal("mode", 7),
            SyntaxEvent::ExitScope,
            item(1),
            signal("mode", 3),
            SyntaxEvent::ExitScope,
        ],
    );
    let (complete, total, rows) = page(&a, &b, 0)?;
    assert!(complete);
    assert_eq!(total, 3);
    assert_eq!(
        rows.iter().map(|r| r.relation).collect::<Vec<_>>(),
        [
            FieldRelation::Changed,
            FieldRelation::Same,
            FieldRelation::Changed
        ]
    );
    assert_eq!(page(&a, &b, 2)?.2, rows[2..]);
    assert!(page(&a, &b, 3).is_err());
    let mut partial = trace(&base, vec![signal("flag", 0), SyntaxEvent::UnknownScope]);
    let (complete, _, rows) = page(&a, &partial, 0)?;
    assert!(!complete);
    assert_eq!(rows[1].relation, FieldRelation::Unknown);
    partial.0.syntax.schema_version += 1;
    assert!(page(&a, &partial, 0).is_err());
    let repeated = trace(&base, vec![signal("flag", 0), signal("flag", 1)]);
    let (complete, _, rows) = page(&a, &repeated, 0)?;
    assert!(!complete);
    assert_eq!(rows[0].relation, FieldRelation::Ambiguous);
    Ok(())
}

#[test]
fn bounded_pages_do_not_compare_opaque_bytes_or_claim_complete_coverage() -> Result<(), Refusal> {
    let base = observed()?;
    let mut events: Vec<_> = (0..1000)
        .map(|i| signal(&format!("value_{i:04}"), 7))
        .collect();
    events.push(SyntaxEvent::Signaled {
        name: "bytes".into(),
        descriptor: "payload".into(),
        value: SyntaxValue::Bytes(4),
        span: None,
    });
    let mut a = trace(&base, events);
    a.0.syntax.elements_truncated = true;
    let (complete, total, rows) = page(&a, &a, 0)?;
    assert!(!complete);
    assert_eq!(total, 1001);
    assert!(rows.len() < 1001);
    assert_eq!(rows[0].relation, FieldRelation::Unknown);
    assert_eq!(page(&a, &a, 1000)?.2[0].name, "value_0999");
    let calls = std::cell::Cell::new(0);
    assert!(matches!(
        fields::compare(&a, &a, 0, &|| {
            calls.set(calls.get() + 1);
            calls.get() > 32
        }),
        Err(Refusal {
            code: AnalysisFailure::Cancelled,
            ..
        })
    ));
    Ok(())
}

#[test]
fn queued_cancellation_precedes_the_terminal_answer() -> TestResult {
    let shared = Shared::new(Vec::new());
    let (tx, rx) = sync_channel(2);
    let stream = StreamInput {
        path: fixture(),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let doc = Document::open(&fixture(), &|| false).map_err(|e| e.message)?;
    let digest = doc
        .summary()
        .digest
        .as_deref()
        .cloned()
        .ok_or("Missing digest.")?;
    let source = HeaderSource {
        document: 1,
        scan: 1,
        digest,
    };
    let query = HeaderQuery {
        schema: HEADER_SCHEMA,
        syntax_schema: SYNTAX_SCHEMA,
        identity_schema: IDENTITY_SCHEMA,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        setup: ComparisonSetup::new(Reference::Stream(stream.clone()), stream),
        a: source.clone(),
        b: source,
        anchor: Side::A,
        output: 0,
        role: HeaderRole::Coded,
        first: 0,
    };
    route(
        &shared,
        &tx,
        1,
        Command::CompareHeaders {
            query: Box::new(query),
        },
    );
    route(
        &shared,
        &tx,
        2,
        Command::CompareHeadersCancel { comparison: 1 },
    );
    tx.send((0, 0, Request::ReaderStopped))?;
    thread::scope(|scope| work(&rx, &tx, &shared, scope));
    let out = shared.out();
    let mut bytes = out.writer.as_slice();
    let (ack, _) = read_event(&mut bytes)?.ok_or("Missing cancel reply.")?;
    assert_eq!((ack.request_id, ack.body), (2, Event::CancelRequested));
    let (end, _) = read_event(&mut bytes)?.ok_or("Missing header reply.")?;
    assert_eq!(end.request_id, 1);
    assert!(matches!(
        end.body,
        Event::HeaderComparisonFailed {
            code: AnalysisFailure::Cancelled,
            ..
        }
    ));
    assert!(read_event(&mut bytes)?.is_none());
    Ok(())
}

#[test]
fn reordered_coding_and_redisplay_keep_their_own_header_roles() -> Result<(), Refusal> {
    // Synthetic identity records for equal displayed samples. A codes
    // output 1 last. B redisplays a frame coded before output 0.
    let base = observed()?;
    for depth in [8, 10] {
        let mut a = trace(&base, vec![signal("depth", depth), signal("mode", 2)]);
        let mut b = trace(&base, vec![signal("depth", depth), signal("mode", 3)]);
        a.0.entry.coded_ordinal = 2;
        a.0.entry.coded_offset = 90;
        a.0.entry.showing_offset = Some(90);
        b.0.entry.coded_ordinal = 0;
        b.0.entry.coded_offset = 51;
        b.0.entry.showing_offset = Some(105);
        assert_eq!(a.0.entry.output_ordinal, b.0.entry.output_ordinal);
        assert_eq!(HeaderRole::Coded.offset(&a.0.entry), Some(90));
        assert_eq!(HeaderRole::Coded.offset(&b.0.entry), Some(51));
        assert_eq!(HeaderRole::Showing.offset(&b.0.entry), Some(105));
        let (_, _, rows) = page(&a, &b, 0)?;
        assert_eq!(rows[0].relation, FieldRelation::Same);
        assert_eq!(rows[1].relation, FieldRelation::Changed);
    }
    Ok(())
}
