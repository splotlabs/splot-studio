// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

/// The facts of a probe, without the canonical path.
fn probed(fingerprint: SourceFingerprint) -> SourceFacts {
    use crate::job::{ChromaLayout, Omissions, Rational, SourceReader};

    SourceFacts {
        reader: SourceReader::Y4m,
        fingerprint,
        video_stream: 0,
        video_tracks: Vec::new(),
        omissions: Omissions::default(),
        width: 2,
        height: 2,
        frame_rate: Rational { num: 1, den: 1 },
        pixel_aspect: None,
        bit_depth: 8,
        chroma: ChromaLayout::Monochrome,
        color: crate::job::SourceColor::default(),
        frame_count: None,
        disclosures: Vec::new(),
        file: None,
    }
}

/// One message of each kind that carries a canonical path, without the
/// path.
fn messages_with_canonical_paths() -> [Event; 11] {
    use crate::analysis::{Framing, ScanOutcome};
    use crate::compare::Clock;
    use crate::job::FailureCode;

    let fingerprint = SourceFingerprint {
        len: 4,
        modified: None,
    };
    let summary = DocumentSummary {
        fingerprint,
        digest: None,
        framing: Framing::Ivf,
        ivf_header: None,
        elements: 0,
        packets: 0,
        obus: 0,
        unparsed: 0,
        obu_types: Vec::new(),
        layers: Vec::new(),
        outcome: ScanOutcome::Scanning,
    };
    let facts = SideFacts {
        y4m_header_proof: None,
        file: None,
        fingerprint,
        digest: None,
        outputs: None,
        domain: None,
        clock: Clock::Absent,
        operating_points: Vec::new(),
    };
    let failure = Failure {
        code: FailureCode::SourceChanged,
        message: "m".into(),
    };
    [
        Event::CompareDescribed {
            codec_revision: "r".into(),
            facts: Box::new(facts),
        },
        Event::CompareFailed {
            code: AnalysisFailure::SourceChanged,
            message: "m".into(),
            file: None,
        },
        Event::CompareScanned {
            end: ScanEnd::Cancelled,
            files: [None, None],
        },
        Event::CompareMeasured {
            measured: 0,
            end: MetricEnd::Complete,
            files: [None, None],
            vmaf_runtime: None,
        },
        Event::PictureUnavailable {
            generation: 1,
            code: PictureFailure::SourceChanged,
            message: "m".into(),
            file: None,
            side: None,
        },
        Event::Failed {
            failure,
            file: None,
        },
        Event::Probed {
            facts: Box::new(probed(fingerprint)),
        },
        Event::AnalysisOpenProgress {
            document: 1,
            summary: Box::new(summary.clone()),
            file: None,
        },
        Event::AnalysisOpened {
            document: 1,
            summary: Box::new(summary),
            file: None,
        },
        Event::AnalysisFailed {
            document: 1,
            code: AnalysisFailure::SourceChanged,
            message: "m".into(),
            file: None,
        },
        Event::AnalysisChanged {
            document: 1,
            found: SourceFingerprint {
                len: 1,
                modified: None,
            },
            file: None,
        },
    ]
}

/// Item of #387: the messages of an engine that does not report the
/// canonical paths still parse. The paths are then unknown.
#[test]
fn messages_without_canonical_paths_parse() -> Result<(), serde_json::Error> {
    let events = messages_with_canonical_paths();
    let file = WirePath::Utf8("/media/a.ivf".into());
    for event in events {
        // Without a path, the message is the message of an older engine.
        let old = serde_json::to_value(&event)?;
        assert!(
            old.as_object()
                .is_some_and(|fields| !fields.contains_key("file")
                    && !fields.contains_key("files")
                    && fields
                        .get("facts")
                        .is_none_or(|facts| facts.get("file").is_none())),
            "{old}"
        );
        assert_eq!(serde_json::from_value::<Event>(old)?, event);
        // A path that the engine reports comes through.
        let mut reported = event;
        match &mut reported {
            Event::CompareDescribed { facts, .. } => facts.file = Some(file.clone()),
            Event::Probed { facts } => facts.file = Some(file.clone()),
            Event::CompareScanned { files, .. } | Event::CompareMeasured { files, .. } => {
                files[1] = Some(file.clone());
            }
            Event::PictureUnavailable {
                file: path, side, ..
            } => {
                *path = Some(file.clone());
                *side = Some(Side::B);
            }
            Event::CompareFailed { file: path, .. }
            | Event::Failed { file: path, .. }
            | Event::AnalysisOpenProgress { file: path, .. }
            | Event::AnalysisOpened { file: path, .. }
            | Event::AnalysisFailed { file: path, .. }
            | Event::AnalysisChanged { file: path, .. } => *path = Some(file.clone()),
            _ => unreachable!(),
        }
        let json = serde_json::to_string(&reported)?;
        assert_eq!(serde_json::from_str::<Event>(&json)?, reported);
    }
    let old = r#"{"type":"compare_failed","code":"source_changed","message":"m"}"#;
    assert_eq!(
        serde_json::from_str::<Event>(old)?,
        Event::CompareFailed {
            code: AnalysisFailure::SourceChanged,
            message: "m".into(),
            file: None,
        }
    );
    Ok(())
}
