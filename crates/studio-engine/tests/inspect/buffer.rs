// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c12-buffer-events. See fixtures/README.md for independent AV2 Annex E calculations.

use std::{error::Error, fs, path::Path};

use studio_domain::buffer::{
    BUFFER_SCHEMA, BufferKey, BufferReport, EventKind::*, Peak, TimingSource, Unavailable,
};
use studio_domain::layers::{LayerDecodeSelection, LayerScope};

use super::{AnalysisFailure, Command, Event, Inspect, TestResult, failure};

const EIGHT: &[u8] = include_bytes!("fixtures/c12-8bit.obu");
const TEN: &[u8] = include_bytes!("fixtures/c12-10bit.obu");
const RESET: &[u8] = include_bytes!("fixtures/c12-reset.obu");

fn open(inspect: &mut Inspect, path: &Path, bytes: &[u8]) -> Result<BufferKey, Box<dyn Error>> {
    fs::write(path, bytes)?;
    let source = inspect.open(1, path)?;
    Ok(BufferKey {
        document: 1,
        digest: *source.digest.ok_or("Missing source digest")?,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        schema: BUFFER_SCHEMA,
        selection: LayerDecodeSelection::Default,
        timing: TimingSource::InBand,
    })
}

fn query(key: &BufferKey) -> Command {
    Command::AnalysisBuffer {
        key: Box::new(key.clone()),
    }
}

fn page(pass: u64, first: u32) -> Command {
    Command::AnalysisBufferPage {
        document: 1,
        pass,
        first,
    }
}

fn read(
    inspect: &mut Inspect,
    key: &BufferKey,
    from: Option<(u64, u32)>,
) -> Result<BufferReport, Box<dyn Error>> {
    let (pass, first) = from.unwrap_or((inspect.next_id, 0));
    let event = inspect.ask(if from.is_some() {
        page(pass, first)
    } else {
        query(key)
    })?;
    let Event::AnalysisBufferReady { report } = event else {
        return Err(format!("Missing buffer evidence. Got {event:?}").into());
    };
    assert!(report.matches(key, pass, first), "{report:?}");
    Ok(*report)
}

fn check_clock(observed: &studio_domain::buffer::BufferPage) {
    let clock = observed.clock;
    assert_eq!(
        (
            observed.epoch,
            observed.start,
            observed.count,
            observed.stopped
        ),
        (0, 0, 12, false)
    );
    assert_eq!(
        (clock.layer, clock.bit_rate, clock.decode_rate),
        (0, 1_500_000, 5_529_600)
    );
    assert_eq!(
        (clock.time_scale, clock.decode_tick, clock.display_interval),
        (25, 1, 1)
    );
    assert_eq!(
        (clock.decoder_delay, clock.encoder_delay, clock.low_delay),
        (45_000, 45_000, false)
    );
    assert_eq!(
        (clock.ticks_per_second, clock.units_per_bit),
        (3_456_000_000, 2304)
    );
    assert_eq!(clock.initial_display_delay_minus_1, 0);
}

