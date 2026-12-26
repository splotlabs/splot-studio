// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Integrity and scope checks for a pair of real encodes.

use std::cell::Cell;

use studio_domain::trace::pair::{Correspondence, PairQuery, Read, Side};
use studio_domain::trace::{HEADER_BYTES, LEGACY_TRACE_SCHEMA, TraceManifest};

use super::super::{pair, read_pair};
use super::*;

fn rewrite(encode: &Encode, edit: impl FnOnce(&mut TraceManifest)) -> TestResult<[u8; 32]> {
    let path = sidecar_path(&encode.output()?);
    let before = fs::read(&path)?;
    let sidecar = encode.sidecar()?;
    let mut manifest = sidecar.manifest().clone();
    edit(&mut manifest);
    let json = serde_json::to_vec(&manifest)?;
    let mut header = sidecar.header();
    let tables = usize::try_from(header.frames_offset())?;
    header.schema = manifest.schema;
    header.manifest_bytes = json.len().try_into()?;
    let mut updated = header.encode().to_vec();
    assert_eq!(updated.len(), HEADER_BYTES);
    updated.extend(json);
    updated.extend_from_slice(&before[tables..before.len() - DIGEST_BYTES]);
    let digest = Sha256::digest(&updated);
    updated.extend_from_slice(&digest);
    fs::write(path, updated)?;
    Ok(digest.into())
}

#[test]
fn legacy_traces_still_open_alone_and_an_incompatible_pair_never_attaches() -> TestResult {
    let left = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let right = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let mut request = pair_request(&left, &right)?;
    let path = sidecar_path(&right.output()?);
    let valid = fs::read(&path)?;
    let mut slot = None;
    for edit in [
        (|m| m.engine.version.push('x')) as fn(&mut TraceManifest),
        |m| m.identity.options.codec_revision = "0".repeat(40),
        |m| {
            if let Some(binding) = &mut m.pairing {
                binding.cost_schema += 1;
            }
        },
        |m| {
            if let Some(binding) = &mut m.pairing {
                binding.format.width += 1;
            }
        },
        |m| m.preprocessing.clear(),
        |m| m.request.first_frame = 1,
        |m| m.request.kinds.mode_trials = false,
        |m| m.dropped_events = 1,
        |m| m.status = TraceStatus::Partial(TraceStop::Budget),
    ] {
        request.id.b = rewrite(&right, edit)?;
        assert!(matches!(
            pair(&request, &mut slot, &|| false),
            Event::TraceRefused { .. }
        ));
        assert!(slot.is_none());
        fs::write(&path, &valid)?;
    }
    // A capture from before the estimated stage still pairs.
    request.id.b = rewrite(&right, |m| m.schema = 2)?;
    assert!(matches!(
        pair(&request, &mut slot, &|| false),
        Event::TracePaired { .. }
    ));
    fs::write(&path, &valid)?;
    request.id.b = rewrite(&right, |m| {
        m.schema = LEGACY_TRACE_SCHEMA;
        m.pairing = None;
    })?;
    let legacy = check(&request.b).map_err(|e| format!("{e:?}"))?;
    assert_eq!(legacy.schema, LEGACY_TRACE_SCHEMA);
    assert!(legacy.record_digest.is_none());
    assert!(matches!(
        pair(&request, &mut slot, &|| false),
        Event::TraceRefused { .. }
    ));
    Ok(())
}

#[test]
fn a_stopped_import_or_query_releases_the_files_and_both_traces() -> TestResult {
    let left = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let mut scope = all_frames();
    scope.kinds.mode_trials = false;
    let right = Encode::new(8, OutputKind::Ivf, 1, Some(scope), None)?;
    let request = pair_request(&left, &right)?;
    let calls = Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() >= 10
    };
    let mut slot = None;
    assert!(matches!(
        pair(&request, &mut slot, &stop),
        Event::TraceRefused { .. }
    ));
    assert!(slot.is_none());
    assert!(matches!(
        pair(&request, &mut slot, &|| false),
        Event::TracePaired { .. }
    ));
    let event = left
        .events()?
        .iter()
        .position(|event| matches!(event, TraceEvent::Mode(_)))
        .ok_or("Missing mode.")?;
    let query = PairQuery {
        id: request.id,
        side: Side::A,
        read: Read::Match {
            event: event as u64,
            first: 0,
            count: 1,
        },
    };
    assert!(
        matches!(read_pair(&mut slot,query,&||false), Event::TraceMatches{page} if page.correspondence == Correspondence::NotCaptured)
    );
    calls.set(0);
    let frame = PairQuery {
        read: Read::Match {
            event: 0,
            first: 0,
            count: 1,
        },
        ..query
    };
    assert!(matches!(
        read_pair(&mut slot, frame, &stop),
        Event::TraceRefused { .. }
    ));
    assert!(slot.is_none());
    fs::remove_file(request.b.sidecar.to_path_buf()?)?;
    Ok(())
}

