// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Real encode jobs with a decision trace, read back through the sidecar.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockId, BlockQuery, BlockRect,
    MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
};
use studio_domain::job::{FailureCode, JobPurpose, JobReport, JobSpec, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::options::{OptionRequest, OptionValue};
use studio_domain::protocol::Event;
use studio_domain::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};
use studio_domain::trace::record::{
    EVENT_BYTES, FRAME_ENTRY_BYTES, TraceCommittedData, TraceEvent, TraceFrameOutcome,
    TraceModeOutcome, TracePartitionOutcome,
};
use studio_domain::trace::{
    DIGEST_BYTES, MAX_TRACE_BYTES, MAX_TRACE_EVENTS, SidecarHeader, TraceAssociation, TraceOutcome,
    TraceRefusal, TraceRequest, TraceStatus, TraceStop, TraceSummary, sidecar_path,
};

use super::super::Cancellation;
use super::super::blocks::replay;
use crate::job::{Control, options_identity, run};
use crate::trace::{Sidecar, associate};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

mod decisions;
mod pairs;

const SIZE: usize = 64;

/// A moving texture: the search has real choices, and inter frames differ.
fn clip(path: &Path, depth: u8, frames: usize) -> TestResult {
    let tag = if depth == 8 { "420" } else { "420p10" };
    let mut bytes = format!("YUV4MPEG2 W{SIZE} H{SIZE} F30:1 Ip C{tag}\n").into_bytes();
    let mut noise = 0x2545_f491_u32;
    for frame in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (plane, side) in [(0, SIZE), (1, SIZE / 2), (2, SIZE / 2)] {
            for y in 0..side {
                for x in 0..side {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let ramp = (x + 3 * frame) * 5 + y * 3 + plane * 40;
                    let value = (ramp + (noise >> 28) as usize) % 220 + 16;
                    if depth == 8 {
                        bytes.push(u8::try_from(value)?);
                    } else {
                        bytes.extend_from_slice(&u16::try_from(value * 4 + x % 4)?.to_le_bytes());
                    }
                }
            }
        }
    }
    fs::write(path, bytes)?;
    Ok(())
}

fn spec(source: &Path, destination: &Path, output: OutputKind) -> TestResult<JobSpec> {
    let facts = crate::source::probe(source, None)?;
    // Keep the search from the trace guide explicit. The fast presets changed in v0.16.
    let mut settings: OptionRequest = EncoderSettings {
        output,
        preset: SpeedPreset::new(8)?,
        crf: Crf::new(30)?,
    }
    .into();
    settings.values = serde_json::from_str(include_str!(
        "../../../tests/inspect/fixtures/c14-trace-motion.json"
    ))?;
    Ok(JobSpec {
        purpose: JobPurpose::Encode,
        source: WirePath::from_path(source),
        fingerprint: facts.fingerprint,
        video_stream: facts.video_stream,
        omissions_acknowledged: false,
        destination: WirePath::from_path(destination),
        settings,
        identity: Some(options_identity()),
        pass_artifact: None,
        pass_digest: None,
        trace: None,
    })
}

fn all_frames() -> TraceRequest {
    TraceRequest {
        frame_count: 1000,
        max_events: MAX_TRACE_EVENTS,
        max_bytes: MAX_TRACE_BYTES,
        ..TraceRequest::default()
    }
}

fn completed(job: &JobSpec) -> TestResult<JobReport> {
    match run(job, &AtomicBool::new(false), &mut |_| {}) {
        Event::Completed { report } => Ok(report),
        end => Err(format!("{end:?}").into()),
    }
}

fn written(report: &JobReport) -> TestResult<&TraceSummary> {
    match &report.trace {
        Some(TraceOutcome::Written { summary }) => Ok(summary),
        other => Err(format!("{other:?}").into()),
    }
}

fn association(job: &JobSpec) -> TestResult<TraceAssociation> {
    Ok(TraceAssociation {
        sidecar: WirePath::from_path(&sidecar_path(&job.destination.to_path_buf()?)),
        output: job.destination.clone(),
        source: job.source.clone(),
        fingerprint: job.fingerprint,
        video_stream: job.video_stream,
        settings: job.settings.clone(),
        options: options_identity(),
    })
}

fn pair_request(a: &Encode, b: &Encode) -> TestResult<studio_domain::trace::pair::PairRequest> {
    use studio_domain::trace::pair::{PairId, PairRequest};
    Ok(PairRequest {
        id: PairId {
            a: written(&a.report)?
                .record_digest
                .ok_or("Missing left digest.")?,
            b: written(&b.report)?
                .record_digest
                .ok_or("Missing right digest.")?,
        },
        a: association(&a.job)?,
        b: association(&b.job)?,
    })
}