#[test]
fn exact_arrival_removal_and_output_use_only_the_signaled_clock() -> TestResult {
    for (bytes, amounts, prefix, frames, timing, ci) in [
        (
            EIGHT,
            [1248_u128, 256, 184],
            [40, 24, 24],
            [53, 162, 194],
            [50, 159, 191],
            37,
        ),
        (
            TEN,
            [2152, 168, 168],
            [48, 24, 24],
            [53, 275, 296],
            [49, 272, 293],
            36,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut inspect = Inspect::spawn()?;
        let key = open(&mut inspect, &dir.path().join("input.obu"), bytes)?;
        let report = read(&mut inspect, &key, None)?;
        assert_eq!(report.total, 12);
        let observed = report.result.map_err(|e| format!("{e:?}"))?;
        check_clock(&observed);
        let [a, b, c] = amounts;
        let sum = a + b + c;
        assert_eq!(
            observed.peak,
            Peak {
                position: 5,
                fullness: sum * 2304
            }
        );
        let expected = [
            (FirstBit, 0, 0, 0, 0),
            (LastBit, 0, a * 2304, a, a),
            (FirstBit, 1, a * 2304, a, a),
            (LastBit, 1, (a + b) * 2304, a + b, a + b),
            (FirstBit, 2, (a + b) * 2304, a + b, a + b),
            (LastBit, 2, sum * 2304, sum, sum),
            (Removal, 0, 1_728_000_000, sum, b + c),
            (Output, 0, 1_730_560_000, b + c, b + c),
            (Removal, 1, 1_866_240_000, b + c, c),
            (Output, 1, 1_868_800_000, c, c),
            (Removal, 2, 2_004_480_000, c, 0),
            (Output, 2, 2_007_040_000, 0, 0),
        ];
        for (row, (kind, i, time, before, after)) in observed.events.iter().zip(expected) {
            assert_eq!(
                (row.kind, row.group, row.time, row.overflow),
                (kind, u32::try_from(i)?, time, false)
            );
            assert_eq!((row.before, row.after), (before * 2304, after * 2304));
            let group = row.source;
            assert_eq!(
                (group.frame, group.timing, group.content, group.sequence),
                (frames[i], timing[i], ci, 3)
            );
            assert_eq!(
                (group.temporal, group.embedded, group.removal_time),
                (0, 0, u32::try_from(i)?)
            );
            assert_eq!(
                (u128::from(group.coded_bits), group.prefix_bits),
                (amounts[i], prefix[i])
            );
        }
        let tail = read(&mut inspect, &key, Some((report.pass, 9)))?
            .result
            .map_err(|_| "Missing tail")?;
        assert_eq!(tail.events, observed.events[9..]);
        assert_eq!(tail.peak, observed.peak);
        assert_eq!(
            failure(&inspect.ask(page(report.pass, 12))?),
            Some(AnalysisFailure::InvalidRequest)
        );
    }
    Ok(())
}

#[test]
fn strict_underflow_stops_and_low_delay_overflow_preserves_the_peak() -> TestResult {
    let full = 3_458_930_688_u128;
    for (bytes, bits, frame, expected) in [
        (
            &include_bytes!("fixtures/c12-underflow.obu")[..],
            1216,
            49,
            vec![
                (FirstBit, 0, 0, 0, false),
                (Underflow, 38_400, 38_400, 38_400, false),
            ],
        ),
        (
            &include_bytes!("fixtures/c12-overflow.obu")[..],
            1_501_272,
            187_556,
            vec![
                (FirstBit, 0, 0, 0, false),
                (Deferred, 1_728_000_000, 1_728_000_000, 1_728_000_000, false),
                (LastBit, full, full, full, true),
                (Removal, 3_594_240_000, full, 0, true),
                (Output, 3_596_800_000, 0, 0, false),
            ],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut inspect = Inspect::spawn()?;
        let key = open(&mut inspect, &dir.path().join("model.obu"), bytes)?;
        let observed = read(&mut inspect, &key, None)?
            .result
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(observed.stopped, expected.len() == 2);
        assert_eq!(observed.events.len(), expected.len());
        assert_eq!(observed.peak.position, if observed.stopped { 1 } else { 2 });
        for (event, expected) in observed.events.iter().zip(expected) {
            assert_eq!(
                (
                    event.kind,
                    event.time,
                    event.before,
                    event.after,
                    event.overflow
                ),
                expected
            );
            assert_eq!(
                (
                    event.source.coded_bits,
                    event.source.frame,
                    event.source.sequence
                ),
                (bits, frame, 3)
            );
        }
    }
    Ok(())
}

#[test]
fn zero_is_a_valid_first_pass_and_cannot_replace_a_later_result() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let key = open(&mut inspect, &dir.path().join("first.obu"), EIGHT)?;
    inspect.next_id = 0;
    let original = read(&mut inspect, &key, None)?;
    assert_eq!(original.pass, 0);
    inspect.next_id = 0;
    assert_eq!(
        failure(&inspect.ask(query(&key))?),
        Some(AnalysisFailure::InvalidRequest)
    );
    inspect.next_id = 3;
    let latest = read(&mut inspect, &key, None)?;
    assert_eq!(latest.result, original.result);
    for id in [0, 3] {
        inspect.next_id = id;
        assert_eq!(
            failure(&inspect.ask(query(&key))?),
            Some(AnalysisFailure::InvalidRequest)
        );
    }
    assert_eq!(read(&mut inspect, &key, Some((3, 0)))?, latest);
    Ok(())
}

#[test]
fn a_new_epoch_starts_its_own_page_and_policy_changes_expire_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let key = open(&mut inspect, &dir.path().join("reset.obu"), RESET)?;
    let report = read(&mut inspect, &key, None)?;
    let pass = report.pass;
    assert_eq!(report.total, 16);
    assert_eq!(report.result.map_err(|_| "First epoch")?.events.len(), 12);
    let observed = read(&mut inspect, &key, Some((pass, 12)))?
        .result
        .map_err(|_| "Second epoch")?;
    assert_eq!(
        (observed.epoch, observed.start, observed.clock.decoder_delay),
        (1, 12, 30_000)
    );
    let events: Vec<_> = observed
        .events
        .iter()
        .map(|e| (e.kind, e.time, e.before, e.after))
        .collect();
    assert_eq!(
        events,
        [
            (FirstBit, 0, 0, 0),
            (LastBit, 2_856_960, 2_856_960, 2_856_960),
            (Removal, 1_152_000_000, 2_856_960, 0),
            (Output, 1_154_560_000, 0, 0)
        ]
    );
    assert_eq!(observed.events[0].source.sequence, 214);
    for change in [
        |k: &mut BufferKey| k.schema += 1,
        |k: &mut BufferKey| k.codec_revision.clear(),
        |k: &mut BufferKey| k.digest.sha256.clear(),
        |k: &mut BufferKey| k.digest.bytes -= 1,
    ] {
        let mut bad = key.clone();
        change(&mut bad);
        assert_eq!(
            failure(&inspect.ask(query(&bad))?),
            Some(AnalysisFailure::InvalidRequest)
        );
    }
    let mut external = key.clone();
    external.timing = TimingSource::ExternalRequired;
    assert_eq!(
        read(&mut inspect, &external, None)?.result,
        Err(Unavailable::External)
    );
    assert_eq!(
        failure(&inspect.ask(page(pass, 0))?),
        Some(AnalysisFailure::InvalidRequest)
    );
    let mut selected = key;
    selected.selection = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 0,
    };
    assert_eq!(
        read(&mut inspect, &selected, None)?.result,
        Err(Unavailable::Layer)
    );
    Ok(())
}

