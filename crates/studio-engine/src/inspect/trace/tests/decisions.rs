// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded reads of an attached trace, and the link from a block that the
//! decoder read to the decisions that the encoder recorded for it.

use studio_domain::protocol::{ErrorCode, Event};
use studio_domain::trace::query::{
    MAX_TRACE_ROWS, TraceCoding, TraceEventFilter, TraceEventRow, TraceLocation, TracePage,
    TraceQuery, TraceSuperblockRow,
};

use super::super::{associate as process_associate, read as process_read};
use super::*;
use crate::trace::{Decisions, attach};

fn attached(encode: &Encode) -> TestResult<Decisions> {
    attach(&association(&encode.job)?, &options_identity(), &|| false)
        .map_err(|refusal| format!("{refusal:?}").into())
}

fn read(decisions: &Decisions, query: TraceQuery) -> TestResult<TracePage> {
    Ok(decisions.read(&query)?)
}

/// Every coding, read in pages.
fn codings(decisions: &Decisions) -> TestResult<Vec<TraceCoding>> {
    let mut all = Vec::new();
    loop {
        let TracePage::Codings { total, rows, .. } = read(
            decisions,
            TraceQuery::Codings {
                first: all.len() as u64,
                count: MAX_TRACE_ROWS,
            },
        )?
        else {
            return Err("not a coding page".into());
        };
        assert!(rows.len() <= MAX_TRACE_ROWS as usize);
        all.extend(rows);
        if all.len() as u64 >= total {
            return Ok(all);
        }
    }
}

fn superblocks(decisions: &Decisions, coding: u64) -> TestResult<Vec<TraceSuperblockRow>> {
    let mut all = Vec::new();
    loop {
        let TracePage::Superblocks { total, rows, .. } = read(
            decisions,
            TraceQuery::Superblocks {
                coding,
                first: all.len() as u64,
                count: MAX_TRACE_ROWS,
            },
        )?
        else {
            return Err("not a superblock page".into());
        };
        all.extend(rows);
        if all.len() as u64 >= total {
            return Ok(all);
        }
    }
}

fn events(
    decisions: &Decisions,
    superblock: u64,
    filter: TraceEventFilter,
) -> TestResult<Vec<TraceEventRow>> {
    let mut all = Vec::new();
    loop {
        let TracePage::Events { total, rows, .. } = read(
            decisions,
            TraceQuery::Events {
                superblock,
                filter,
                first: all.len() as u64,
                count: MAX_TRACE_ROWS,
            },
        )?
        else {
            return Err("not an event page".into());
        };
        all.extend(rows);
        if all.len() as u64 >= total {
            return Ok(all);
        }
    }
}

fn locate(decisions: &Decisions, coded_offset: u64, block: BlockId) -> TestResult<TraceLocation> {
    match read(
        decisions,
        TraceQuery::Locate {
            coded_offset,
            block,
        },
    )? {
        TracePage::Located(location) => Ok(*location),
        other => Err(format!("{other:?}").into()),
    }
}

/// The decoder's block identities in the frame at `coded_offset`.
fn decoded_blocks(path: &Path, coded_offset: u64) -> TestResult<Vec<BlockId>> {
    let evidence = decoder_evidence(path, coded_offset, BlockEvidenceKind::Coding)?;
    assert_eq!(evidence.coverage, BlockCoverage::Complete);
    Ok(evidence
        .records
        .into_iter()
        .filter(|record| matches!(record.data, BlockData::Coding { .. }))
        .map(|record| record.id)
        .collect())
}

