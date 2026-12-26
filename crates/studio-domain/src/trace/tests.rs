// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::record::*;
use super::*;
use crate::blocks::{BlockId, BlockTree, BlockVector};
use crate::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn block(x: u32) -> BlockId {
    BlockId {
        tile: 3,
        tree: BlockTree::Luma,
        coded: BlockRect {
            x,
            y: 64,
            width: 16,
            height: 8,
        },
    }
}

fn cost() -> TraceCost {
    TraceCost {
        rate: u64::MAX,
        distortion: 7,
        cost: u128::MAX - 5,
    }
}

fn candidates() -> Vec<TraceCandidate> {
    let interintra = Some(TraceInterIntra {
        mode: 3,
        wedge: Some(15),
    });
    let predictions = [
        TracePrediction::Intra(TraceIntra {
            y_mode: TraceIntraMode::Paeth,
            angle_delta: -3,
            chroma: TraceChroma::Cfl {
                alpha_u: -16,
                alpha_v: 16,
            },
            mrl_index: 3,
            mrl_secondary: true,
            fsc: true,
            dip: Some(TraceDip {
                mode: 0,
                transpose: false,
            }),
            palette_colors: Some(8),
            dpcm_y: true,
            dpcm_uv: true,
        }),
        TracePrediction::Intra(TraceIntra {
            y_mode: TraceIntraMode::Dc,
            angle_delta: 0,
            chroma: TraceChroma::Mode {
                mode: TraceIntraMode::SmoothHorizontal,
            },
            mrl_index: 0,
            mrl_secondary: false,
            fsc: false,
            dip: None,
            palette_colors: None,
            dpcm_y: false,
            dpcm_uv: false,
        }),
        TracePrediction::IntraBlockCopy {
            vector: BlockVector {
                col: i32::MIN,
                row: i32::MAX,
            },
            drl: 2,
            morph: true,
        },
        TracePrediction::Single(TraceSingle {
            reference: 6,
            mode: TraceInterMode::New,
            drl: 3,
            vector: BlockVector { col: -9, row: 12 },
            filter: TraceFilter::Bilinear,
            precision: Some(4),
            amvd: true,
            interintra,
            bawp: Some(TraceBawp {
                explicit_scale: Some(false),
                chroma: true,
            }),
        }),
        TracePrediction::Compound(TraceCompound {
            references: [1, 6],
            mode: TraceCompoundMode::JointNew,
            drl: [2, 5],
            vectors: [
                BlockVector { col: 1, row: -1 },
                BlockVector { col: -2, row: 2 },
            ],
            jmvd_scale_mode: 4,
            amvd: true,
            filter: TraceFilter::EightTapSharp,
            optflow: true,
            refinemv: true,
            local_warp: true,
            blend: TraceBlend::Wedge {
                index: 15,
                sign: true,
            },
        }),
        TracePrediction::Warp(TraceWarp {
            reference: 2,
            model: TraceWarpModel::Delta {
                high_precision: true,
                values: [i32::MIN, -1, 1, i32::MAX],
            },
            warp_idx: 1,
            drl: 2,
            vector: Some(BlockVector { col: 0, row: 0 }),
            precision: Some(1),
            interintra,
        }),
        TracePrediction::SkipMode { drl: 1 },
    ];
    predictions
        .into_iter()
        .map(|prediction| TraceCandidate {
            prediction,
            tx_partition: TraceTxPartition::Vert5,
            lossless_tx_size: true,
        })
        .collect()
}

