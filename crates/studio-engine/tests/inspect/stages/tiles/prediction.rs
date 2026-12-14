// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c10-prediction-derivation. Values from AVM output and the integer checks in fixtures/README.md.

use std::{error::Error, fs};

use studio_domain::blocks::{BlockEvidence, BlockVector, PredictionOperation};
use studio_domain::protocol::{
    Envelope, ProtocolError, read_event, read_message, write_inspect_event, write_message,
};

use super::{
    AnalysisFailure, BlockCoverage, Command, DecodeStage, Event, Inspect, SamplePlane, StageRegion,
    StageTile, TEN, TestResult, TileError, failure, probe, rect,
};

const LEFT: &[u8] = include_bytes!("../../fixtures/syn-2sb-intra-128x64-q80.ivf");
const LEFT_TEN: &[u8] = include_bytes!("../../fixtures/syn-2sb-intra-128x64-10bit-q80.ivf");
const ABOVE: &[u8] = include_bytes!("../../fixtures/syn-2sbcol-intra-64x128-q80.ivf");
const SUBPEL: &[u8] = include_bytes!("../../fixtures/syn-2frame-subpel-inter-64x64.ivf");

fn observed(
    bytes: &[u8],
    offset: u64,
    plane: SamplePlane,
    x: u32,
    y: u32,
    expected: i32,
) -> Result<BlockEvidence, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    fs::write(&path, bytes)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, offset, plane)?;
    let mut tile = StageTile {
        capture: StageRegion {
            stage: DecodeStage::Prediction,
            region: rect(x, y, 1, 1),
            ..capture
        },
        index: 0,
        explain: false,
    };
    for explain in [false, true] {
        tile.explain = explain;
        let Event::AnalysisBlocksReady { evidence, .. } =
            engine.ask(Command::AnalysisStageTile {
                tile: Box::new(tile.clone()),
            })?
        else {
            return Err("Missing prediction sample".into());
        };
        let stage = tile.samples(&evidence)?;
        assert_eq!(stage.sample(x, y), Some(expected));
        assert_eq!(evidence.prediction.is_some(), explain);
        if explain {
            tile.capture.frame.layers.temporal ^= 1;
            assert_eq!(tile.samples(&evidence), Err(TileError::Mismatch));
            return Ok(*evidence);
        }
    }
    Err("No explanation".into())
}

#[test]
fn single_edge_dc_preserves_all_native_reads() -> TestResult {
    use SamplePlane::{U, Y};
    for (bytes, plane, x, y, shift, value, depth) in [
        (LEFT, Y, 64, 0, 6, 80, 8),
        (LEFT_TEN, Y, 64, 0, 6, 400, 10),
        (LEFT_TEN, U, 32, 0, 5, 472, 10),
        (ABOVE, Y, 9, 67, 6, 80, 8),
    ] {
        let reply = observed(bytes, 60, plane, x, y, value)?;
        assert_eq!(reply.stages[0].bit_depth, depth);
        let p = reply.prediction.ok_or("Missing edge")?;
        assert_eq!(
            p.operation,
            if y == 0 {
                PredictionOperation::DcLeft { shift }
            } else {
                PredictionOperation::DcAbove { shift }
            }
        );
        assert_eq!(p.operands.len(), 1 << shift);
        for (i, o) in (0..).zip(&p.operands) {
            assert_eq!((o.x, o.y), if y == 0 { (x - 1, i) } else { (i, 63) });
            assert_eq!(i32::from(o.value), value);
        }
    }
    Ok(())
}

#[test]
fn horizontal_filter_preserves_border_extension_and_422_precision() -> TestResult {
    let sharp = [-4, 12, -24, 80, 80, -24, 12, -4];
    for (bytes, offset, plane, x, y, cols, values, coefficients, arithmetic) in [
        (
            SUBPEL,
            101,
            SamplePlane::Y,
            1,
            1,
            &[0, 0, 0, 0, 1, 2, 3, 4][..],
            &[167, 167, 167, 167, 167, 167, 167, 166][..],
            &sharp[..],
            [21380, 2673, 167],
        ),
        (
            SUBPEL,
            101,
            SamplePlane::Y,
            16,
            0,
            &[12, 13, 14, 15, 16, 17, 18, 19],
            &[159, 159, 157, 157, 154, 154, 151, 151],
            &sharp,
            [19896, 2487, 155],
        ),
        (
            TEN,
            7835,
            SamplePlane::U,
            0,
            64,
            &[0, 1, 2, 3, 4, 5],
            &[425, 438, 439, 465, 484, 399],
            &[-2, 14, 52, 52, 14, -2],
            [58268, 7284, 455],
        ),
    ] {
        let reply = observed(bytes, offset, plane, x, y, arithmetic[2])?;
        let p = reply.prediction.ok_or("Missing reads")?;
        let chroma = plane == SamplePlane::U;
        assert_eq!(
            p.operation,
            PredictionOperation::Horizontal {
                list_index: 0,
                slot: 0,
                vector: BlockVector {
                    row: 0,
                    col: if chroma { 40 } else { -4 }
                },
                interpolation: if chroma {
                    "EightTapSmooth"
                } else {
                    "EightTapSharp"
                }
                .into(),
                origin: if chroma { [0, 64] } else { [-4, 0] },
                phase: 8,
                weights: coefficients.to_vec(),
                shifts: [3, 11],
            }
        );
        let mut sum = 0;
        for (i, o) in p.operands.iter().enumerate() {
            assert_eq!((o.x, o.y, o.value), (cols[i], y, values[i]));
            sum += i32::from(o.value) * coefficients[i];
        }
        let h = (sum + 4) >> 3;
        assert_eq!([sum, h, (h * 128 + 1024) >> 11], arithmetic);
    }
    Ok(())
}

