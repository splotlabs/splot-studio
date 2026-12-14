// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c10-transform-derivation. Independent integer checks and AVM digests in fixtures/README.md.

use super::*;
use studio_domain::blocks::{BlockEvidence, DctEvidence, SampleOperation};
use studio_domain::protocol::{Envelope, ProtocolError, read_event, write_message};

const MONO: &[u8] = include_bytes!("../../fixtures/syn-2frame-intra-only-mono-16x16-q255.ivf");
pub(super) const DCT: &[u8] =
    include_bytes!("../../../preview/fixtures/syn-4frame-dct-adst-tools-off-200x104.ivf");
const MRL: &[u8] =
    include_bytes!("../../../preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf");

fn residual(
    bytes: &[u8],
    offset: u64,
    point: (u32, u32),
    result: i32,
) -> Result<BlockEvidence, Box<dyn Error>> {
    observed(
        bytes,
        offset,
        SamplePlane::Y,
        point,
        DecodeStage::Residual,
        result,
    )
}

#[test]
fn skipped_residual_has_no_transform() -> TestResult {
    for (bytes, offset, point, block) in [
        (MONO, 66, (1, 2), rect(0, 0, 16, 16)),
        (TEN, 7835, (133, 2), rect(132, 0, 4, 8)),
    ] {
        let reply = residual(bytes, offset, point, 0)?;
        assert_eq!(reply.stages[0].status, StageStatus::Skipped);
        assert_eq!(
            reply.operation.as_deref(),
            Some(&SampleOperation::SkippedResidual { block })
        );
        let mut bad = reply;
        bad.stages[0].samples[0] = 1;
        assert!(!bad.matches(bad.query));
    }
    Ok(())
}

fn grid(d: &DctEvidence, scan: &[u16], expected: &[(usize, [i32; 2])]) {
    assert_eq!(usize::from(d.eob), scan.len());
    assert_eq!(&d.scan[..scan.len()], scan);
    let actual: Vec<_> = d
        .coefficients
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, pair)| *pair != [0, 0])
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(d.quantization.denominator, 1);
    assert!(d.quantization.matrix.is_none());
}

#[test]
fn signed_ac_dc_and_rectangular_rescale_at_native_depth() -> TestResult {
    let weights = [64, 50, -35, -89, -64, 18, 83, 75];
    for (offset, y, value, scan, expected, rows) in [
        (
            11269,
            98,
            1,
            &[0, 8, 1, 16, 9, 2][..],
            &[(0, [1, 156]), (1, [-1, -156]), (2, [1, 156])][..],
            [29, 0],
        ),
        (15762, 98, 12, &[0][..], &[(0, [5, 780])][..], [390, 0]),
        (
            11269,
            2,
            12,
            &[0, 8][..],
            &[(0, [6, 936]), (8, [1, 156])][..],
            [331, 55],
        ),
    ] {
        let reply = residual(DCT, offset, (193, y), value)?;
        let Some(SampleOperation::Dct(d)) = reply.operation.as_deref() else {
            return Err("Missing 8-bit DCT".into());
        };
        let q = d.quantization;
        assert_eq!(
            (q.bit_depth, q.qindex, q.dc_quant, q.ac_quant),
            (8, 120, 1248, 1248)
        );
        grid(d, scan, expected);
        assert_eq!(d.rescale, y == 2);
        assert_eq!(d.shifts, [7, 11]);
        assert_eq!(
            d.block,
            if y == 2 {
                rect(192, 0, 8, 16)
            } else {
                rect(192, 96, 8, 8)
            }
        );
        assert_eq!(d.horizontal, [64, 75, 35, -18, -64, -89, -83, -50]);
        let vertical = if y == 2 {
            &[
                64, 80, 50, 9, -35, -70, -89, -87, -64, -26, 18, 57, 83, 90, 75, 43,
            ][..]
        } else {
            &weights[..]
        };
        for (i, &w) in vertical.iter().enumerate() {
            assert_eq!(d.vertical[i], [rows.get(i).copied().unwrap_or(0), w]);
        }
    }
    for (y, value, scan, expected, rows) in [
        (34, -14, &[0][..], &[(0, [-1, -624])][..], [-220, 0]),
        (
            58,
            3,
            &[0, 4][..],
            &[(0, [1, 624]), (4, [-1, -624])][..],
            [221, -220],
        ),
    ] {
        let reply = residual(MRL, 62, (65, y), value)?;
        let Some(SampleOperation::Dct(d)) = reply.operation.as_deref() else {
            return Err("Missing 10-bit DCT".into());
        };
        let q = d.quantization;
        assert_eq!(
            (q.bit_depth, q.qindex, q.dc_quant, q.ac_quant),
            (10, 168, 4992, 4992)
        );
        grid(d, scan, expected);
        assert!(d.rescale);
        assert_eq!(d.shifts, [7, 10]);
        assert_eq!(d.block, rect(64, y - 2, 4, 8));
        assert_eq!(d.horizontal, [64, 35, -64, -83]);
        for (i, w) in weights.into_iter().enumerate() {
            assert_eq!(d.vertical[i], [rows.get(i).copied().unwrap_or(0), w]);
        }
    }
    Ok(())
}