fn events() -> Vec<TraceEvent> {
    let frame = |outcome| {
        TraceEvent::Frame(TraceFrame {
            coding_index: u64::MAX,
            display_index: 9,
            planned_type: TraceFrameType::Inter,
            layer: 3,
            complexity: u64::MAX,
            min_complexity: 1,
            qindex_offset: i16::MIN,
            bit_depth: 10,
            pts: u64::MAX,
            attempt: u32::MAX,
            qindex: 255,
            bits: u64::MAX,
            buffer_room_bits: Some(0),
            outcome,
        })
    };
    let mut events = vec![
        frame(TraceFrameOutcome::Recoded),
        frame(TraceFrameOutcome::Committed {
            frame_type: TraceFrameType::Key,
            packet: u64::MAX,
            offset: u64::MAX,
            tip_output: true,
        }),
        TraceEvent::Superblock(TraceSuperblock {
            block: block(0),
            qindex: 200,
            lambda_q16: u64::MAX,
            segment: Some(7),
        }),
        TraceEvent::Partition(TracePartitionTrial {
            block: block(16),
            partition: TracePartition::Vert4B,
            cost: None,
            outcome: TracePartitionOutcome::PrunedNoneBreakout,
        }),
        TraceEvent::Partition(TracePartitionTrial {
            block: block(16),
            partition: TracePartition::Split,
            cost: Some(cost()),
            outcome: TracePartitionOutcome::Selected,
        }),
        TraceEvent::Committed(TraceCommitted {
            block: block(32),
            data: TraceCommittedData::Partition(TracePartition::Horz3),
        }),
    ];
    for candidate in candidates() {
        for stage in [TraceStage::Full, TraceStage::Estimated] {
            events.push(TraceEvent::Mode(TraceModeTrial {
                block: block(48),
                candidate,
                planes: [true, false, true],
                stage,
                cost: cost(),
                outcome: Some(TraceModeOutcome::Pruned),
            }));
        }
        events.push(TraceEvent::Committed(TraceCommitted {
            block: block(48),
            data: TraceCommittedData::Block(candidate),
        }));
    }
    events
}

#[test]
fn every_event_shape_round_trips_through_its_record_and_through_json() -> TestResult {
    for event in events() {
        let record = event.encode()?;
        assert_eq!(TraceEvent::decode(&record), Ok(event), "{event:?}");
        let json = serde_json::to_string(&event)?;
        assert_eq!(serde_json::from_str::<TraceEvent>(&json)?, event, "{json}");
    }
    let unknown = TraceEvent::Mode(TraceModeTrial {
        block: block(0),
        candidate: candidates().remove(1),
        planes: [true, true, true],
        stage: TraceStage::Deadzone,
        cost: cost(),
        outcome: None,
    });
    let TraceEvent::Mode(read) = TraceEvent::decode(&unknown.encode()?)? else {
        return Err("Expected a mode trial.".into());
    };
    assert_eq!(read.outcome, None);
    assert_eq!(read.stage, TraceStage::Deadzone);
    Ok(())
}

#[test]
fn a_record_with_a_byte_out_of_place_is_refused() -> TestResult {
    for event in events() {
        let record = event.encode()?;
        // No padding byte and no code out of its table is accepted.
        let mut padded = record;
        padded[EVENT_BYTES - 1] = 1;
        assert_eq!(TraceEvent::decode(&padded), Err(InvalidRecord));
        let mut kind = record;
        kind[0] = 6;
        assert_eq!(TraceEvent::decode(&kind), Err(InvalidRecord));
        // Any single changed byte gives another event or a refusal, never a panic.
        for at in 0..EVENT_BYTES {
            let mut changed = record;
            changed[at] ^= 0xff;
            assert_ne!(TraceEvent::decode(&changed), Ok(event), "byte {at}");
        }
    }
    assert_eq!(TraceEvent::decode(&[0; EVENT_BYTES]), Err(InvalidRecord));
    Ok(())
}