#[test]
fn a_decoded_block_leads_to_its_committed_decision_at_both_depths() -> TestResult {
    for (depth, output) in [(8, OutputKind::Ivf), (10, OutputKind::Av2AnnexB)] {
        let encode = Encode::new(depth, output, 3, Some(all_frames()), None)?;
        let decisions = attached(&encode)?;
        let codings = codings(&decisions)?;
        assert_eq!(codings.len(), 3);
        let mut tried_only = 0;
        for coding in &codings {
            // The trace names the bytes of exactly one frame that the decoder finds.
            let bytes = coding.bytes.ok_or("A committed coding has no bytes.")?;
            let range = bytes.offset..bytes.offset + bytes.len;
            let [coded_offset] = coded_frames(&encode.output()?, range.clone())?[..] else {
                return Err(format!("{depth}-bit: no single coded frame in {range:?}").into());
            };
            // Each block that the decoder reads has its committed node in the trace.
            let blocks = decoded_blocks(&encode.output()?, coded_offset)?;
            assert_ne!(blocks.len(), 0);
            for block in blocks {
                let location = locate(&decisions, coded_offset, block)?;
                assert_eq!(location.coding.map(|c| c.index), Some(coding.index));
                let superblock = location.superblock.ok_or("no superblock")?;
                let node = location.committed.ok_or("no committed node")?;
                let rows = events(
                    &decisions,
                    superblock.index,
                    TraceEventFilter {
                        block: Some(block),
                        ..TraceEventFilter::default()
                    },
                )?;
                assert!(rows.iter().any(|row| row.index == node
                    && matches!(row.event, TraceEvent::Committed(n) if n.block == block)));
                assert_eq!(rows.len() as u64, location.trials + 1, "{block:?}");
            }
            // A trial can name a block that the output does not code. It
            // has no committed node, and it is not forced into the tree.
            for superblock in superblocks(&decisions, coding.index)? {
                for row in events(&decisions, superblock.index, TraceEventFilter::default())? {
                    if let TraceEvent::Partition(trial) = row.event {
                        let location = locate(&decisions, coded_offset, trial.block)?;
                        if location.committed.is_none() {
                            assert!(location.trials > 0);
                            tried_only += 1;
                        }
                    }
                }
            }
        }
        assert!(tried_only > 0, "{depth}-bit");
        // Bytes outside every coding lead to no decision.
        let outside = locate(&decisions, u64::MAX, any_block())?;
        assert_eq!((outside.coding, outside.committed), (None, None));
    }
    Ok(())
}

fn any_block() -> BlockId {
    BlockId {
        tile: 0,
        tree: studio_domain::blocks::BlockTree::Shared,
        coded: BlockRect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        },
    }
}

#[test]
fn filters_and_pages_keep_totals_and_outcomes() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let decisions = attached(&encode)?;
    let superblock = superblocks(&decisions, 0)?
        .into_iter()
        .next()
        .ok_or("no superblock")?;
    let all = events(&decisions, superblock.index, TraceEventFilter::default())?;
    assert_eq!(u32::try_from(all.len())?, superblock.events);
    let only = |partition_trials, mode_trials, committed| TraceEventFilter {
        partition_trials,
        mode_trials,
        committed,
        block: None,
    };
    let parts: Vec<_> = [
        only(true, false, false),
        only(false, true, false),
        only(false, false, true),
    ]
    .into_iter()
    .map(|filter| events(&decisions, superblock.index, filter))
    .collect::<TestResult<_>>()?;
    // A filter hides rows and changes no row: the kinds add up to the whole.
    assert_eq!(parts.iter().map(Vec::len).sum::<usize>(), all.len());
    for part in &parts {
        for row in part {
            assert_eq!(all.iter().find(|r| r.index == row.index), Some(row));
        }
    }
    // A page after the end is empty and still says the total.
    let TracePage::Events { total, rows, .. } = read(
        &decisions,
        TraceQuery::Events {
            superblock: superblock.index,
            filter: TraceEventFilter::default(),
            first: u64::MAX,
            count: 1,
        },
    )?
    else {
        return Err("not an event page".into());
    };
    assert_eq!((total, rows.len()), (all.len() as u64, 0));
    // Reads over the row limit or outside the tables are refused.
    for query in [
        TraceQuery::Codings {
            first: 0,
            count: MAX_TRACE_ROWS + 1,
        },
        TraceQuery::Codings { first: 0, count: 0 },
        TraceQuery::Superblocks {
            coding: u64::MAX,
            first: 0,
            count: 1,
        },
        TraceQuery::Events {
            superblock: u64::MAX,
            filter: TraceEventFilter::default(),
            first: 0,
            count: 1,
        },
    ] {
        assert!(decisions.read(&query).is_err(), "{query:?}");
    }
    Ok(())
}

