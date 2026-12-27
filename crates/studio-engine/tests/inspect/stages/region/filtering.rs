// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c10-filter-derivation. The fixture notes give the independent arithmetic.

use super::super::GRAIN;
use super::residual::DCT;
use super::*;
use DecodeStage::{Ccso, Reconstruction};
use studio_domain::blocks::{BlockEvidence, CcsoBranch, ResidualInput, SampleOperation};
use studio_domain::preview::SamplePlane::{U, V, Y};
use studio_domain::protocol::{
    Envelope, ProtocolError, read_event, write_inspect_event, write_message,
};

const MULTI: &[u8] = include_bytes!("../../fixtures/syn-bru-multitile-256x128-q220.ivf");
const BRU: &[u8] = include_bytes!("../../fixtures/syn-bru-444-256x128-q220.ivf");
const D45: &[u8] = include_bytes!("../../fixtures/syn-d45-mono-intra-64x64-10bit-q128.ivf");
const INACTIVE: &[u8] = include_bytes!("../../fixtures/syn-bru-inactive-frame-128x64-q220.ivf");

#[test]
fn clipping_at_both_native_limits() -> TestResult {
    for (bytes, offset, point, prediction, value, result) in [
        (DCT, 11269, (95, 22), 48, -49, 0),
        (DCT, 11269, (113, 51), 44, -44, 0),
        (DCT, 11269, (103, 7), 100, -99, 1),
        (MULTI, 2763, (17, 31), 232, 22, 254),
        (MULTI, 2763, (27, 31), 233, 22, 255),
        (BRU, 3099, (29, 24), 224, 32, 255),
        (TEN, 10422, (63, 50), 439, -440, 0),
        (TEN, 10422, (106, 22), 682, -682, 0),
        (TEN, 7835, (65, 56), 659, -658, 1),
        (D45, 59, (30, 0), 511, 511, 1022),
        (D45, 59, (62, 2), 511, 512, 1023),
        (D45, 59, (28, 0), 511, 513, 1023),
    ] {
        let reply = observed(bytes, offset, Y, point, Reconstruction, result)?;
        assert_eq!(
            reply.operation.as_deref(),
            Some(&SampleOperation::Reconstruction {
                prediction,
                residual: ResidualInput::Applied { value }
            })
        );
        assert_eq!(reply.query.max_bytes, 36);
    }
    Ok(())
}

#[test]
fn skipped_residual_preserves_prediction() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("skipped.ivf");
    fs::write(&path, TEN)?;
    let scope = probe(&mut Inspect::spawn()?, &path, 7835, Y)?;
    let stages = oracle(TEN, &scope)?;
    let prediction = stages
        .iter()
        .find(|s| s.stage == NativeStage::Prediction)
        .ok_or("Missing prediction")?;
    assert_eq!(prediction.samples[2 * 134 + 133], 157);
    let reply = observed(TEN, 7835, Y, (133, 2), Reconstruction, 157)?;
    assert_eq!(
        reply.operation.as_deref(),
        Some(&SampleOperation::Reconstruction {
            prediction: 157,
            residual: ResidualInput::Skipped
        })
    );
    Ok(())
}

#[test]
fn calculations_preserve_avm_output_at_one_and_four_threads() -> TestResult {
    for (bytes, offset, plane, x, y, stage, digest) in [
        (
            BRU,
            3099,
            PlaneId::Y,
            29,
            24,
            Reconstruction,
            "20a0dc98a3d39918c2c9cf7b1f7ad027295d22c6d7fd761b596f5d38035d2bd8",
        ),
        (
            MULTI,
            2763,
            PlaneId::Y,
            17,
            31,
            Reconstruction,
            "afea85d157acefb732b8613d5beed9549865e160dd8d433d0e63f433c4eb2626",
        ),
        (
            D45,
            59,
            PlaneId::Y,
            28,
            0,
            Reconstruction,
            "2efc7a2cdb39694755fb06ff31e70bc06b5711e26196d5a756daad43e546d6cc",
        ),
        (
            TEN,
            7835,
            PlaneId::Y,
            127,
            50,
            Ccso,
            "88ed1eec0b69461416d840c759eaf37570b283d3c02ed18c482aa1a75a4f1a9f",
        ),
        (
            GDF,
            74,
            PlaneId::U,
            0,
            0,
            Ccso,
            "04c960d34206732f75c761f8981109d281e15ae008b64fd203ee56b210a04d63",
        ),
    ] {
        let settings = DecoderSettings::default().with_threads(ThreadCount::from(1));
        let plain = decode(Decoder::new(settings)?, bytes)?;
        assert_eq!(hex(Sha256::digest(&plain))?, digest);
        let mut first = None;
        for threads in [1, 4] {
            let req = BlockEvidenceRequest::new(
                move |coded| coded.user_data + coded.offset.get() == offset,
                None,
                1,
                36,
            );
            let request = match stage {
                Reconstruction => req.with_reconstruction_sample(plane, x, y)?,
                Ccso => req.with_ccso_sample(plane, x, y)?,
                _ => unreachable!(),
            };
            let (decoder, observer) = Decoder::new_with_block_evidence(
                settings.with_threads(ThreadCount::from(threads)),
                request,
            )?;
            assert_eq!(decode(decoder, bytes)?, plain);
            let calculation = observer
                .take()
                .and_then(|r| r.calculation)
                .ok_or("Missing operation")?;
            assert_eq!(calculation, *first.get_or_insert(calculation));
        }
    }
    Ok(())
}