#[test]
fn table_entries_round_trip_and_refuse_invalid_values() {
    let frame = FrameEntry {
        display_index: 5,
        coding_index: u64::MAX,
        first_event: 7,
        events: 9,
        first_superblock: 11,
        superblocks: u32::MAX,
        attempt: 2,
        committed: true,
    };
    assert_eq!(FrameEntry::decode(&frame.encode()), Ok(frame));
    let mut bytes = frame.encode();
    bytes[FRAME_ENTRY_BYTES - 1] = 1;
    assert_eq!(FrameEntry::decode(&bytes), Err(InvalidRecord));

    let superblock = SuperblockEntry {
        first_event: u64::MAX,
        events: 4,
        tile: 1,
        coded: block(64).coded,
    };
    assert_eq!(
        SuperblockEntry::decode(&superblock.encode()),
        Ok(superblock)
    );
    // A rectangle without an area is not a superblock.
    assert_eq!(
        SuperblockEntry::decode(&[0; SUPERBLOCK_ENTRY_BYTES]),
        Err(InvalidRecord)
    );
}

#[test]
fn the_header_bounds_each_count_before_a_reader_allocates() {
    let header = SidecarHeader {
        schema: TRACE_SCHEMA_VERSION,
        manifest_bytes: 100,
        frames: 2,
        superblocks: 3,
        events: 10,
    };
    let bytes = header.encode();
    assert_eq!(SidecarHeader::decode(&bytes), Ok(header));
    assert_eq!(header.frames_offset(), 140);
    assert_eq!(header.superblocks_offset(), 140 + 2 * 56);
    assert_eq!(header.events_offset(), 140 + 2 * 56 + 3 * 32);
    assert_eq!(header.file_bytes(), 140 + 2 * 56 + 3 * 32 + 10 * 128 + 32);

    let refused = |edit: fn(&mut SidecarHeader)| {
        let mut header = header;
        edit(&mut header);
        SidecarHeader::decode(&header.encode())
    };
    for edit in [
        (|header| header.manifest_bytes = 0) as fn(&mut SidecarHeader),
        |header| header.manifest_bytes = MAX_MANIFEST_BYTES + 1,
        |header| header.events = u64::from(MAX_TRACE_EVENTS) + 1,
        |header| header.frames = 11,
        |header| header.superblocks = u64::MAX,
    ] {
        assert!(matches!(refused(edit), Err(TraceRefusal::Corrupt { .. })));
    }
    let mut magic = bytes;
    magic[0] = b'X';
    assert!(matches!(
        SidecarHeader::decode(&magic),
        Err(TraceRefusal::Corrupt { .. })
    ));
    let mut version = bytes;
    let found = TRACE_SCHEMA_VERSION + 1;
    version[8..12].copy_from_slice(&found.to_le_bytes());
    assert_eq!(
        SidecarHeader::decode(&version),
        Err(TraceRefusal::UnknownSchema { found })
    );

    // Manifest counts are untrusted: their sum saturates and does not panic.
    let huge = TraceCounts {
        frames: u64::MAX,
        superblocks: u64::MAX,
        ..TraceCounts::default()
    };
    assert_eq!(huge.events(), u64::MAX);
}

#[test]
fn a_request_bounds_its_range_region_and_budgets() {
    let request = TraceRequest::default();
    assert!(request.is_valid());
    assert_eq!(request.frame_count, 1);
    let invalid = [
        TraceRequest {
            frame_count: 0,
            ..request
        },
        TraceRequest {
            first_frame: u64::MAX,
            ..request
        },
        TraceRequest {
            region: Some(BlockRect {
                x: 0,
                y: 0,
                width: 0,
                height: 8,
            }),
            ..request
        },
        TraceRequest {
            max_events: 0,
            ..request
        },
        TraceRequest {
            max_events: MAX_TRACE_EVENTS + 1,
            ..request
        },
        TraceRequest {
            max_bytes: MIN_TRACE_BYTES - 1,
            ..request
        },
        TraceRequest {
            max_bytes: MAX_TRACE_BYTES + 1,
            ..request
        },
    ];
    for request in invalid {
        assert!(!request.is_valid(), "{request:?}");
    }
}