#[test]
fn a_replaced_coding_has_no_bytes_and_no_blocks() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 6, Some(all_frames()), Some(tight_rate))?;
    let decisions = attached(&encode)?;
    let codings = codings(&decisions)?;
    let replaced: Vec<_> = codings
        .iter()
        .filter(|coding| coding.frame.outcome == TraceFrameOutcome::Recoded)
        .collect();
    assert_ne!(replaced.len(), 0);
    for coding in replaced {
        assert_eq!((coding.bytes, coding.superblocks), (None, 0));
        let TracePage::Superblocks { total, .. } = read(
            &decisions,
            TraceQuery::Superblocks {
                coding: coding.index,
                first: 0,
                count: 1,
            },
        )?
        else {
            return Err("not a superblock page".into());
        };
        assert_eq!(total, 0);
    }
    // Each committed coding has bytes, and the bytes do not overlap.
    let mut ranges: Vec<_> = codings.iter().filter_map(|coding| coding.bytes).collect();
    assert_eq!(ranges.len(), 6);
    ranges.sort_by_key(|range| range.offset);
    for pair in ranges.windows(2) {
        assert!(pair[0].offset + pair[0].len <= pair[1].offset);
    }
    Ok(())
}

#[test]
fn a_process_reads_only_the_trace_that_it_attached_last() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let job = association(&encode.job)?;
    let query = TraceQuery::Codings { first: 0, count: 1 };
    let refused = |event: &Event| {
        matches!(
            event,
            Event::Error {
                code: ErrorCode::WrongState,
                ..
            }
        )
    };
    let mut slot = None;
    assert!(refused(&process_read(slot.as_ref(), &query)));
    assert!(matches!(
        process_associate(&job, &mut slot, &|| false),
        Event::TraceAssociated { .. }
    ));
    let before = process_read(slot.as_ref(), &query);
    assert!(matches!(before, Event::TracePage { .. }));

    // The process keeps what it checked: a later change of the file does
    // not change an answer.
    let sidecar = job.sidecar.to_path_buf()?;
    let mut bytes = fs::read(&sidecar)?;
    let last = bytes.len() - DIGEST_BYTES - 1;
    bytes[last] ^= 0xff;
    fs::write(&sidecar, &bytes)?;
    assert_eq!(process_read(slot.as_ref(), &query), before);

    // A new check of the changed file is refused, and it removes the trace.
    assert!(matches!(
        process_associate(&job, &mut slot, &|| false),
        Event::TraceRefused {
            refusal: TraceRefusal::Corrupt { .. }
        }
    ));
    assert!(refused(&process_read(slot.as_ref(), &query)));
    Ok(())
}

#[test]
fn a_partial_trace_has_no_decision_after_its_stop() -> TestResult {
    let request = TraceRequest {
        max_events: 200,
        ..all_frames()
    };
    let encode = Encode::new(8, OutputKind::Ivf, 2, Some(request), None)?;
    assert_eq!(
        written(&encode.report)?.status,
        TraceStatus::Partial(TraceStop::Budget)
    );
    let decisions = attached(&encode)?;
    let codings = codings(&decisions)?;
    // The stop is inside the first frame. The second frame is not traced.
    let [coding] = &codings[..] else {
        return Err(format!("{codings:?}").into());
    };
    let bytes = coding.bytes.ok_or("A committed coding has no bytes.")?;
    let [coded_offset] =
        coded_frames(&encode.output()?, bytes.offset..bytes.offset + bytes.len)?[..]
    else {
        return Err("no single coded frame".into());
    };
    let blocks = decoded_blocks(&encode.output()?, coded_offset)?;
    let found = blocks
        .iter()
        .map(|block| locate(&decisions, coded_offset, *block).map(|l| l.committed.is_some()))
        .collect::<TestResult<Vec<_>>>()?;
    // Blocks after the stop have no node: the trace does not invent them.
    assert!(found.contains(&false), "{found:?}");
    Ok(())
}