#[test]
fn incomplete_operations_cannot_supply_a_derivation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("subpel.ivf");
    fs::write(&path, SUBPEL)?;
    let mut engine = Inspect::spawn()?;
    let mut tile = StageTile {
        capture: StageRegion {
            stage: DecodeStage::Prediction,
            region: rect(1, 1, 1, 1),
            ..probe(&mut engine, &path, 101, SamplePlane::Y)?
        },
        index: 0,
        explain: true,
    };
    let unbound = engine.ask(Command::AnalysisBlocks {
        document: 1,
        query: tile.query().ok_or("Missing query")?,
    })?;
    assert_eq!(failure(&unbound), Some(AnalysisFailure::InvalidRequest));
    let request = |tile| Command::AnalysisStageTile {
        tile: Box::new(tile),
    };
    let mut wrong_codec = tile.clone();
    wrong_codec.capture.codec_revision.push('0');
    let mut wrong_source = tile.clone();
    wrong_source.capture.digest.sha256.push('0');
    for stale in [wrong_codec, wrong_source] {
        let invalid = engine.ask(request(stale))?;
        assert_eq!(failure(&invalid), Some(AnalysisFailure::InvalidRequest));
    }

    tile.capture.frame = probe(&mut Inspect::spawn()?, &path, 70, SamplePlane::Y)?.frame;
    let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(request(tile.clone()))? else {
        return Err("Missing coverage".into());
    };
    assert_eq!(evidence.coverage, BlockCoverage::Unavailable);
    assert!(evidence.prediction.is_none() && evidence.stages.is_empty());

    // Remove the access frame. Retain the delimiter, sequence and inter OBU.
    let mut data = SUBPEL[..69].to_vec();
    data.extend_from_slice(&SUBPEL[100..]);
    data[24..28].copy_from_slice(&1u32.to_le_bytes());
    data[32..36].copy_from_slice(&36u32.to_le_bytes());
    let path = dir.path().join("missing.ivf");
    fs::write(&path, data)?;
    let mut missing = Inspect::spawn()?;
    tile.capture.digest = *missing.open(1, &path)?.digest.ok_or("Missing digest")?;
    let reply = missing.ask(request(tile))?;
    assert_eq!(
        failure(&reply),
        Some(AnalysisFailure::Unsupported),
        "{reply:?}"
    );
    Ok(())
}

#[test]
fn protocol_bounds_binary_reads_and_rejects_malformed_operations() -> TestResult {
    let original = observed(SUBPEL, 101, SamplePlane::Y, 1, 1, 167)?;
    let envelope = |e| {
        Envelope::new(
            1,
            Event::AnalysisBlocksReady {
                document: 1,
                evidence: Box::new(e),
            },
        )
    };
    let reply = envelope(original.clone());
    let mut bytes = vec![];
    write_inspect_event(&mut bytes, &reply)?;
    let mut raw = bytes.as_slice();
    let Event::AnalysisBlocksReady { evidence, .. } =
        read_message::<Event>(&mut raw)?.ok_or("Header")?.body
    else {
        unreachable!()
    };
    assert!(
        evidence
            .prediction
            .ok_or("Missing metadata")?
            .operands
            .iter()
            .all(|o| o.value == 0)
    );
    assert_eq!(raw.len(), 4 + 8 * 2);
    assert_eq!(read_event(&mut bytes.as_slice())?.ok_or("Reply")?.0, reply);
    bytes.pop();
    assert!(matches!(
        read_event(&mut bytes.as_slice()),
        Err(ProtocolError::Truncated)
    ));
    bytes.push(255);
    assert!(matches!(
        read_event(&mut bytes.as_slice()),
        Err(ProtocolError::InvalidStageSamples)
    ));
    for case in 0..10 {
        let mut invalid = original.clone();
        let p = invalid.prediction.as_mut().ok_or("Missing operation")?;
        let PredictionOperation::Horizontal {
            phase,
            shifts,
            weights,
            ..
        } = &mut p.operation
        else {
            unreachable!()
        };
        match case {
            0 => {
                p.operands.pop();
            }
            1 => p.operands[0].x = u32::MAX,
            2 => *phase = 0,
            3 => shifts[0] = 32,
            4 => weights[0] = i32::MAX,
            5 => invalid.prediction = None,
            6 => invalid.coverage = BlockCoverage::Truncated,
            7 => invalid.query.max_bytes = 4,
            8 => invalid.stages[0].stage = DecodeStage::Reference,
            _ => invalid.stages[0].bit_depth = 32,
        }
        let mut out = vec![];
        let malformed = envelope(invalid);
        assert!(matches!(
            write_inspect_event(&mut out, &malformed),
            Err(ProtocolError::InvalidStageSamples)
        ));
        assert_eq!(out, [] as [u8; 0]);
        write_message(&mut out, &malformed)?;
        assert!(matches!(
            read_event(&mut out.as_slice()),
            Err(ProtocolError::InvalidStageSamples)
        ));
    }
    Ok(())
}
