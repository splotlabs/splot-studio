// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Independent AVM expectations are in fixtures/README.md.

use super::{AnalysisFailure, Command, Event, Inspect, TestResult, failure, fs};
use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::references::ReferenceQuery;

const EIGHT: &[u8] = include_bytes!("fixtures/c16-closure-8.ivf");
const TEN: &[u8] = include_bytes!("fixtures/c16-closure-10.ivf");

fn query(coded_offset: u64) -> ReferenceQuery {
    ReferenceQuery {
        coded_offset,
        selection: LayerDecodeSelection::Default,
        generation: 7,
    }
}

fn request(query: ReferenceQuery) -> Command {
    Command::AnalysisExtraction { document: 1, query }
}

#[test]
fn the_complete_range_preserves_the_direct_target_and_inherited_timing() -> TestResult {
    for (bytes, headers, offsets) in [
        (EIGHT, [32, 205, 341], [82, 220, 356]),
        (TEN, [32, 552, 722], [83, 568, 737]),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("closure.ivf");
        let mut stream = bytes.to_vec();
        stream.extend_from_slice(&bytes[32..]);
        stream[24] = 6;
        let shift = bytes.len() - 32;
        for (i, header) in headers.into_iter().enumerate() {
            stream[shift + header + 4] = u8::try_from(i + 3)?;
        }
        fs::write(&path, &stream)?;
        let mut inspect = Inspect::spawn()?;
        let summary = inspect.open(1, &path)?;
        let source = summary.digest.as_deref().ok_or("Missing source digest")?;
        for (base, first) in [(0, 0), (shift as u64, 3)] {
            let query = query(base + offsets[2]);
            let Event::AnalysisExtractionReady { document: 1, plan } =
                inspect.ask(request(query))?
            else {
                return Err("Missing extraction plan".into());
            };
            assert!(plan.matches(query, source));
            assert_eq!(plan.codec_revision, env!("SPLOT_CODEC_REVISION"));
            assert_eq!(
                (plan.first, plan.sequence, plan.interpretation),
                (first, base + 47, Some(base + 70))
            );
            assert_eq!(plan.ivf_tick, Some((1, 30)));
            assert_eq!(plan.timing.map(|t| t.tick), Some((1, 30)));
            assert_eq!(plan.units.len(), 3);
            for (i, u) in plan.units.iter().enumerate() {
                let end = headers.get(i + 1).copied().unwrap_or(bytes.len());
                assert_eq!(u.payload, base + headers[i] as u64 + 12..base + end as u64);
                assert_eq!(
                    (u.coded, u.display, u.pts),
                    (base + offsets[i], base + offsets[i], Some(first + i as u64))
                );
                let mut candidates = u.candidates.clone();
                candidates.sort_unstable();
                assert_eq!(candidates, &offsets.map(|offset| offset + base)[..i]);
            }
        }
        assert_eq!(fs::read(&path)?, stream);
        let mut selected = query(offsets[2]);
        selected.selection = LayerDecodeSelection::OperatingPoint {
            scope: LayerScope::Global,
            set: 0,
            point: 0,
        };
        assert_eq!(
            failure(&inspect.ask(request(selected))?),
            Some(AnalysisFailure::Unsupported)
        );
        assert_eq!(
            failure(&inspect.ask(request(query(u64::MAX)))?),
            Some(AnalysisFailure::InvalidRequest)
        );
        #[cfg(not(windows))]
        {
            fs::write(&path, bytes)?;
            assert_eq!(
                failure(&inspect.ask(request(query(offsets[2])))?),
                Some(AnalysisFailure::SourceChanged)
            );
        }
    }
    Ok(())
}

#[test]
fn unresolved_context_or_a_malformed_target_has_no_plan() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut missing = [&EIGHT[..205], &EIGHT[341..]].concat();
    missing[24] = 2;
    missing[209] = 1;
    let mut truncated = EIGHT[..357].to_vec();
    truncated[341..345].copy_from_slice(&4u32.to_le_bytes());
    for (bytes, offset) in [
        (missing.as_slice(), 220),
        (truncated.as_slice(), 356),
        (include_bytes!("fixtures/syn-lcr-64x64.ivf").as_slice(), 47),
        (
            include_bytes!("fixtures/syn-xlayer3-7-global-lcr-10bit.obu").as_slice(),
            40,
        ),
        (
            include_bytes!("fixtures/syn-bridge-celu-64x64.ivf").as_slice(),
            85,
        ),
        (EIGHT, 355),
    ] {
        let path = dir.path().join("unsupported.av2");
        fs::write(&path, bytes)?;
        let mut inspect = Inspect::spawn()?;
        inspect.open(1, &path)?;
        let answer = inspect.ask(request(query(offset)))?;
        assert_eq!(
            failure(&answer),
            Some(AnalysisFailure::Unsupported),
            "{answer:?}"
        );
    }
    Ok(())
}