#[test]
fn edge_lookups_use_deblocked_luma_and_post_cdef_input() -> TestResult {
    for (
        bytes,
        offset,
        plane,
        point,
        input,
        result,
        reads,
        step,
        shift,
        intervals,
        classes,
        band,
        index,
        delta,
    ) in [
        (
            GDF,
            74,
            U,
            (0, 0),
            117,
            117,
            [(0, 0, 104), (1, 0, 106), (0, 1, 104)],
            40,
            8,
            3,
            [1, 1],
            0,
            4,
            0,
        ),
        (
            TEN,
            7835,
            Y,
            (127, 50),
            916,
            895,
            [(127, 50, 935), (127, 49, 827), (127, 51, 939)],
            48,
            9,
            3,
            [0, 1],
            1,
            3,
            -21,
        ),
        (
            TEN,
            7835,
            U,
            (0, 0),
            333,
            330,
            [(0, 0, 215), (0, 0, 215), (0, 1, 179)],
            48,
            7,
            2,
            [1, 1],
            1,
            25,
            -3,
        ),
        (
            TEN,
            73,
            U,
            (16, 16),
            709,
            709,
            [(32, 16, 749), (32, 15, 731), (32, 17, 779)],
            48,
            7,
            3,
            [1, 1],
            5,
            37,
            0,
        ),
    ] {
        let reply = observed(bytes, offset, plane, point, Ccso, result)?;
        let Some(SampleOperation::Ccso {
            input: sample,
            branch: CcsoBranch::Applied(t),
        }) = reply.operation.as_deref()
        else {
            return Err("Missing CCSO lookup".into());
        };
        assert_eq!(reply.stages[0].status, StageStatus::Applied);
        assert_eq!(*sample, input);
        assert_eq!(t.luma.map(|s| (s.x, s.y, s.value)), reads);
        assert_eq!(
            (t.quant_step, t.band_shift, t.intervals),
            (step, shift, intervals)
        );
        assert_eq!(t.classes(), Some((classes, band)));
        assert_eq!((t.index, t.offset), (index, delta));
    }
    Ok(())
}

#[test]
fn chroma_reads_must_follow_the_selected_sequence_layout() -> TestResult {
    let source = observed(TEN, 73, U, (16, 16), Ccso, 709)?;
    for case in 0..4 {
        let mut reply = source.clone();
        let Some(SampleOperation::Ccso {
            branch: CcsoBranch::Applied(t),
            ..
        }) = reply.operation.as_deref_mut()
        else {
            unreachable!()
        };
        assert_eq!(t.subsampling, [true, false]);
        match case {
            // Keep the relative tap geometry and values. Only the mapping changes.
            0 => t.luma.iter_mut().for_each(|s| s.x -= 16),
            1 => t.luma.iter_mut().for_each(|s| s.y += 16),
            2 => t.subsampling = [false, true],
            _ => reply.stages[0].bit_depth = 255,
        }
        let mut header = Vec::new();
        write_message(
            &mut header,
            &Envelope::new(
                1,
                Event::AnalysisBlocksReady {
                    document: 1,
                    evidence: Box::new(reply),
                },
            ),
        )?;
        assert!(matches!(
            read_event(&mut header.as_slice()),
            Err(ProtocolError::InvalidStageSamples)
        ));
    }
    Ok(())
}

