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