fn check(job: &TraceAssociation) -> Result<TraceSummary, TraceRefusal> {
    associate(job, &options_identity(), &|| false)
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> TestResult<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.read_dir()? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

struct Encode {
    dir: tempfile::TempDir,
    job: JobSpec,
    report: JobReport,
    elapsed_us: u128,
}

impl Encode {
    /// Encodes `frames` frames with `request`, after `edit` changes the job.
    fn new(
        depth: u8,
        output: OutputKind,
        frames: usize,
        request: Option<TraceRequest>,
        edit: Option<fn(&mut OptionRequest) -> TestResult>,
    ) -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.y4m");
        clip(&source, depth, frames)?;
        let name = format!("output.{}", output.extension());
        let mut job = spec(&source, &dir.path().join(name), output)?;
        job.trace = request.map(Box::new);
        if let Some(edit) = edit {
            edit(&mut job.settings)?;
        }
        let start = std::time::Instant::now();
        let report = completed(&job)?;
        Ok(Self {
            dir,
            job,
            report,
            elapsed_us: start.elapsed().as_micros(),
        })
    }

    fn output(&self) -> TestResult<PathBuf> {
        Ok(self.job.destination.to_path_buf()?)
    }

    fn sidecar(&self) -> TestResult<Sidecar> {
        Ok(Sidecar::open(&sidecar_path(&self.output()?), &|| false)
            .map_err(|e| format!("{e:?}"))?)
    }

    /// Every event.
    fn events(&self) -> TestResult<Vec<TraceEvent>> {
        let sidecar = self.sidecar()?;
        let total = u32::try_from(sidecar.header().events)?;
        Ok(sidecar
            .events(0, total)
            .map_err(|e| format!("{e:?}"))?
            .to_vec())
    }
}

#[test]
fn a_trace_does_not_change_the_output_at_both_depths() -> TestResult {
    for (depth, output) in [(8, OutputKind::Ivf), (10, OutputKind::Av2AnnexB)] {
        let plain = Encode::new(depth, output, 3, None, None)?;
        let traced = Encode::new(depth, output, 3, Some(all_frames()), None)?;
        assert_eq!(plain.report.trace, None);
        assert_eq!(
            names(plain.dir.path())?,
            ["output", "source.y4m"].map(|name| if name == "output" {
                format!("output.{}", output.extension())
            } else {
                name.to_owned()
            })
        );
        assert!(
            fs::read(plain.output()?)? == fs::read(traced.output()?)?,
            "the output differs with a trace at {depth} bits"
        );
        assert_eq!(plain.report.bytes, traced.report.bytes);
        assert_eq!(plain.report.checks, traced.report.checks);

        let summary = written(&traced.report)?;
        assert_eq!(summary.status, TraceStatus::Complete, "{summary:?}");
        assert_eq!(summary.dropped_events, 0);
        assert_eq!(summary.counts.frames, 3);
        assert!(summary.counts.committed_nodes > 0 && summary.counts.mode_trials > 0);
        assert_eq!(summary.output.bytes, traced.report.bytes);
        assert_eq!(
            summary.bytes,
            fs::metadata(sidecar_path(&traced.output()?))?.len()
        );
        // The published sidecar is evidence for exactly this job.
        assert_eq!(check(&association(&traced.job)?).as_ref(), Ok(summary));
        assert_eq!(names(traced.dir.path())?.len(), 3);

        let manifest = traced.sidecar()?.manifest().clone();
        assert_eq!(manifest.identity.settings, traced.job.settings);
        assert_eq!(manifest.identity.output_frames, 3);
        assert_eq!(manifest.engine, crate::build_identity());
        assert!(
            manifest
                .effective
                .iter()
                .any(|option| option.key == "preset")
        );
        assert_eq!(
            manifest.preprocessing.get("film_grain"),
            Some(&OptionValue::Bool(false))
        );
        assert!(manifest.preprocessing.contains_key("preset.tf_frames"));
        let source = manifest.pairing.ok_or("Missing source digest.")?.source;
        assert_eq!(
            plain
                .report
                .timing
                .ok_or("Missing control timing.")?
                .trace_us,
            0
        );
        println!(
            "c18-trace {}",
            serde_json::json!({
                "codec": summary.codec_revision, "engine": manifest.engine, "depth": depth,
                "off_us": plain.elapsed_us, "on_us": traced.elapsed_us,
                "write_us": traced.report.timing.ok_or("Missing trace timing.")?.trace_us,
                "sidecar_bytes": summary.bytes, "source_sha256": source.sha256,
                "output_sha256": summary.output.sha256,
            })
        );
    }
    Ok(())
}

/// The payload of each IVF frame record with its file offset.
fn ivf_packets(bytes: &[u8]) -> TestResult<Vec<(u64, &[u8])>> {
    let mut packets = Vec::new();
    let mut at = 32;
    while at < bytes.len() {
        let size = u32::from_le_bytes(bytes[at..at + 4].try_into()?) as usize;
        packets.push(((at + 12) as u64, &bytes[at + 12..at + 12 + size]));
        at += 12 + size;
    }
    Ok(packets)
}