#[test]
fn regional_captures_match_a_superblock_across_the_boundary() -> TestResult {
    let area = BlockRect {
        x: 4,
        y: 4,
        width: 8,
        height: 8,
    };
    let scope = TraceRequest {
        region: Some(area),
        ..all_frames()
    };
    let left = Encode::new(8, OutputKind::Ivf, 1, Some(scope), None)?;
    let right = Encode::new(8, OutputKind::Ivf, 1, Some(scope), None)?;
    let request = pair_request(&left, &right)?;
    let mut slot = None;
    assert!(matches!(
        pair(&request, &mut slot, &|| false),
        Event::TracePaired { .. }
    ));
    let event = left
        .events()?
        .iter()
        .position(|event| matches!(event, TraceEvent::Superblock(_)))
        .ok_or("Missing superblock.")?;
    let query = PairQuery {
        id: request.id,
        side: Side::A,
        read: Read::Match {
            event: event as u64,
            first: 0,
            count: 1,
        },
    };
    let Event::TraceMatches { page } = read_pair(&mut slot, query, &|| false) else {
        return Err("Missing regional matches.".into());
    };
    assert_eq!(page.correspondence, Correspondence::Matched);
    assert_eq!(page.total, 1);
    assert_eq!(page.selected.event, page.matches[0].row.event);
    assert_ne!(
        page.selected.event.block().ok_or("Missing block.")?.coded,
        area
    );
    assert_eq!(page.matches[0].overlap, Some(area));
    Ok(())
}

#[test]
fn preprocessing_identity_includes_denoising_and_grain_synthesis() -> TestResult {
    let plain = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let denoised = Encode::new(
        8,
        OutputKind::Ivf,
        1,
        Some(all_frames()),
        Some(|settings| {
            settings
                .values
                .insert("denoise_noise_level".into(), OptionValue::Integer(20));
            Ok(())
        }),
    )?;
    let grain = Encode::new(
        8,
        OutputKind::Ivf,
        1,
        Some(all_frames()),
        Some(|settings| {
            settings
                .values
                .insert("denoise_noise_level".into(), OptionValue::Integer(20));
            settings
                .values
                .insert("film_grain_overlap".into(), OptionValue::Bool(true));
            settings.values.insert(
                "film_grain_block_size".into(),
                OptionValue::Choice("32".into()),
            );
            Ok(())
        }),
    )?;
    let capture = grain.sidecar()?;
    let options = &capture.manifest().preprocessing;
    assert_eq!(
        options.get("denoise_noise_level"),
        Some(&OptionValue::Integer(20))
    );
    assert_eq!(
        options.get("film_grain_overlap"),
        Some(&OptionValue::Bool(true))
    );
    assert_eq!(
        options.get("film_grain_block_size"),
        Some(&OptionValue::Choice("32".into()))
    );
    for (a, b) in [(&plain, &denoised), (&denoised, &grain)] {
        let request = pair_request(a, b)?;
        assert_eq!(
            pair(&request, &mut None, &|| false),
            Event::TraceRefused {
                refusal: TraceRefusal::WrongConfiguration
            }
        );
    }
    Ok(())
}

#[test]
fn different_energy_penalties_keep_modes_without_cost_arithmetic() -> TestResult {
    use studio_domain::trace::difference::Costs;
    for depth in [8, 10] {
        let left = Encode::new(depth, OutputKind::Ivf, 1, Some(all_frames()), None)?;
        let right = Encode::new(
            depth,
            OutputKind::Ivf,
            1,
            Some(all_frames()),
            Some(|settings| {
                settings
                    .values
                    .insert("preset.psy_rd".into(), OptionValue::Integer(37));
                Ok(())
            }),
        )?;
        let request = pair_request(&left, &right)?;
        let mut slot = None;
        assert!(matches!(
            pair(&request, &mut slot, &|| false),
            Event::TracePaired { .. }
        ));
        let event = left
            .events()?
            .iter()
            .position(|event| matches!(event, TraceEvent::Mode(_)))
            .ok_or("Missing mode.")?;
        let query = PairQuery {
            id: request.id,
            side: Side::A,
            read: Read::Match {
                event: event as u64,
                first: 0,
                count: 8,
            },
        };
        let Event::TraceMatches { page } = read_pair(&mut slot, query, &|| false) else {
            return Err("Missing comparisons.".into());
        };
        assert_eq!(page.psy_rd, [Some(0), Some(37)]);
        assert_ne!(page.matches, []);
        for hit in page.matches {
            assert_eq!(hit.difference.costs, Costs::Incompatible);
            assert_eq!(hit.difference.lambda_q16, None);
        }
    }
    Ok(())
}
