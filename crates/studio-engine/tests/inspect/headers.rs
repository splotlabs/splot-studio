// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c07-header-diff. The fixture recipe is in inspect/fixtures/README.md.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::headers::{
    FieldFact, FieldRelation, HEADER_SCHEMA, HeaderMatch, HeaderQuery, HeaderReport, HeaderRole,
    HeaderSource,
};
use studio_domain::compare::{AlignmentBasis, ComparisonSetup, Reference, Side, StreamInput};
use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, Event};
use studio_domain::syntax::{SYNTAX_SCHEMA, SyntaxValue};

use super::{Inspect, TestResult};

pub(super) fn query(
    engine: &mut Inspect,
    a: &Path,
    b: &Path,
) -> Result<HeaderQuery, Box<dyn Error>> {
    let stream = |path| StreamInput {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let mut setup = ComparisonSetup::new(Reference::Stream(stream(a)), stream(b));
    setup.grain = GrainPolicy::Skip;
    let mut scan = |document, path: &Path| -> Result<_, Box<dyn Error>> {
        let summary = engine.open(document, path)?;
        let scan = engine.next_id;
        let Event::AnalysisIdentityScanned {
            summary: identity, ..
        } = engine.ask(Command::AnalysisIdentityScan {
            document,
            grain: setup.grain,
            selection: LayerDecodeSelection::Default,
        })?
        else {
            return Err("Missing identity scan.".into());
        };
        assert_eq!(identity.completion, IdentityCompletion::Complete);
        assert!(identity.matches_structure);
        Ok((
            identity.codec_revision,
            HeaderSource {
                document,
                scan,
                digest: *summary.digest.ok_or("Missing digest.")?,
            },
        ))
    };
    let (codec_revision, a) = scan(1, a)?;
    let (revision, b) = scan(2, b)?;
    assert_eq!(codec_revision, revision);
    Ok(HeaderQuery {
        schema: HEADER_SCHEMA,
        syntax_schema: SYNTAX_SCHEMA,
        identity_schema: IDENTITY_SCHEMA,
        codec_revision,
        setup,
        a,
        b,
        anchor: Side::A,
        output: 1,
        role: HeaderRole::Sequence,
        first: 0,
    })
}

fn command(q: &HeaderQuery) -> Command {
    Command::CompareHeaders {
        query: Box::new(q.clone()),
    }
}

pub(super) fn compare(
    engine: &mut Inspect,
    q: &HeaderQuery,
) -> Result<HeaderReport, Box<dyn Error>> {
    match engine.ask(command(q))? {
        Event::HeadersCompared { report } => Ok(*report),
        event => Err(format!("Expected header comparison, received {event:?}").into()),
    }
}

fn reset_pair(dir: &Path, depth: u8) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let original = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../tests/fixtures/c01-reference-layout/c01-reference-layout-{depth}bit.ivf"
    ));
    let mut b = fs::read(original)?;
    let size = if depth == 8 { 218 } else { 441 };
    let mut a = b[..32 + size].to_vec();
    a[24..28].copy_from_slice(&5_u32.to_le_bytes());
    let mut at = 32;
    for tick in 1_u64..=4 {
        let len = u32::from_le_bytes(b[at..at + 4].try_into()?);
        b[at + 4..at + 12].copy_from_slice(&tick.to_le_bytes());
        at += 12 + usize::try_from(len)?;
    }
    assert_eq!(at, b.len());
    a.extend_from_slice(&b[32..]);
    let paths = (dir.join("reset.ivf"), dir.join("original.ivf"));
    fs::write(&paths.0, a)?;
    fs::write(&paths.1, b)?;
    Ok(paths)
}