fn decoder_evidence(
    path: &Path,
    coded_offset: u64,
    kind: BlockEvidenceKind,
    (x, y): (usize, usize),
) -> TestResult<BlockEvidence> {
    let query = BlockQuery {
        coded_offset,
        selection: LayerDecodeSelection::Default,
        kind,
        region: Some(BlockRect {
            x: u32::try_from(x)?,
            y: u32::try_from(y)?,
            width: 16,
            height: 16,
        }),
        detail: None,
        max_events: MAX_BLOCK_RECORDS,
        max_bytes: MAX_BLOCK_BYTES,
    };
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let cancellation = Cancellation {
        stopped: Arc::default(),
        requested: Arc::default(),
    };
    Ok(replay(file, len, false, query, cancellation).map_err(|error| error.message)?)
}

/// The offsets in `range` of the file at which the decoder finds a coded frame.
fn coded_frames(path: &Path, range: std::ops::Range<u64>) -> TestResult<Vec<u64>> {
    let mut found = Vec::new();
    for offset in range {
        let evidence = decoder_evidence(path, offset, BlockEvidenceKind::Partitions, (0, 0))?;
        if evidence.coverage != BlockCoverage::FrameNotFound {
            found.push(offset);
        }
    }
    Ok(found)
}

/// The decoder's records of `kind` for the frame at `coded_offset`, read in
/// regions that fit the record limit of one query.
fn decoder_records(
    path: &Path,
    coded_offset: u64,
    kind: BlockEvidenceKind,
) -> TestResult<BTreeMap<String, String>> {
    let mut records = BTreeMap::new();
    for y in (0..SIZE).step_by(16) {
        for x in (0..SIZE).step_by(16) {
            let evidence = decoder_evidence(path, coded_offset, kind, (x, y))?;
            assert_eq!(evidence.coverage, BlockCoverage::Complete, "{x},{y}");
            for record in evidence.records {
                let data = match record.data {
                    BlockData::Partition { split } => split,
                    BlockData::Coding { .. } => "block".to_owned(),
                    // A motion record has the identity of its coding block.
                    BlockData::Motion { .. } => continue,
                    other @ BlockData::Transform { .. } => return Err(format!("{other:?}").into()),
                };
                records.insert(format!("{:?}", record.id), data);
            }
        }
    }
    Ok(records)
}

#[test]
fn committed_nodes_are_the_blocks_that_the_decoder_reads_at_the_named_bytes() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 3, Some(all_frames()), None)?;
    let bytes = fs::read(encode.output()?)?;
    let packets = ivf_packets(&bytes)?;
    let sidecar = encode.sidecar()?;
    let frames = sidecar.frames();
    assert_eq!(frames.len(), 3);
    let mut coded = BTreeSet::new();
    for entry in frames {
        // The frame table leads to the frame event without another read.
        let first = sidecar
            .events(entry.first_event, 1)
            .map_err(|e| format!("{e:?}"))?;
        let [TraceEvent::Frame(frame)] = first[..] else {
            return Err(format!("{first:?}").into());
        };
        assert_eq!(
            (frame.display_index, frame.coding_index, frame.attempt),
            (entry.display_index, entry.coding_index, entry.attempt)
        );
        assert!(coded.insert(frame.coding_index));
        let TraceFrameOutcome::Committed {
            packet,
            offset,
            tip_output,
            ..
        } = frame.outcome
        else {
            return Err("A constant quality encode replaced a coding.".into());
        };
        assert!(entry.committed && !tip_output);
        let (file_offset, payload) = packets[usize::try_from(packet)?];
        let end = offset + frame.bits / 8;
        assert!(
            frame.bits % 8 == 0 && end <= payload.len() as u64,
            "{frame:?}"
        );

        // The decoder finds a coded frame at the bytes that the trace names,
        // and reads the nodes that the trace calls committed.
        let mut committed = BTreeMap::new();
        let events = sidecar
            .events(entry.first_event, u32::try_from(entry.events)?)
            .map_err(|e| format!("{e:?}"))?;
        for event in events {
            if let TraceEvent::Committed(node) = event {
                let data = match node.data {
                    TraceCommittedData::Partition(shape) => shape.name().to_owned(),
                    TraceCommittedData::Block(_) => "block".to_owned(),
                };
                assert_eq!(committed.insert(format!("{:?}", node.block), data), None);
            }
        }
        // The byte range of the trace holds exactly one coded frame.
        let range = file_offset + offset..file_offset + end;
        let [coded_offset] = coded_frames(&encode.output()?, range.clone())?[..] else {
            return Err(format!("no single coded frame in {range:?}").into());
        };
        let mut decoded = decoder_records(
            &encode.output()?,
            coded_offset,
            BlockEvidenceKind::Partitions,
        )?;
        decoded.retain(|_, split| split != "PARTITION_NONE");
        decoded.append(&mut decoder_records(
            &encode.output()?,
            coded_offset,
            BlockEvidenceKind::Coding,
        )?);
        assert_eq!(committed, decoded, "frame {}", frame.display_index);

        // Each superblock entry leads to its events, and they are inside it.
        let superblocks = sidecar
            .superblocks(entry.first_superblock, entry.superblocks)
            .map_err(|e| format!("{e:?}"))?;
        assert_ne!(superblocks.len(), 0);
        let mut indexed = 1;
        for superblock in superblocks {
            indexed += u64::from(superblock.events);
            let first = sidecar
                .events(superblock.first_event, 1)
                .map_err(|e| format!("{e:?}"))?;
            let [TraceEvent::Superblock(search)] = first[..] else {
                return Err(format!("{first:?}").into());
            };
            assert_eq!(
                (search.block.tile, search.block.coded),
                (superblock.tile, superblock.coded)
            );
            let own = usize::try_from(superblock.first_event - entry.first_event)?;
            for event in &events[own..own + superblock.events as usize] {
                let block: BlockId = event.block().ok_or("A frame event is in a superblock.")?;
                let (inner, outer) = (block.coded, superblock.coded);
                assert!(
                    inner.x >= outer.x
                        && inner.y >= outer.y
                        && inner.x + inner.width <= outer.x + outer.width
                        && inner.y + inner.height <= outer.y + outer.height,
                    "{block:?} is outside {outer:?}"
                );
            }
        }
        assert_eq!(indexed, entry.events);
    }
    Ok(())
}