#[test]
fn capture_preserves_avm_output_with_and_without_threads() -> TestResult {
    for (bytes, offset, x, y, digest) in [
        (
            MONO,
            66,
            1,
            2,
            "0dc50ed6e41c0a4d3eaa8c5a1e850607fd4bf2042596439f6112369e90f58364",
        ),
        (
            DCT,
            11269,
            193,
            98,
            "221059f99854e58c027ffd228f7e15d2af4ee969d660e58e51915392340b9b5d",
        ),
        (
            MRL,
            62,
            65,
            58,
            "1d03e5c85f4542facb672568ae893e8c80194f322f9ccac111e128fccd1882c1",
        ),
        (
            TEN,
            7835,
            133,
            2,
            "88ed1eec0b69461416d840c759eaf37570b283d3c02ed18c482aa1a75a4f1a9f",
        ),
    ] {
        let settings = DecoderSettings::default().with_threads(ThreadCount::from(1));
        let plain = decode(Decoder::new(settings)?, bytes)?;
        assert_eq!(hex(Sha256::digest(&plain))?, digest);
        for threads in [1, 4] {
            let req = BlockEvidenceRequest::new(
                move |coded| coded.user_data + coded.offset.get() == offset,
                None,
                1,
                8612,
            )
            .with_residual_sample(PlaneId::Y, x, y)?;
            let (decoder, observer) = Decoder::new_with_block_evidence(
                settings.with_threads(ThreadCount::from(threads)),
                req,
            )?;
            assert_eq!(decode(decoder, bytes)?, plain);
            let report = observer.take().ok_or("Missing report")?;
            assert_eq!(report.status, BlockEvidenceStatus::Complete);
            assert!(report.residual.is_some());
        }
    }
    Ok(())
}

#[test]
fn unsupported_transform_and_chroma_have_no_luma_derivation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tiles.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let mut tile = StageTile {
        capture: StageRegion {
            stage: DecodeStage::Residual,
            region: rect(1, 2, 1, 1),
            ..probe(&mut engine, &path, 60, SamplePlane::Y)?
        },
        index: 0,
        explain: true,
    };
    let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(Command::AnalysisStageTile {
        tile: Box::new(tile.clone()),
    })?
    else {
        return Err("Missing operation coverage".into());
    };
    assert_eq!(
        tile.samples(&evidence),
        Err(TileError::Incomplete(BlockCoverage::Unavailable))
    );
    assert!(evidence.operation.is_none() && evidence.stages.is_empty());
    for plane in [SamplePlane::U, SamplePlane::V] {
        tile.capture.plane = plane;
        assert!(tile.query().is_none());
    }
    Ok(())
}

#[test]
fn invalid_operation_cannot_complete_a_reply() -> TestResult {
    let original = residual(MRL, 62, (65, 58), 3)?;
    for case in 0..15 {
        let mut reply = original.clone();
        let Some(SampleOperation::Dct(d)) = reply.operation.as_deref_mut() else {
            return Err("Missing DCT".into());
        };
        match case {
            0 => d.scan[1] = 0,
            1 => d.block.x = u32::MAX,
            2 => d.block.width = 64,
            3 => d.coefficients.clear(),
            4 => d.quantization.bit_depth = 8,
            5 => d.shifts[1] = 0,
            6 => d.vertical[0][0] = i32::MAX,
            7 => d.horizontal.clear(),
            8 => reply.query.max_bytes = 32,
            9 => reply.coverage = BlockCoverage::Cancelled,
            10 => reply.operation = None,
            11 => d.eob = 3,
            12 => reply.stages[0].bit_depth = 25,
            13 => reply.stages[0].bit_depth = u8::MAX,
            _ => {
                reply.query.kind = BlockEvidenceKind::Stages(match original.query.kind {
                    BlockEvidenceKind::Explain(scope, _) => scope,
                    _ => unreachable!(),
                });
            }
        }
        assert!(!reply.matches(reply.query));
        let mut wire = vec![];
        write_message(
            &mut wire,
            &Envelope::new(
                1,
                Event::AnalysisBlocksReady {
                    document: 1,
                    evidence: Box::new(reply),
                },
            ),
        )?;
        assert!(matches!(
            read_event(&mut wire.as_slice()),
            Err(ProtocolError::InvalidStageSamples)
        ));
    }
    Ok(())
}