#[test]
fn reset_matches_the_active_sequence_by_output_time_at_both_depths() -> TestResult {
    for (depth, shift, key) in [(8, 218, 78), (10, 441, 77)] {
        let dir = tempfile::tempdir()?;
        let (a, b) = reset_pair(dir.path(), depth)?;
        let mut engine = Inspect::spawn()?;
        let mut q = query(&mut engine, &a, &b)?;
        let report = compare(&mut engine, &q)?;
        let left = report.a.ok_or("Missing A")?;
        let right = report.b.ok_or("Missing B")?;
        assert_eq!(
            (left.entry.output_ordinal, right.entry.output_ordinal),
            (Some(1), Some(0))
        );
        assert_eq!((left.obu.packet, right.obu.packet), (Some(1), Some(0)));
        assert_eq!(
            (left.obu.header.offset, right.obu.header.offset),
            (47 + shift, 47)
        );
        let HeaderMatch::Matched { fields, .. } = report.result else {
            return Err("No match.".into());
        };
        let ty = fields
            .iter()
            .find(|f| f.name == "obu_type")
            .ok_or("Missing obu_type")?;
        assert_eq!(ty.relation, FieldRelation::Moved);
        for (fact, byte) in [(ty.a.as_ref(), 47 + shift), (ty.b.as_ref(), 47)] {
            assert!(
                matches!(fact, Some(FieldFact::Signaled(_, SyntaxValue::Unsigned(1), Some(span)))
                    if span.start.file_bit == 8 * byte + 1 && span.bit_len == 5)
            );
        }
        let trace = engine.next_id;
        assert!(matches!(
            engine.ask(Command::AnalysisSyntax {
                document: 1,
                element: left.element
            })?,
            Event::AnalysisSyntaxReady { .. }
        ));
        q.anchor = Side::B;
        q.output = 0;
        q.role = HeaderRole::Coded;
        let coded = compare(&mut engine, &q)?;
        let a = coded.a.ok_or("Missing A")?;
        let b = coded.b.ok_or("Missing B")?;
        assert_eq!((a.entry.coded_ordinal, b.entry.coded_ordinal), (1, 0));
        assert_eq!(
            (a.entry.coded_offset, b.entry.coded_offset),
            (key + shift, key)
        );
        assert_eq!(
            (a.obu.header.offset, b.obu.header.offset),
            (key + shift, key)
        );
        assert!(matches!(
            engine.ask(Command::AnalysisSyntaxPage {
                document: 1,
                trace,
                first: 0,
                count: 1
            })?,
            Event::AnalysisSyntaxPage { .. }
        ));
        q.anchor = Side::A;
        let unmatched = compare(&mut engine, &q)?;
        assert_eq!(unmatched.result, HeaderMatch::Unmatched);
        assert!(unmatched.a.is_some() && unmatched.b.is_none());
        q.setup.basis = AlignmentBasis::AssumedOffset { offset: 1 };
        q.output = 4;
        assert_eq!(compare(&mut engine, &q)?.result, HeaderMatch::Unmatched);
    }
    Ok(())
}

#[test]
fn a_shared_packet_requires_an_explicit_basis_and_uses_the_coded_link() -> TestResult {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/inspect/fixtures/syn-bridge-celu-64x64.ivf");
    let mut engine = Inspect::spawn()?;
    let mut q = query(&mut engine, &path, &path)?;
    assert!(matches!(
        compare(&mut engine, &q)?.result,
        HeaderMatch::Ambiguous(_)
    ));
    q.setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    q.role = HeaderRole::Coded;
    let report = compare(&mut engine, &q)?;
    let left = report.a.ok_or("Missing A")?;
    assert_eq!(left.obu.packet, Some(0));
    assert_eq!(left.entry.coded_ordinal, 2);
    assert_eq!(left.obu.header.offset, 90);
    assert_eq!(left.obu.header.offset, left.entry.coded_offset);
    assert_eq!(report.b, Some(left));
    Ok(())
}

#[test]
fn refusal_does_not_publish_stale_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (a, b) = reset_pair(dir.path(), 8)?;
    let mut engine = Inspect::spawn()?;
    let q = query(&mut engine, &a, &b)?;
    for change in 0..6 {
        let mut wrong = q.clone();
        match change {
            0 => wrong.schema += 1,
            1 => wrong.syntax_schema += 1,
            2 => wrong.identity_schema += 1,
            3 => wrong.a.scan += 1,
            4 => wrong.codec_revision.push('0'),
            _ => wrong.setup.grain = GrainPolicy::Apply,
        }
        assert!(matches!(
            engine.ask(command(&wrong))?,
            Event::HeaderComparisonFailed {
                code: AnalysisFailure::InvalidRequest,
                ..
            }
        ));
    }
    let mut stale = q.clone();
    stale.b.digest.bytes += 1;
    assert!(matches!(
        engine.ask(command(&stale))?,
        Event::HeaderComparisonFailed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ));
    #[cfg(unix)]
    {
        fs::write(&b, [1, 8])?;
        assert!(matches!(
            engine.ask(command(&q))?,
            Event::HeaderComparisonFailed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ));
    }
    engine.child.kill()?;
    engine.child.wait()?;
    assert!(engine.next().is_err());
    let mut restarted = Inspect::spawn()?;
    assert!(matches!(
        restarted.ask(command(&q))?,
        Event::HeaderComparisonFailed {
            code: AnalysisFailure::UnknownDocument,
            ..
        }
    ));
    Ok(())
}