#[test]
fn trials_are_not_committed_decisions() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 2, Some(all_frames()), None)?;
    let events = encode.events()?;
    let committed: BTreeSet<_> = events
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Committed(node) => Some(format!("{:?}", node.block)),
            _ => None,
        })
        .collect();
    let mut partition = BTreeMap::new();
    let mut mode = BTreeMap::new();
    let mut tried_only = 0;
    for event in &events {
        match event {
            TraceEvent::Partition(trial) => {
                *partition.entry(format!("{:?}", trial.outcome)).or_insert(0) += 1;
                // A shape that the search did not try has no cost.
                if matches!(
                    trial.outcome,
                    TracePartitionOutcome::PrunedEarlyExit
                        | TracePartitionOutcome::PrunedExtendedMargin
                        | TracePartitionOutcome::PrunedNoneBreakout
                ) {
                    assert_eq!(trial.cost, None, "{trial:?}");
                }
                tried_only += usize::from(!committed.contains(&format!("{:?}", trial.block)));
            }
            TraceEvent::Mode(trial) => {
                *mode.entry(format!("{:?}", trial.outcome)).or_insert(0) += 1;
                assert!(trial.planes.contains(&true));
            }
            _ => {}
        }
    }
    // The search tried more than it selected, and tried blocks that the
    // output does not code.
    let selected = partition["Selected"];
    assert!(
        partition.values().sum::<usize>() > selected,
        "{partition:?}"
    );
    let chosen = mode[&format!("{:?}", Some(TraceModeOutcome::Selected))];
    assert!(
        chosen > 0 && mode.values().sum::<usize>() > chosen,
        "{mode:?}"
    );
    assert!(tried_only > 0);
    let counts = written(&encode.report)?.counts;
    assert_eq!(
        counts.partition_trials,
        partition.values().sum::<usize>() as u64
    );
    assert_eq!(counts.mode_trials, mode.values().sum::<usize>() as u64);
    Ok(())
}

fn redigest(bytes: &mut [u8]) {
    let hashed = bytes.len() - DIGEST_BYTES;
    let digest = Sha256::digest(&bytes[..hashed]);
    bytes[hashed..].copy_from_slice(&digest);
}