fn expected_frame_five_attempts(depth: u8) -> &'static [(u32, u64, bool)] {
    if depth == 8 {
        &[
            (174, 2408, false),
            (198, 328, false),
            (185, 1416, false),
            (188, 960, true),
        ]
    } else {
        &[
            (219, 2672, false),
            (246, 360, false),
            (232, 1528, false),
            (236, 912, true),
        ]
    }
}

#[test]
fn correspondence_keeps_replaced_attempts_out_of_the_committed_output() -> TestResult {
    use studio_domain::trace::difference::Change;
    use studio_domain::trace::pair::{Correspondence, PairQuery, Read, Side};
    for depth in [8, 10] {
        let encode = Encode::new(
            depth,
            OutputKind::Ivf,
            6,
            Some(all_frames()),
            Some(tight_rate),
        )?;
        let other = Encode::new(depth, OutputKind::Ivf, 6, Some(all_frames()), None)?;
        let request = super::pair_request(&encode, &other)?;
        let pair =
            crate::trace::Pair::attach(&request, &|| false).map_err(|why| format!("{why:?}"))?;
        let (decisions, compared) = pair.sides(Side::A);
        let picture = pair.summary.picture;
        let TracePage::Codings { total, rows, .. } = decisions.history(5, 0, 8, &|| false)? else {
            return Err("Missing frame 5.".into());
        };
        let expected = expected_frame_five_attempts(depth);
        assert_eq!(total, expected.len() as u64);
        assert_eq!(
            rows.iter()
                .map(|row| (row.frame.qindex, row.frame.bits, row.bytes.is_some()))
                .collect::<Vec<_>>(),
            expected
        );
        let mut replaced = 0;
        for frame in encode.sidecar()?.frames() {
            let query = PairQuery {
                id: request.id,
                side: Side::A,
                read: Read::Match {
                    event: frame.first_event,
                    first: 0,
                    count: 1,
                },
            };
            let page = decisions.match_record(compared, query, picture, &|| false)?;
            assert_eq!(page.coding.frame.attempt, frame.attempt);
            let TracePage::Codings { total, rows, .. } =
                decisions.history(frame.display_index, u64::from(frame.attempt), 1, &|| false)?
            else {
                return Err("Missing history.".into());
            };
            assert_eq!(rows, [page.coding]);
            assert_eq!(rows[0].first_event, frame.first_event);
            let attempt = u64::from(frame.attempt);
            assert!(rows[0].frame.buffer_room_bits.is_some());
            if frame.committed {
                assert_eq!(page.correspondence, Correspondence::Matched);
                assert!(page.coding.bytes.is_some());
                let other = page.other.ok_or("missing committed coding")?;
                assert_eq!(other.frame.display_index, frame.display_index);
                assert_eq!(other.frame.attempt, 0);
                assert_eq!(total, attempt + 1);
                let delta = page.allocation.ok_or("Missing coding differences.")?;
                assert_eq!(
                    delta.recodes,
                    if attempt == 0 {
                        Change::Same
                    } else {
                        Change::Decrease(u128::from(attempt))
                    }
                );
                assert_eq!(delta.buffer_room_bits, None);
                assert_eq!(page.total, 1);
                assert_eq!(page.matches[0].overlap, None);
                assert!(
                    decisions
                        .match_record(compared, query, picture, &|| true)
                        .is_err()
                );
            } else {
                replaced += 1;
                assert!(total > attempt + 1);
                assert_eq!(page.allocation, None);
                assert_eq!(page.correspondence, Correspondence::Recoded);
                assert_eq!(page.coding.bytes, None);
                assert_eq!(page.other, None);
                assert_eq!(page.total, 0);
            }
        }
        assert!(replaced > 0);
        assert!(decisions.history(0, 0, 9, &|| false).is_err());
        assert!(decisions.history(0, 0, 1, &|| true).is_err());
    }
    Ok(())
}