fn settings(crf: u8) -> Result<OptionRequest, crate::settings::SettingsError> {
    Ok(EncoderSettings {
        output: OutputKind::Ivf,
        preset: SpeedPreset::new(10)?,
        crf: Crf::new(crf)?,
    }
    .into())
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_sidecar_attaches_only_to_the_encode_that_it_names() -> TestResult {
    let options = OptionsIdentity {
        schema: 4,
        codec_revision: "abc".into(),
    };
    let output = FileDigest {
        sha256: "00".repeat(32),
        bytes: 900,
    };
    let fingerprint = SourceFingerprint {
        len: 4000,
        modified: Some((10, 20)),
    };
    let job = TraceAssociation {
        sidecar: WirePath::Utf8("out.ivf.splot-trace".into()),
        output: WirePath::Utf8("out.ivf".into()),
        source: WirePath::Utf8("in.y4m".into()),
        fingerprint,
        video_stream: 0,
        settings: settings(30)?,
        options: options.clone(),
    };
    let manifest = TraceManifest {
        schema: LEGACY_TRACE_SCHEMA,
        pairing: None,
        engine: BuildIdentity {
            name: "engine".into(),
            version: "0.1.0".into(),
        },
        identity: TraceIdentity {
            output: output.clone(),
            output_frames: 2,
            source: fingerprint,
            video_stream: 0,
            settings: settings(30)?,
            options: options.clone(),
        },
        effective: Vec::new(),
        preprocessing: BTreeMap::new(),
        request: TraceRequest::default(),
        status: TraceStatus::Partial(TraceStop::Budget),
        truncation: TruncationPolicy::StopAtFirstOverflow,
        counts: TraceCounts::default(),
        dropped_events: 3,
    };
    let evidence = TraceEvidence {
        output: &output,
        source: fingerprint,
        job: &job,
        engine: &options,
    };
    assert_eq!(manifest.attaches_to(&evidence), Ok(()));
    let json = serde_json::to_string(&manifest)?;
    assert_eq!(serde_json::from_str::<TraceManifest>(&json)?, manifest);
    assert!(json.contains(r#""status":{"state":"partial","stop":"budget"}"#));

    let other_output = FileDigest {
        sha256: "11".repeat(32),
        bytes: 900,
    };
    assert_eq!(
        manifest.attaches_to(&TraceEvidence {
            output: &other_output,
            ..evidence
        }),
        Err(TraceRefusal::WrongOutput)
    );
    // The source of the job changed after the encode.
    let changed = SourceFingerprint {
        modified: Some((11, 0)),
        ..fingerprint
    };
    assert_eq!(
        manifest.attaches_to(&TraceEvidence {
            source: changed,
            ..evidence
        }),
        Err(TraceRefusal::WrongSource)
    );
    // The sidecar is of another source, stream, configuration or codec.
    let other =
        |edit: fn(&mut TraceAssociation) -> TestResult| -> Result<_, Box<dyn std::error::Error>> {
            let mut job = job.clone();
            edit(&mut job)?;
            Ok(manifest.attaches_to(&TraceEvidence {
                job: &job,
                ..evidence
            }))
        };
    assert_eq!(
        other(|job| {
            job.fingerprint.len += 1;
            Ok(())
        })?,
        Err(TraceRefusal::WrongSource)
    );
    assert_eq!(
        other(|job| {
            job.video_stream = 1;
            Ok(())
        })?,
        Err(TraceRefusal::WrongSource)
    );
    assert_eq!(
        other(|job| {
            job.settings = settings(31)?;
            Ok(())
        })?,
        Err(TraceRefusal::WrongConfiguration)
    );
    let wrong_codec = Err(TraceRefusal::WrongCodec {
        found: "abc".into(),
    });
    assert_eq!(
        other(|job| {
            job.options.codec_revision = "abd".into();
            Ok(())
        })?,
        wrong_codec
    );
    let newer = OptionsIdentity {
        schema: 5,
        codec_revision: "abc".into(),
    };
    assert_eq!(
        manifest.attaches_to(&TraceEvidence {
            engine: &newer,
            ..evidence
        }),
        wrong_codec
    );
    let mut unknown = manifest.clone();
    unknown.schema = TRACE_SCHEMA_VERSION + 1;
    assert_eq!(
        unknown.attaches_to(&evidence),
        Err(TraceRefusal::UnknownSchema {
            found: TRACE_SCHEMA_VERSION + 1
        })
    );
    Ok(())
}

#[test]
fn the_sidecar_path_appends_to_the_whole_output_name() {
    assert_eq!(
        sidecar_path(Path::new("/media/clip.final.ivf")),
        Path::new("/media/clip.final.ivf.splot-trace")
    );
}

/// The header arithmetic only. The engine reader refuses a file with more
/// events than its request, or more frames and superblocks than events.
#[test]
fn the_sidecar_bound_holds_for_a_header_whose_tables_fit_its_events() {
    let request = TraceRequest {
        max_events: 1000,
        ..TraceRequest::default()
    };
    let largest = |frames: u64, superblocks: u64| SidecarHeader {
        schema: TRACE_SCHEMA_VERSION,
        manifest_bytes: MAX_MANIFEST_BYTES,
        frames,
        superblocks,
        events: 1000,
    };
    // Each frame or superblock is one of the events.
    assert_eq!(largest(1000, 0).file_bytes(), request.max_sidecar_bytes());
    for (frames, superblocks) in [(0, 1000), (1, 999), (500, 500)] {
        assert!(largest(frames, superblocks).file_bytes() < request.max_sidecar_bytes());
    }
    // One more frame event is over the bound.
    let over = SidecarHeader {
        events: 1001,
        ..largest(1001, 0)
    };
    assert!(over.file_bytes() > request.max_sidecar_bytes());
}

#[test]
fn cost_changes_preserve_unsigned_extremes_and_exclude_other_domains() -> TestResult {
    use super::difference::{Change, Costs, Difference, Status};
    use super::pair::{Alignment, counterpart};
    let trial = TraceModeTrial {
        block: block(0),
        candidate: candidates().remove(0),
        planes: [true, false, false],
        stage: TraceStage::Full,
        cost: TraceCost {
            rate: 0,
            distortion: 0,
            cost: 0,
        },
        outcome: None,
    };
    let search = TraceSuperblock {
        block: trial.block,
        qindex: 200,
        lambda_q16: u64::MAX,
        segment: None,
    };
    let a = TraceEvent::Mode(trial);
    let b = TraceEvent::Mode(TraceModeTrial {
        cost: TraceCost {
            rate: u64::MAX,
            distortion: u64::MAX,
            cost: u128::MAX,
        },
        ..trial
    });
    let compare =
        |x: &TraceEvent, y: &TraceEvent, psy| Difference::between(x, y, Some([search; 2]), psy);
    let same = [Some(0); 2];
    let change = compare(&a, &b, same);
    assert_eq!(change.status, [Status::Unknown; 2]);
    assert!(matches!(
        change.costs,
        Costs::Comparable {
            total: Change::Increase(u128::MAX),
            ..
        }
    ));
    assert_eq!(
        serde_json::from_slice::<Difference>(&serde_json::to_vec(&change)?)?,
        change
    );
    assert!(matches!(
        compare(&b, &a, same).costs,
        Costs::Comparable {
            total: Change::Decrease(u128::MAX),
            ..
        }
    ));
    for other in [
        TraceModeTrial {
            stage: TraceStage::Deadzone,
            ..trial
        },
        TraceModeTrial {
            planes: [false, true, true],
            ..trial
        },
    ] {
        let other = TraceEvent::Mode(other);
        assert_eq!(
            counterpart(&a, &other, trial.block.coded),
            Some(Alignment::IncompatibleMode)
        );
        assert_eq!(compare(&a, &other, same).costs, Costs::Incompatible);
        assert_eq!(compare(&a, &other, same).lambda_q16, None);
    }
    for psy in [[None, None], [Some(0), None], [Some(0), Some(1)]] {
        assert_eq!(compare(&a, &b, psy).costs, Costs::Incompatible);
        assert_eq!(compare(&a, &b, psy).lambda_q16, None);
    }
    Ok(())
}