#[test]
fn a_sidecar_attaches_only_to_its_own_encode() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 2, Some(all_frames()), None)?;
    let job = association(&encode.job)?;
    assert!(check(&job).is_ok());

    // Another output, source, configuration or codec.
    let other = Encode::new(
        8,
        OutputKind::Ivf,
        2,
        None,
        Some(|settings| {
            settings.base.crf = Crf::new(31)?;
            Ok(())
        }),
    )?;
    let mut wrong = job.clone();
    wrong.output = other.job.destination.clone();
    assert_eq!(check(&wrong), Err(TraceRefusal::WrongOutput));
    let mut wrong = job.clone();
    wrong.source = other.job.source.clone();
    wrong.fingerprint = other.job.fingerprint;
    assert_eq!(check(&wrong), Err(TraceRefusal::WrongSource));
    let mut wrong = job.clone();
    wrong.settings = other.job.settings.clone();
    assert_eq!(check(&wrong), Err(TraceRefusal::WrongConfiguration));
    let mut wrong = job.clone();
    wrong.options.codec_revision = "0".repeat(40);
    assert!(matches!(
        check(&wrong),
        Err(TraceRefusal::WrongCodec { .. })
    ));
    let mut newer = options_identity();
    newer.schema += 1;
    assert!(matches!(
        associate(&job, &newer, &|| false),
        Err(TraceRefusal::WrongCodec { .. })
    ));
    assert!(matches!(
        associate(&job, &options_identity(), &|| true),
        Err(TraceRefusal::Unreadable { .. })
    ));

    // The sidecar file is damaged, or is not a sidecar of this schema.
    let path = sidecar_path(&encode.output()?);
    let good = fs::read(&path)?;
    let header = encode.sidecar()?.header();
    let corrupt = |bytes: &[u8]| -> TestResult<TraceRefusal> {
        fs::write(&path, bytes)?;
        Ok(check(&job).err().ok_or("The damaged sidecar attached.")?)
    };
    let is_corrupt = |refusal| matches!(refusal, TraceRefusal::Corrupt { .. });
    let event = usize::try_from(header.events_offset())?;
    let mut flipped = good.clone();
    flipped[event + EVENT_BYTES] ^= 1;
    assert!(is_corrupt(corrupt(&flipped)?));
    assert!(is_corrupt(corrupt(&good[..good.len() - 1])?));
    assert!(is_corrupt(corrupt(&[good.as_slice(), &[0]].concat())?));
    assert!(is_corrupt(corrupt(&good[..20])?));
    assert!(is_corrupt(corrupt(b"")?));
    // The digest is right, but a record, a table or the manifest is not.
    let mut record = good.clone();
    record[event] = 9;
    redigest(&mut record);
    assert!(is_corrupt(corrupt(&record)?));
    let mut table = good.clone();
    table[usize::try_from(header.frames_offset())?] ^= 1;
    redigest(&mut table);
    assert!(is_corrupt(corrupt(&table)?));
    let manifest = 40..40 + header.manifest_bytes as usize;
    let mut text = good.clone();
    text[manifest.start] = b'[';
    redigest(&mut text);
    assert!(is_corrupt(corrupt(&text)?));
    // A header that asks for more than a reader accepts is refused before a read.
    let mut huge = good.clone();
    huge[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(is_corrupt(corrupt(&huge)?));
    assert!(SidecarHeader::decode(huge[..40].try_into()?).is_err());

    let mut version = good.clone();
    version[8] = 3;
    assert_eq!(corrupt(&version)?, TraceRefusal::UnknownSchema { found: 3 });
    let schema = good[manifest.clone()]
        .windows(10)
        .position(|window| window == br#"{"schema":"#)
        .ok_or("The manifest does not start with its schema.")?;
    let mut future = good.clone();
    future[manifest.start + schema + 10] = b'7';
    redigest(&mut future);
    assert_eq!(corrupt(&future)?, TraceRefusal::UnknownSchema { found: 7 });

    // The files of the job changed after the encode.
    fs::write(&path, &good)?;
    assert!(check(&job).is_ok());
    let source = encode.job.source.to_path_buf()?;
    let mut changed = fs::read(&source)?;
    changed.push(0);
    fs::write(&source, changed)?;
    assert_eq!(check(&job), Err(TraceRefusal::WrongSource));
    fs::remove_file(&source)?;
    assert!(matches!(check(&job), Err(TraceRefusal::Unreadable { .. })));
    fs::remove_file(&path)?;
    assert!(matches!(check(&job), Err(TraceRefusal::Unreadable { .. })));
    Ok(())
}

/// The header limits alone accept as many frames as events, beside the
/// superblocks. The full reader refuses such a file: each frame and each
/// superblock is one of the events.
#[test]
fn the_reader_refuses_more_frames_and_superblocks_than_events() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 2, Some(all_frames()), None)?;
    let path = sidecar_path(&encode.output()?);
    let good = fs::read(&path)?;
    let sidecar = encode.sidecar()?;
    let header = sidecar.header();
    let mut crowded_manifest = sidecar.manifest().clone();
    crowded_manifest.counts.frames = header.events;
    let json = serde_json::to_vec(&crowded_manifest)?;
    let crowded = SidecarHeader {
        manifest_bytes: u32::try_from(json.len())?,
        frames: header.events,
        ..header
    };
    assert!(crowded.frames + crowded.superblocks > crowded.events);
    assert!(SidecarHeader::decode(&crowded.encode()).is_ok());
    let at = |offset: u64| usize::try_from(offset);
    let frames = at(header.frames_offset())?;
    let superblocks = at(header.superblocks_offset())?;
    let mut bytes = crowded.encode().to_vec();
    bytes.extend_from_slice(&json);
    bytes.extend_from_slice(&good[frames..superblocks]);
    for _ in header.frames..crowded.frames {
        bytes.extend_from_slice(&good[frames..frames + FRAME_ENTRY_BYTES]);
    }
    bytes.extend_from_slice(&good[superblocks..at(header.digest_offset())?]);
    bytes.extend_from_slice(&[0; DIGEST_BYTES]);
    assert_eq!(bytes.len() as u64, crowded.file_bytes());
    redigest(&mut bytes);
    fs::write(&path, &bytes)?;
    assert_eq!(
        check(&association(&encode.job)?),
        Err(TraceRefusal::corrupt(
            "The manifest of the trace does not agree with its header."
        ))
    );
    Ok(())
}