#[test]
fn absent_timing_and_broken_input_have_no_numeric_events() -> TestResult {
    for (bytes, why) in [
        (
            &include_bytes!("fixtures/c12-missing.obu")[..],
            Unavailable::MissingTiming,
        ),
        (&EIGHT[..210], Unavailable::Malformed),
        (RESET.repeat(1025).as_slice(), Unavailable::Limit),
        (
            &include_bytes!("../preview/fixtures/syn-msdo-ops-random-access.obu")[..],
            Unavailable::Layer,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut inspect = Inspect::spawn()?;
        let key = open(&mut inspect, &dir.path().join("partial.obu"), bytes)?;
        assert_eq!(read(&mut inspect, &key, None)?.result, Err(why));
    }
    Ok(())
}

#[test]
fn retained_pages_need_the_original_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.obu");
    let mut inspect = Inspect::spawn()?;
    let key = open(&mut inspect, &path, EIGHT)?;
    let pass = read(&mut inspect, &key, None)?.pass;
    let write = fs::write(&path, TEN);
    #[cfg(windows)]
    {
        assert_eq!(
            write
                .err()
                .ok_or("The source changed while open.")?
                .raw_os_error(),
            Some(32)
        );
        assert_eq!(fs::read(&path)?, EIGHT);
        read(&mut inspect, &key, Some((pass, 0)))?;
    }
    #[cfg(not(windows))]
    {
        write?;
        assert_eq!(
            failure(&inspect.ask(page(pass, 0))?),
            Some(AnalysisFailure::SourceChanged)
        );
        assert_eq!(
            failure(&inspect.ask(page(pass, 1))?),
            Some(AnalysisFailure::UnknownDocument)
        );
    }
    Ok(())
}

#[test]
fn the_second_page_retains_the_exact_peak_and_global_event_position() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let bytes = include_bytes!("fixtures/c12-dense.obu");
    let key = open(&mut inspect, &dir.path().join("dense.obu"), bytes)?;
    let report = read(&mut inspect, &key, None)?;
    let head = report.result.map_err(|why| format!("{why:?}"))?;
    let tail = read(&mut inspect, &key, Some((report.pass, 64)))?
        .result
        .map_err(|_| "Missing next page")?;
    assert_eq!(
        (report.total, head.events.len(), tail.events.len()),
        (96, 64, 32)
    );
    assert_eq!(tail.peak, head.peak);
    assert_eq!(
        tail.peak,
        Peak {
            position: 47,
            fullness: 5192 * 2304
        }
    );
    let event = tail.events[0];
    assert_eq!(
        (event.kind, event.group, event.source.timing, event.time),
        (Removal, 8, 324, 2_833_920_000)
    );
    assert_eq!(
        (event.before, event.after),
        ((649 - 321) * 8 * 2304, (649 - 342) * 8 * 2304)
    );
    assert_eq!(tail.events[31].after, 0);
    Ok(())
}