#[test]
fn bypass_is_local_and_precedes_presentation_grain() -> TestResult {
    for (bytes, offset, plane, x, input, branch, status) in [
        (
            GDF,
            74,
            Y,
            0,
            104,
            CcsoBranch::PlaneDisabled,
            StageStatus::Skipped,
        ),
        (
            GDF,
            74,
            V,
            128,
            130,
            CcsoBranch::UnitDisabled,
            StageStatus::Applied,
        ),
        (
            GRAIN,
            193,
            U,
            17,
            961,
            CcsoBranch::PlaneDisabled,
            StageStatus::Skipped,
        ),
    ] {
        let reply = observed(bytes, offset, plane, (x, 0), Ccso, i32::from(input))?;
        assert_eq!(reply.stages[0].status, status);
        assert_eq!(
            reply.operation.as_deref(),
            Some(&SampleOperation::Ccso { input, branch })
        );
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grain.ivf");
    fs::write(&path, GRAIN)?;
    let mut engine = Inspect::spawn()?;
    engine.open(1, &path)?;
    let mut q = query(193, rect(17, 0, 1, 1));
    let BlockEvidenceKind::Stages(ref mut scope) = q.kind else {
        unreachable!()
    };
    scope.plane = U;
    let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(Command::AnalysisBlocks {
        document: 1,
        query: q,
    })?
    else {
        return Err("Missing grain comparison".into());
    };
    for (stage, value) in [(DecodeStage::Reference, 961), (DecodeStage::Grain, 940)] {
        assert_eq!(
            evidence
                .stages
                .iter()
                .find(|s| s.stage == stage)
                .and_then(|s| s.sample(17, 0)),
            Some(value)
        );
    }
    Ok(())
}

#[test]
fn inactive_region_cannot_claim_a_skipped_filter() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inactive.ivf");
    fs::write(&path, INACTIVE)?;
    let mut engine = Inspect::spawn()?;
    let mut request = StageRequest {
        capture: StageRegion {
            stage: Ccso,
            region: rect(100, 0, 1, 1),
            ..probe(&mut engine, &path, 770, Y)?
        },
        explain: true,
    };
    let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(Command::AnalysisStage {
        request: Box::new(request.clone()),
    })?
    else {
        return Err("Missing filter coverage".into());
    };
    assert_eq!(
        request.samples(&evidence),
        Err(StageError::Incomplete(BlockCoverage::Unavailable))
    );
    assert!(evidence.operation.is_none() && evidence.stages.is_empty());
    for stage in [
        DecodeStage::Deblock,
        DecodeStage::Cdef,
        DecodeStage::Restoration,
        DecodeStage::Gdf,
        DecodeStage::Grain,
    ] {
        request.capture.stage = stage;
        assert!(request.query().is_none());
    }
    request.capture.stage = Reconstruction;
    request.capture.plane = U;
    assert!(request.query().is_none());
    Ok(())
}

fn wire(reply: BlockEvidence) -> Result<Vec<u8>, ProtocolError> {
    let mut bytes = Vec::new();
    write_inspect_event(
        &mut bytes,
        &Envelope::new(
            1,
            Event::AnalysisBlocksReady {
                document: 1,
                evidence: Box::new(reply),
            },
        ),
    )?;
    Ok(bytes)
}

#[test]
fn operands_are_binary_bounded_and_required() -> TestResult {
    let ccso = observed(TEN, 7835, Y, (127, 50), Ccso, 895)?;
    for (reply, expected) in [
        (
            ccso.clone(),
            [
                895_i32.to_le_bytes().to_vec(),
                [916_u16, 935, 827, 939]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            ]
            .concat(),
        ),
        (
            observed(TEN, 7835, Y, (65, 56), Reconstruction, 1)?,
            [
                &1_i32.to_le_bytes()[..],
                &659_u16.to_le_bytes(),
                &(-658_i32).to_le_bytes(),
            ]
            .concat(),
        ),
    ] {
        let mut bytes = wire(reply)?;
        let start = 4 + u32::from_le_bytes(bytes[..4].try_into()?) as usize;
        assert_eq!(bytes[start..], expected);
        for len in start..bytes.len() {
            assert!(matches!(
                read_event(&mut &bytes[..len]),
                Err(ProtocolError::Truncated)
            ));
        }
        bytes[start + 5] = 255;
        assert!(matches!(
            read_event(&mut bytes.as_slice()),
            Err(ProtocolError::InvalidStageSamples)
        ));
    }
    for case in 0..12 {
        let mut bad = ccso.clone();
        let Some(SampleOperation::Ccso {
            branch: CcsoBranch::Applied(t),
            ..
        }) = bad.operation.as_deref_mut()
        else {
            unreachable!()
        };
        match case {
            0 => t.index = 4,
            1 => t.intervals = 0,
            2 => t.bands = 0,
            3 => t.band_shift = 255,
            4 => t.quant_step = i32::MIN,
            5 => t.offset = 0,
            6 => t.luma[1].value = 935,
            7 => t.luma[0].x += 1,
            8 => t.luma[2].y = u32::MAX,
            9 => bad.stages[0].bit_depth = 255,
            10 => bad.stages[0].status = StageStatus::Skipped,
            _ => bad.operation = None,
        }
        assert!(matches!(wire(bad), Err(ProtocolError::InvalidStageSamples)));
    }
    Ok(())
}