#[test]
fn reads_are_bounded_and_inside_the_sidecar() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let sidecar = encode.sidecar()?;
    let header = sidecar.header();
    assert!(header.events > 2);
    assert!(sidecar.events(header.events - 1, 2).is_err());
    assert!(sidecar.events(u64::MAX, 1).is_err());
    assert!(sidecar.superblocks(header.superblocks, 1).is_err());
    assert_eq!(sidecar.events(header.events, 0), Ok(&[][..]));
    assert_eq!(sidecar.events(header.events - 1, 1).map(<[_]>::len), Ok(1));
    Ok(())
}

#[test]
fn a_traced_job_announces_its_trace_temporary_file_before_it_encodes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.y4m");
    clip(&source, 8, 2)?;
    let destination = dir.path().join("output.ivf");
    let mut job = spec(&source, &destination, OutputKind::Ivf)?;
    job.trace = Some(Box::new(all_frames()));
    let mut announced = Vec::new();
    let mut progress_before = None;
    let end = run(&job, &AtomicBool::new(false), &mut |event| match event {
        Event::Working { partial } => {
            let path = partial.to_path_buf().ok();
            // Both files exist at their announcement.
            announced.push(path.filter(|path| path.is_file()));
            progress_before.get_or_insert(false);
        }
        Event::Progress { .. } => {
            progress_before.get_or_insert(true);
        }
        _ => {}
    });
    assert!(matches!(end, Event::Completed { .. }), "{end:?}");
    assert_eq!(progress_before, Some(false));
    let [Some(output), Some(trace)] = &announced[..] else {
        return Err(format!("{announced:?}").into());
    };
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let (output, trace) = (
        name(output).unwrap_or_default(),
        name(trace).unwrap_or_default(),
    );
    assert!(
        output.starts_with(".output.ivf.") && output.ends_with(".partial"),
        "{output}"
    );
    assert!(
        trace.starts_with(".output.ivf.splot-trace.") && trace.ends_with(".partial"),
        "{trace}"
    );
    // After the end, both are published or gone.
    assert_eq!(
        names(dir.path())?,
        ["output.ivf", "output.ivf.splot-trace", "source.y4m"]
    );
    Ok(())
}

#[test]
fn a_change_after_the_check_does_not_reach_the_checked_records() -> TestResult {
    let encode = Encode::new(8, OutputKind::Ivf, 1, Some(all_frames()), None)?;
    let expected = encode.events()?;
    let sidecar = encode.sidecar()?;
    // Another process changes an event record after the one read.
    let path = sidecar_path(&encode.output()?);
    let mut changed = fs::read(&path)?;
    let event = usize::try_from(sidecar.header().events_offset())?;
    changed[event + EVENT_BYTES] ^= 1;
    redigest(&mut changed);
    fs::write(&path, &changed)?;
    let total = u32::try_from(sidecar.header().events)?;
    assert_eq!(sidecar.events(0, total), Ok(expected.as_slice()));
    // A new read sees the change.
    let reread =
        Sidecar::open(&path, &|| false).map(|again| again.events(0, total).map(<[_]>::to_vec));
    assert_ne!(reread, Ok(Ok(expected)));
    Ok(())
}

#[test]
fn a_budget_stops_the_capture_and_keeps_the_encode() -> TestResult {
    let plain = Encode::new(8, OutputKind::Ivf, 2, None, None)?;
    let request = TraceRequest {
        max_events: 40,
        ..all_frames()
    };
    let traced = Encode::new(8, OutputKind::Ivf, 2, Some(request), None)?;
    assert!(fs::read(plain.output()?)? == fs::read(traced.output()?)?);
    let summary = written(&traced.report)?;
    assert_eq!(summary.status, TraceStatus::Partial(TraceStop::Budget));
    assert_eq!(summary.counts.events(), 40);
    assert!(summary.dropped_events > 0);
    // The capture stops at the first event that does not fit. The second
    // frame is not traced.
    assert_eq!(summary.counts.frames, 1);
    // A full event budget stays inside the bound of the storage estimate.
    assert!(summary.bytes <= request.max_sidecar_bytes());
    assert!(check(&association(&traced.job)?).is_ok());
    // A file with more events than its request is refused: the bound of the
    // storage estimate does not hold for it.
    let path = sidecar_path(&traced.output()?);
    let mut over = fs::read(&path)?;
    let limit = over
        .windows(15)
        .position(|window| window == br#""max_events":40"#)
        .ok_or("The manifest has no event limit.")?;
    over[limit + 13..limit + 15].copy_from_slice(b"39");
    redigest(&mut over);
    fs::write(&path, &over)?;
    assert_eq!(
        check(&association(&traced.job)?),
        Err(TraceRefusal::corrupt(
            "The trace has more events than the event limit of its request."
        ))
    );

    // A region and one kind limit the events of a complete trace.
    let region = BlockRect {
        x: 0,
        y: 0,
        width: 16,
        height: 16,
    };
    let mut request = all_frames();
    request.region = Some(region);
    request.kinds.partition_trials = false;
    request.kinds.mode_trials = false;
    let regional = Encode::new(8, OutputKind::Ivf, 2, Some(request), None)?;
    let summary = written(&regional.report)?;
    assert_eq!(summary.status, TraceStatus::Complete);
    assert_eq!(
        (summary.counts.partition_trials, summary.counts.mode_trials),
        (0, 0)
    );
    for event in regional.events()? {
        if let Some(block) = event.block() {
            assert!(block.coded.x < 16 && block.coded.y < 16, "{block:?}");
        }
    }

    // Frames after the end of the source give a sidecar that says so.
    let request = TraceRequest {
        first_frame: 10,
        ..all_frames()
    };
    let late = Encode::new(8, OutputKind::Ivf, 2, Some(request), None)?;
    let summary = written(&late.report)?;
    assert_eq!(summary.status, TraceStatus::Dropped(TraceStop::NoFrame));
    assert_eq!(summary.counts.events(), 0);
    assert!(check(&association(&late.job)?).is_ok());
    Ok(())
}

#[test]
fn a_trace_that_cannot_be_published_does_not_fail_the_encode() -> TestResult {
    let plain = Encode::new(8, OutputKind::Ivf, 2, None, None)?;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.y4m");
    clip(&source, 8, 2)?;
    let output = dir.path().join("output.ivf");
    let mut job = spec(&source, &output, OutputKind::Ivf)?;
    job.trace = Some(Box::new(all_frames()));
    // Another file has the name of the sidecar. Studio does not replace it.
    let taken = sidecar_path(&output);
    fs::write(&taken, b"not a trace")?;
    let report = completed(&job)?;
    assert!(fs::read(&output)? == fs::read(plain.output()?)?);
    assert!(
        matches!(&report.trace, Some(TraceOutcome::NotWritten { reason }) if !reason.is_empty()),
        "{:?}",
        report.trace
    );
    assert_eq!(fs::read(&taken)?, b"not a trace");
    assert_eq!(
        names(dir.path())?,
        ["output.ivf", "output.ivf.splot-trace", "source.y4m"]
    );
    assert!(matches!(
        check(&association(&job)?),
        Err(TraceRefusal::Corrupt { .. })
    ));
    // A folder with the name of the sidecar is not opened as a trace.
    fs::remove_file(&taken)?;
    fs::create_dir(&taken)?;
    assert!(matches!(
        check(&association(&job)?),
        Err(TraceRefusal::Unreadable { .. })
    ));
    Ok(())
}

struct CancelAt {
    flag: AtomicBool,
    packets: std::sync::atomic::AtomicU32,
}

impl Control for CancelAt {
    fn cancel_flag(&self) -> &AtomicBool {
        &self.flag
    }

    fn packet_written(&self, _: &splot_encode::Packet) {
        if self.packets.fetch_add(1, Ordering::Relaxed) == 0 {
            self.flag.store(true, Ordering::Relaxed);
        }
    }
}

#[test]
fn a_cancelled_or_failed_encode_leaves_no_output_and_no_trace() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.y4m");
    clip(&source, 8, 3)?;
    let mut job = spec(&source, &dir.path().join("output.ivf"), OutputKind::Ivf)?;
    job.trace = Some(Box::new(all_frames()));

    let control = CancelAt {
        flag: AtomicBool::new(false),
        packets: 0.into(),
    };
    assert_eq!(run(&job, &control, &mut |_| {}), Event::Cancelled);
    assert_eq!(names(dir.path())?, ["source.y4m"]);

    // The codec refuses the second frame of a single picture.
    let mut failing = job.clone();
    failing
        .settings
        .values
        .insert("single_picture".into(), OptionValue::Bool(true));
    let end = run(&failing, &AtomicBool::new(false), &mut |_| {});
    assert!(
        matches!(&end, Event::Failed { failure, .. } if failure.code == FailureCode::Encoder),
        "{end:?}"
    );
    assert_eq!(names(dir.path())?, ["source.y4m"]);

    // A first pass writes no stream: it refuses a capture.
    let mut pass = job.clone();
    pass.purpose = JobPurpose::FirstPass;
    let end = run(&pass, &AtomicBool::new(false), &mut |_| {});
    assert!(
        matches!(&end, Event::Failed { failure, .. } if failure.code == FailureCode::InvalidSettings
            && failure.message.starts_with("trace:")),
        "{end:?}"
    );

    // A request outside its limits is refused before the output exists.
    let mut invalid = job.clone();
    invalid.trace = Some(Box::new(TraceRequest {
        frame_count: 0,
        ..all_frames()
    }));
    let end = run(&invalid, &AtomicBool::new(false), &mut |_| {});
    assert!(
        matches!(&end, Event::Failed { failure, .. } if failure.code == FailureCode::InvalidSettings
            && failure.message.starts_with("trace:")),
        "{end:?}"
    );
    assert_eq!(names(dir.path())?, ["source.y4m"]);
    Ok(())
}

/// A constant bitrate that the first coding of some frames exceeds.
fn tight_rate(settings: &mut OptionRequest) -> TestResult {
    settings.values.insert(
        "rate_control".into(),
        serde_json::from_value(serde_json::json!({
            "mode": "cbr", "bitrate_kbps": 16, "buffer_ms": 100, "initial_ms": 50
        }))?,
    );
    Ok(())
}

#[test]
fn a_replaced_coding_is_a_frame_event_without_blocks() -> TestResult {
    let plain = Encode::new(8, OutputKind::Ivf, 6, None, Some(tight_rate))?;
    let traced = Encode::new(8, OutputKind::Ivf, 6, Some(all_frames()), Some(tight_rate))?;
    assert!(fs::read(plain.output()?)? == fs::read(traced.output()?)?);
    let summary = written(&traced.report)?;
    assert_eq!(summary.status, TraceStatus::Complete);
    assert!(summary.counts.recoded > 0, "{summary:?}");

    let sidecar = traced.sidecar()?;
    let entries = sidecar.frames();
    let mut codings = BTreeMap::<u64, Vec<_>>::new();
    for entry in entries {
        let first = sidecar
            .events(entry.first_event, 1)
            .map_err(|e| format!("{e:?}"))?;
        let [TraceEvent::Frame(frame)] = first[..] else {
            return Err(format!("{first:?}").into());
        };
        codings
            .entry(entry.display_index)
            .or_default()
            .push((*entry, frame));
    }
    assert_eq!(codings.len(), 6);
    let mut recoded = 0;
    for (display, codings) in codings {
        let (last, earlier) = codings.split_last().ok_or("A frame has no coding.")?;
        // Only the last coding of a frame is in the output and has blocks.
        assert!(last.0.committed && last.0.events > 1, "frame {display}");
        assert!(matches!(
            last.1.outcome,
            TraceFrameOutcome::Committed { .. }
        ));
        for (attempt, (entry, frame)) in earlier.iter().enumerate() {
            recoded += 1;
            assert_eq!(frame.outcome, TraceFrameOutcome::Recoded);
            assert_eq!(
                (entry.committed, entry.events, entry.superblocks),
                (false, 1, 0)
            );
            assert_eq!(frame.attempt as usize, attempt);
            // The measured size was over the room of the buffer model, and
            // the next coding has a coarser quantizer.
            let room = frame
                .buffer_room_bits
                .ok_or("A replaced coding has no buffer room.")?;
            assert!(frame.bits > room, "{frame:?}");
            assert!(codings[attempt + 1].1.qindex > frame.qindex);
        }
        assert_eq!(last.1.attempt as usize, earlier.len());
    }
    assert_eq!(summary.counts.recoded, recoded);
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_windows_writer_can_prevent_capture_without_preventing_the_encode() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("input.y4m");
    clip(&source, 8, 1)?;
    let plain = dir.path().join("plain.ivf");
    let traced = dir.path().join("traced.ivf");
    let mut job = spec(&source, &traced, OutputKind::Ivf)?;
    job.trace = Some(Box::new(all_frames()));
    let writer = File::options().write(true).open(&source)?;
    completed(&spec(&source, &plain, OutputKind::Ivf)?)?;
    let result = completed(&job)?;
    assert!(
        matches!(result.trace,Some(TraceOutcome::NotWritten{reason}) if reason.contains("held the source"))
    );
    assert!(!sidecar_path(&traced).exists());
    assert_eq!(fs::read(plain)?, fs::read(traced)?);
    drop(writer);
    job.destination = WirePath::from_path(&dir.path().join("retry.ivf"));
    assert!(written(&completed(&job)?)?.record_digest.is_some());
    Ok(())
}
