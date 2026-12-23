// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use studio_domain::analysis::{RowFilter, SourceDigest};
use studio_domain::compare::metrics::MetricRequest;
use studio_domain::compare::scan::{Mismatch, SCAN_SCHEMA, ScanOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSetup, DifferenceDisplay, Reference, Side, StreamInput,
};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{PictureSurface, SamplePlane, SamplePoint};

use super::file::parse;
use super::*;
use crate::analysis::{self, Origin, Restore, Saved};
use crate::compare::pictures::{Mode, SavedView};
use crate::compare::{Compare, SavedComparison};
use crate::decisions::Decisions;
use crate::journal::{JournalDocument, JournalOrigin, JournalRead, JournalView, JournalWorkspace};
use crate::recovery::RestoredView;
use crate::testing::{Scratch, abs};
use crate::workspace::Workspace;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CODEC: &str = "0123456789abcdef0123456789abcdef01234567";

fn digest(byte: &str, bytes: u64) -> SourceDigest {
    SourceDigest {
        sha256: byte.repeat(32),
        bytes,
    }
}

fn fingerprint(len: u64) -> SourceFingerprint {
    SourceFingerprint {
        len,
        modified: Some((1_795_000_000, 0)),
    }
}

fn document(path: &Path, origin: JournalOrigin) -> JournalDocument {
    JournalDocument {
        source: WirePath::from_path(path),
        origin,
        read: Some(JournalRead {
            fingerprint: fingerprint(82),
            digest: Some(digest("ab", 82)),
            selected_element: Some(3),
            filter: RowFilter::default(),
            bytes_shown: false,
            tab: 5,
            layer: operating_point(),
            grain: studio_domain::preview::GrainPolicy::Skip,
            surface: studio_domain::preview::PictureSurface::V,
            zoom: 4,
        }),
    }
}

/// The second operating point of set 1.
const fn operating_point() -> LayerDecodeSelection {
    LayerDecodeSelection::OperatingPoint {
        scope: studio_domain::layers::LayerScope::Global,
        set: 1,
        point: 1,
    }
}

/// The timeline and its table are shown.
const fn layout() -> crate::analysis::Layout {
    crate::analysis::Layout {
        timeline: true,
        timeline_table: true,
    }
}

fn stream(path: &Path) -> StreamInput {
    StreamInput {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
        encode: None,
    }
}

fn comparison(a: &Path, b: &Path) -> SavedComparison {
    let mut setup = ComparisonSetup::new(Reference::Stream(stream(a)), stream(b));
    setup.basis = AlignmentBasis::AssumedOffset { offset: 2 };
    SavedComparison {
        setup,
        identity: None,
        position: None,
        view: SavedView {
            mode: Mode::Wipe,
            side: Side::A,
            surface: PictureSurface::U,
            zoom: 2,
            origin: Some((3, 4)),
            wipe: 250,
            display: DifferenceDisplay {
                signed: false,
                gain: 8,
            },
        },
    }
}

fn bookmark(name: &str, note: &str) -> Bookmark {
    Bookmark {
        note: note.into(),
        target: Target::Stream {
            name: name.into(),
            digest: digest("ab", 82),
            offset: 44,
            element: "OBU 3 \u{b7} OBU_FRAME".into(),
            output: Some(1),
            block: None,
            operation: None,
        },
    }
}

fn record() -> Record {
    Record {
        trace_pair: None,
        notes: "The second frame has a seam.\nCheck the tile edge.".into(),
        bookmarks: vec![bookmark("a.ivf", "Seam starts here")],
    }
}

fn saved_metrics(media: &Path) -> crate::metrics::SavedMetrics {
    crate::metrics::tests::saved(&media.join("a.ivf"), &media.join("b.ivf"))
}

fn mismatch(request: MetricRequest, sample: Mismatch, scanned_samples: u64) -> ScanResult {
    ScanResult {
        schema: SCAN_SCHEMA,
        identity: request.identity,
        format: request.format,
        coverage: request.coverage,
        scanned_pairs: 0,
        scanned_samples,
        outcome: ScanOutcome::FirstMismatch { sample },
    }
}

#[test]
fn first_difference_and_bookmark_survive_file_relocation() -> TestResult {
    let dir = Scratch::new("relocated-first-difference");
    let from = dir.path("old");
    let to = dir.path("new");
    fs::create_dir(&from)?;
    fs::create_dir(&to)?;
    for side in ["a", "b"] {
        fs::write(to.join(format!("{side}.ivf")), side)?;
    }
    let mut snapshot = snapshot(&from);
    let sample = Mismatch {
        output_a: 2,
        output_b: 0,
        point: SamplePoint {
            plane: SamplePlane::Y,
            x: 17,
            y: 9,
        },
        a: 64,
        b: 65,
        delta: 1,
    };
    let saved = mismatch(saved_metrics(&from).request, sample, 9 * 64 + 17 + 1);
    snapshot.first_difference = Some(Box::new(saved.clone()));
    snapshot.view.investigation.bookmarks.push(Bookmark {
        note: "One code value".into(),
        target: Target::Mismatch {
            name: "b.ivf".into(),
            result: Box::new(saved),
        },
    });
    let path = from.join("work.json");
    save(&path, snapshot, None)?;
    let bytes = fs::read(&path)?;
    let loaded = parse(&bytes, &to)?;
    let expected = mismatch(saved_metrics(&to).request, sample, 9 * 64 + 17 + 1);
    assert_eq!(loaded.first_difference.as_deref(), Some(&expected));
    assert!(matches!(&loaded.view.investigation.bookmarks[1].target,
            Target::Mismatch { result, .. } if **result == expected));
    let mut edited: Value = serde_json::from_slice(&bytes)?;
    edited["version"] = json!(9);
    assert!(matches!(
        parse(&serde_json::to_vec(&edited)?, &to),
        Err(FileError::Limit(_))
    ));
    edited["version"] = json!(VERSION);
    edited["first_difference"]["outcome"]["sample"]["delta"] = json!(2);
    assert!(matches!(
        parse(&serde_json::to_vec(&edited)?, &to),
        Err(FileError::Limit(_))
    ));
    Ok(())
}

#[test]
fn first_difference_formats_are_reserved_for_saved_evidence() -> TestResult {
    use crate::metrics::tests::{compared, session};

    let dir = Scratch::new("first-difference-format");
    let plain = snapshot(&dir.0);
    let write = |name, snapshot| -> Result<Value, Box<dyn std::error::Error>> {
        let path = dir.path(name);
        save(&path, snapshot, None)?;
        let bytes = fs::read(&path)?;
        parse(&bytes, &dir.0)?;
        Ok(serde_json::from_slice(&bytes)?)
    };

    let compare = compared((4, 10), (4, 10));
    let ScanRequest { metrics, .. } = ScanRequest::of(session(&compare))?;
    let pairs = metrics.coverage.pairs;
    let equal = ScanResult {
        schema: SCAN_SCHEMA,
        format: metrics.format,
        coverage: metrics.coverage,
        scanned_pairs: pairs,
        scanned_samples: pairs * metrics.format.plane_samples().iter().sum::<u64>(),
        identity: metrics.identity.clone(),
        outcome: ScanOutcome::NoMismatch,
    };
    let mut result_only = plain.clone();
    result_only.view.comparison = compare.saved();
    result_only.view.metrics = None;
    result_only.first_difference = Some(Box::new(equal));
    let saved = write("result.json", result_only)?;
    assert_eq!(saved["version"], 11);

    let mut bookmark_only = plain.clone();
    bookmark_only.view.comparison = None;
    bookmark_only.view.metrics = None;
    bookmark_only.view.investigation.bookmarks.push(Bookmark {
        note: String::new(),
        target: Target::Mismatch {
            name: "b.ivf".into(),
            result: Box::new(mismatch(
                metrics,
                Mismatch {
                    output_a: 0,
                    output_b: 0,
                    point: SamplePoint {
                        plane: SamplePlane::Y,
                        x: 1,
                        y: 1,
                    },
                    a: 316,
                    b: 317,
                    delta: 1,
                },
                4,
            )),
        },
    });
    let mut saved = write("bookmark.json", bookmark_only.clone())?;
    assert_eq!(saved["version"], 11);
    assert!(saved.get("first_difference").is_none());
    saved["version"] = 10.into();
    assert!(matches!(
        parse(&serde_json::to_vec(&saved)?, &dir.0),
        Err(FileError::Limit(
            "a first-difference result or bookmark in a format that has none"
        ))
    ));

    let mut journal = crate::journal::snapshot(
        1,
        crate::state::INITIAL_SETTINGS.into(),
        &[],
        bookmark_only.view,
    );
    let saved: Value = serde_json::from_slice(&crate::journal::encode(&journal)?)?;
    assert_eq!(saved["version"], 24);
    fs::write(
        dir.path(crate::journal::FILE_NAME),
        crate::journal::encode(&journal)?,
    )?;
    assert!(
        matches!(crate::journal::load(&dir.path(crate::journal::FILE_NAME)),
        crate::journal::Loaded::Found(loaded) if loaded.view == journal.view)
    );
    // No Studio writes a mismatch bookmark in an earlier journal version.
    // The queue stays and the view is dropped.
    let mut earlier = saved.clone();
    earlier["version"] = 23.into();
    fs::write(
        dir.path(crate::journal::FILE_NAME),
        serde_json::to_vec(&earlier)?,
    )?;
    let loaded = crate::journal::load(&dir.path(crate::journal::FILE_NAME));
    assert!(
        matches!(&loaded, crate::journal::Loaded::ViewUnreadable { journal, error, .. }
            if journal.view == JournalView::default()
                && error.contains("a first-difference bookmark in a format that has none")),
        "{loaded:?}"
    );

    // Removing the last mismatch bookmark makes both artifacts readable by
    // the versions that predate the external reference and scan features.
    journal.view.investigation = plain.view.investigation.clone();
    let saved: Value = serde_json::from_slice(&crate::journal::encode(&journal)?)?;
    assert_eq!(saved["version"], 22);
    let saved = write("plain.json", plain)?;
    assert_eq!(saved["version"], 9);
    assert!(saved.get("first_difference").is_none());
    Ok(())
}

#[test]
fn report_requires_matching_media_and_policy_for_first_difference() -> TestResult {
    use crate::metrics::tests::{compared, session};

    let compare = compared((4, 10), (4, 10));
    let ScanRequest { metrics, .. } = ScanRequest::of(session(&compare))?;
    let result = mismatch(
        metrics,
        Mismatch {
            output_a: 0,
            output_b: 0,
            point: SamplePoint {
                plane: SamplePlane::Y,
                x: 1,
                y: 1,
            },
            a: 316,
            b: 317,
            delta: 1,
        },
        4,
    );
    let mut forged = result.clone();
    if let ScanOutcome::FirstMismatch { sample } = &mut forged.outcome {
        sample.a = 231;
        sample.b = 232;
    }
    assert!(forged.applies(&ScanRequest::of(session(&compare))?));
    let record = Record {
        trace_pair: None,
        notes: String::new(),
        bookmarks: vec![Bookmark {
            note: String::new(),
            target: Target::Mismatch {
                name: "b.ivf".into(),
                result: Box::new(forged.clone()),
            },
        }],
    };
    let report_with = |result: &ScanResult| {
        report(
            &record,
            &analysis::Analysis::new(),
            &Decisions::default(),
            &compare,
            &crate::metrics::Metrics::default(),
            &Verified {
                difference: Some(result),
                ..Verified::default()
            },
            &provenance(),
        )
    };
    let text = report_with(&result);
    for expected in [
        "Output index A 0, B 0 (from zero). Plane Y (1, 1).",
        "A 316. B 317. Delta (B minus A) +1.",
        "compared 4 sample pairs and completed 0 of 4 matched output pairs.",
        "Scope includes 4 rows, 0 outputs only in A and 0 outputs only in B.",
    ] {
        assert!(text.contains(expected), "{text}");
    }

    assert!(text.contains("Evidence: not verified. Open the comparison for this bookmark"));
    assert!(!text.contains("A 231. B 232."));
    // No new scan confirms the bookmark, so its saved locator is not reported.
    assert!(text.contains("b.ivf, first difference\n"), "{text}");
    assert!(!text.contains("b.ivf, first difference, "), "{text}");
    let text = report_with(&forged);
    assert!(
        text.contains("b.ivf, first difference\n    First observed differing sample."),
        "{text}"
    );
    let mut changed = result.clone();
    changed.identity.a.digest = Some(digest("cd", 500));
    let text = report_with(&changed);
    assert!(text.contains("First difference: no verified result."));
    assert!(!text.contains("A 316. B 317."));
    changed = result.clone();
    changed.identity.basis = AlignmentBasis::AssumedOffset { offset: 1 };
    let text = report_with(&changed);
    assert!(text.contains("First difference: no verified result."));
    assert!(!text.contains("A 316. B 317."));
    Ok(())
}

/// Two documents and a comparison under `media`, with notes, a bookmark
/// and a measurement.
fn snapshot(media: &Path) -> Snapshot {
    Snapshot {
        view: JournalView {
            experiment: None,
            curves: None,
            workspace: JournalWorkspace::Analyze,
            shown_document: 1,
            documents: vec![
                document(&media.join("a.ivf"), JournalOrigin::File),
                document(
                    &media.join("b.ivf"),
                    JournalOrigin::Result {
                        item: 7,
                        source: WirePath::from_path(&media.join("b.y4m")),
                        bytes: 82,
                        file: None,
                    },
                ),
            ],
            comparison: Some(comparison(&media.join("a.ivf"), &media.join("b.ivf"))),
            investigation: record(),
            metrics: Some(saved_metrics(media)),
            layout: layout(),
        },
        codec_revision: Some(CODEC.into()),
        first_difference: None,
        semantic: None,
    }
}

/// The saved form of [`snapshot`], to edit and parse.
fn saved_json(dir: &Scratch) -> Result<Value, Box<dyn std::error::Error>> {
    let path = dir.path("valid.json");
    if !path.exists() {
        save(&path, snapshot(&dir.path("media")), None)?;
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// `value` without the values that format 6 adds: the picture view of the
/// comparison, and the surface and the zoom of each document.
fn without_format_6(value: &mut Value) {
    let view = &mut value["view"];
    if let Some(comparison) = view["comparison"].as_object_mut() {
        comparison.remove("view");
    }
    for doc in view["documents"].as_array_mut().into_iter().flatten() {
        if let Some(read) = doc["read"].as_object_mut() {
            for name in ["surface", "zoom"] {
                read.remove(name);
            }
        }
    }
}

/// `value` without the values that formats 5 and 6 add: the layout, and the
/// tab, the operating point and the grain policy of each document.
fn without_format_5(value: &mut Value) {
    without_format_6(value);
    let view = &mut value["view"];
    if let Some(view) = view.as_object_mut() {
        view.remove("layout");
    }
    for doc in view["documents"].as_array_mut().into_iter().flatten() {
        if let Some(read) = doc["read"].as_object_mut() {
            for name in ["tab", "layer", "grain"] {
                read.remove(name);
            }
        }
    }
}

fn parse_value(value: &Value, root: &Path) -> Result<Loaded, FileError> {
    parse(&serde_json::to_vec(value).unwrap_or_default(), root)
}

#[test]
fn a_saved_investigation_opens_with_the_same_view() -> TestResult {
    let dir = Scratch::new("investigation-round-trip");
    let media = dir.path("media");
    let path = dir.path("work.json");
    save(&path, snapshot(&media), None)?;
    // Only the file itself: the temporary file is gone.
    assert_eq!(dir.entries(), ["work.json"]);

    let loaded = load(&path)?;
    let restore = Some(Restore {
        fingerprint: fingerprint(82),
        digest: Some(digest("ab", 82)),
        selected: Some(3),
        filter: RowFilter::default(),
        bytes_shown: false,
        tab: 5,
        layer: operating_point(),
        grain: studio_domain::preview::GrainPolicy::Skip,
        surface: studio_domain::preview::PictureSurface::V,
        zoom: 4,
    });
    // A queue item of the saving system is not carried: each is a plain file.
    let documents: Vec<Saved> = ["a.ivf", "b.ivf"]
        .into_iter()
        .map(|name| Saved {
            path: media.join(name),
            origin: Origin::File,
            restore: restore.clone(),
        })
        .collect();
    assert_eq!(
        loaded,
        Loaded {
            view: RestoredView {
                experiment: None,
                curves: None,
                workspace: Workspace::Analyze,
                documents,
                shown: 1,
                dropped: 0,
                unreadable: None,
                comparison: Some(comparison(&media.join("a.ivf"), &media.join("b.ivf"))),
                investigation: record(),
                metrics: Some(saved_metrics(&media)),
                earlier_metrics: Vec::new(),
                layout: layout(),
            },
            codec_revision: Some(CODEC.into()),
            first_difference: None,
            semantic: None,
            refused: 0,
            refused_reference: false,
            relocated: 0,
        }
    );
    // The open wrote nothing.
    assert_eq!(dir.entries(), ["work.json"]);
    Ok(())
}

#[test]
fn a_raw_reference_and_structural_measurement_require_format_10() -> TestResult {
    use studio_domain::compare::{
        DescribeInput, ExternalReference, RawReferenceLayout, ReferenceFormat,
    };
    use studio_domain::preview::GrainPolicy;

    let dir = Scratch::new("external-reference-version");
    let mut snapshot = snapshot(&dir.0);
    let comparison = snapshot
        .view
        .comparison
        .as_mut()
        .unwrap_or_else(|| unreachable!("the fixture needs a comparison"));
    let mut layout: RawReferenceLayout = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/c01-reference-layout/layout-10bit.json"
    ))?;
    layout.frames = 6;
    let bytes = layout.frames * layout.frame_bytes;
    let height = layout.height;
    let reference = ExternalReference {
        path: WirePath::from_path(&dir.path("reference.yuv")),
        grain: GrainPolicy::Apply,
        format: ReferenceFormat::Raw(layout),
    };
    comparison.setup.a = Reference::External(reference.clone());
    let mut metrics = saved_metrics(&dir.0);
    metrics.request.format.height = height;
    metrics.request.identity.a.input = DescribeInput::Reference {
        reference: reference.clone(),
    };
    metrics.request.identity.a.fingerprint = fingerprint(bytes);
    metrics.request.identity.a.digest = Some(digest("cd", bytes));
    let mut metrics = crate::metrics::tests::with_ssim(metrics);
    metrics.request.identity.grain = GrainPolicy::Apply;
    // The producer applied grain. Side B has no grain signal to synthesize.
    metrics
        .request
        .native_domains
        .as_mut()
        .ok_or("missing SSIM domains")?[0]
        .film_grain = true;
    comparison.setup.grain = metrics.request.identity.grain;
    comparison.identity = Some(metrics.request.identity.clone());
    snapshot.view.metrics = Some(metrics.clone());
    let path = dir.path("reference.json");
    save(&path, snapshot, None)?;
    let loaded = load(&path)?;
    assert_eq!(loaded.refused, 0);
    assert_eq!(
        loaded.view.comparison.map(|saved| saved.setup.a),
        Some(Reference::External(reference))
    );
    assert_eq!(loaded.view.metrics, Some(metrics));
    let mut value: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(value["version"], json!(10));
    // A measured layout has the limit of a layout that the user enters.
    let mut long = value.clone();
    let planes = long
        .pointer_mut("/view/metrics/request/identity/a/input/reference/format/planes")
        .and_then(Value::as_array_mut)
        .ok_or("missing measured planes")?;
    let plane = planes[0].clone();
    planes.resize(200, plane);
    assert!(matches!(
        parse_value(&long, &dir.0),
        Err(FileError::Limit("a raw reference layout that is too long"))
    ));
    value["version"] = json!(9);
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(
            "an external reference in a format that has none"
        ))
    ));
    Ok(())
}

#[test]
fn a_file_of_an_older_format_opens_without_a_measurement() -> TestResult {
    let dir = Scratch::new("investigation-older-format");
    let mut value = saved_json(&dir)?;
    assert_eq!(value["version"], json!(9));
    if let Some(view) = value["view"].as_object_mut() {
        view.remove("metrics");
    }
    without_format_5(&mut value);
    for version in OLDEST_VERSION..VERSION {
        value["version"] = json!(version);
        let loaded = parse_value(&value, &dir.0)?;
        assert_eq!(loaded.view.metrics, None);
        assert_eq!(loaded.view.investigation, record());
    }
    let message = FileError::Version(VERSION + 1).to_string();
    assert!(
        message.contains(&format!("format {}", VERSION + 1))
            && message.contains(&format!("formats {OLDEST_VERSION} to {VERSION}")),
        "{message}"
    );
    Ok(())
}

#[test]
fn a_document_open_twice_is_saved_once_and_stays_shown() -> TestResult {
    let dir = Scratch::new("investigation-twin");
    let mut snapshot = snapshot(&dir.path("media"));
    // The same file as a plain file and as the result of a job.
    let twin = document(
        &dir.path("media").join("a.ivf"),
        JournalOrigin::Result {
            item: 1,
            source: WirePath::from_path(&dir.path("a.y4m")),
            bytes: 82,
            file: None,
        },
    );
    snapshot.view.documents.insert(1, twin);
    snapshot.view.shown_document = 2;
    let path = dir.path("work.json");
    save(&path, snapshot, None)?;
    let view = load(&path)?.view;
    assert_eq!(view.documents.len(), 2);
    assert_eq!(
        view.documents[view.shown].path,
        dir.path("media").join("b.ivf")
    );
    Ok(())
}

#[test]
fn save_never_replaces_a_file_and_leaves_no_temporary_file() -> TestResult {
    let dir = Scratch::new("investigation-no-clobber");
    let target = dir.path("work.json");
    fs::write(&target, b"keep this file")?;
    let result = save(&target, snapshot(&dir.path("media")), None);
    assert!(
        matches!(&result, Err(FileError::File(e)) if e.kind() == io::ErrorKind::AlreadyExists),
        "{result:?}"
    );
    assert!(
        result.is_err_and(|e| e.to_string().contains("Choose a new name")),
        "the message must say what to do"
    );
    assert_eq!(fs::read(&target)?, b"keep this file");
    assert_eq!(dir.entries(), ["work.json"]);

    // A folder that does not exist: nothing is created.
    let result = save(
        &dir.path("no-folder").join("work.json"),
        snapshot(&dir.0),
        None,
    );
    assert!(matches!(result, Err(FileError::File(_))), "{result:?}");
    assert_eq!(dir.entries(), ["work.json"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn investigation_files_are_not_read_or_written_through_a_link() -> TestResult {
    let dir = Scratch::new("investigation-links");
    let real = dir.path("real.json");
    save(&real, snapshot(&dir.path("media")), None)?;
    let before = fs::read(&real)?;
    let link = dir.path("link.json");
    std::os::unix::fs::symlink(&real, &link)?;
    assert!(matches!(load(&link), Err(FileError::File(_))));
    assert!(matches!(
        save(&link, snapshot(&dir.path("media")), None),
        Err(FileError::File(_))
    ));
    assert_eq!(fs::read(&real)?, before);
    assert!(fs::symlink_metadata(&link)?.is_symlink());
    Ok(())
}

#[test]
fn a_measurement_that_no_request_can_give_is_refused() -> TestResult {
    let dir = Scratch::new("investigation-metrics-refused");
    let valid = saved_json(&dir)?;
    let edit = |edit: &dyn Fn(&mut Value)| {
        let mut value = valid.clone();
        edit(&mut value["view"]["metrics"]);
        parse_value(&value, &dir.0)
    };
    // Four pairs of 32 x 32 V samples at 10 bits.
    let most = 4_u64 * 32 * 32 * 1023 * 1023;
    assert!(edit(&|m| m["sse"][2] = json!(most)).is_ok());
    let refused: [&dyn Fn(&mut Value); 7] = [
        &|m| m["measured"] = json!(5),
        // A complete measurement has every pair of its request.
        &|m| m["measured"] = json!(3),
        &|m| m["sse"][2] = json!(most + 1),
        &|m| m["request"]["format"]["bit_depth"] = json!(12),
        &|m| m["request"]["identity"]["codec_revision"] = json!("x".repeat(65)),
        &|m| m["request"]["identity"]["a"]["digest"]["sha256"] = json!("x".repeat(64)),
        &|m| m["end"] = json!({"kind": "failed", "code": "io", "message": "x".repeat(1025)}),
    ];
    for (at, change) in refused.into_iter().enumerate() {
        let result = edit(change);
        assert!(
            matches!(result, Err(FileError::Limit(_))),
            "{at}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn each_document_of_a_file_is_kept() -> TestResult {
    let dir = Scratch::new("investigation-documents");
    let mut value = saved_json(&dir)?;
    let paths: Vec<_> = (0..40).map(|n| dir.path(&format!("{n}.ivf"))).collect();
    let many: Vec<_> = paths
        .iter()
        .map(|path| document(path, JournalOrigin::File))
        .collect();
    value["view"]["documents"] = json!(many);
    let loaded = parse_value(&value, &dir.0)?;
    let kept: Vec<_> = loaded.view.documents.iter().map(|doc| &doc.path).collect();
    assert_eq!(kept, paths.iter().collect::<Vec<_>>());
    Ok(())
}

#[test]
fn files_of_another_version_or_over_a_limit_are_refused_whole() -> TestResult {
    let dir = Scratch::new("investigation-refused");
    let valid = saved_json(&dir)?;
    assert!(parse_value(&valid, &dir.0).is_ok());
    let edit = |edit: &dyn Fn(&mut Value)| {
        let mut value = valid.clone();
        edit(&mut value);
        parse_value(&value, &dir.0)
    };

    for version in [0, VERSION + 1, u32::MAX] {
        let result = edit(&|v| v["version"] = json!(version));
        assert!(
            matches!(result, Err(FileError::Version(found)) if found == version),
            "{version}: {result:?}"
        );
    }

    let format: [&dyn Fn(&mut Value); 8] = [
        &|v| v["view"]["comparison"]["position"] = json!({"a": -1, "b": 2}),
        &|v| v["view"]["comparison"]["position"] = json!({"a": "0", "b": null}),
        &|v| v["version"] = json!("1"),
        &|v| v["version"] = json!(-1),
        &|v| v["command"] = json!("rm -rf /"),
        &|v| v["view"]["investigation"]["run"] = json!(["sh", "-c", "true"]),
        &|v| v["view"]["investigation"]["bookmarks"][0]["target"]["kind"] = json!("url"),
        &|v| v["view"]["investigation"]["bookmarks"][0]["target"]["fetch"] = json!("http://x"),
    ];
    for (at, change) in format.into_iter().enumerate() {
        let result = edit(change);
        assert!(
            matches!(result, Err(FileError::Format(_))),
            "{at}: {result:?}"
        );
    }
    // The message names the place only. It repeats no text of the file.
    let forged = "Studio saved the investigation.\u{202e}";
    let result = edit(&|v| v[forged] = json!(1));
    assert!(
        result.is_err_and(|e| e.to_string().contains("line 1, column")
            && !e.to_string().contains("saved the investigation")),
        "the parser message is shown"
    );
    for bytes in [&b"not json"[..], b"{}", b"[1]", b"[2]", b""] {
        let result = parse(bytes, &dir.0);
        // serde reads a one-element array as the header: `[1]` names format 1.
        assert!(
            matches!(result, Err(FileError::Format(_) | FileError::Version(1))),
            "{result:?}"
        );
    }

    let long = |n: usize| json!("x".repeat(n));
    let limit: [&dyn Fn(&mut Value); 9] = [
        &|v| v["view"]["comparison"]["position"] = json!({"a": null, "b": null}),
        &|v| v["view"]["investigation"]["notes"] = long(MAX_NOTES + 1),
        &|v| v["view"]["investigation"]["bookmarks"][0]["note"] = long(MAX_BOOKMARK_NOTE + 1),
        &|v| v["view"]["investigation"]["bookmarks"][0]["target"]["name"] = long(MAX_LABEL + 1),
        &|v| v["view"]["investigation"]["bookmarks"][0]["target"]["element"] = long(MAX_LABEL + 1),
        &|v| v["view"]["investigation"]["bookmarks"][0]["target"]["digest"]["sha256"] = long(63),
        &|v| {
            v["view"]["investigation"]["bookmarks"][0]["target"]["digest"]["sha256"] =
                json!("AB".repeat(32));
        },
        &|v| v["view"]["documents"][0]["read"]["digest"]["sha256"] = json!("../".repeat(21) + "x"),
        &|v| v["codec_revision"] = long(65),
    ];
    for (at, change) in limit.into_iter().enumerate() {
        let result = edit(change);
        assert!(
            matches!(result, Err(FileError::Limit(_))),
            "{at}: {result:?}"
        );
    }
    // A row that only one side has is a position.
    let unmatched = edit(&|v| v["view"]["comparison"]["position"] = json!({"a": null, "b": 3}));
    assert!(
        unmatched.is_ok_and(|loaded| loaded.view.comparison.and_then(|c| c.position)
            == Some(studio_domain::compare::Position {
                a: None,
                b: Some(3)
            })),
        "an unmatched row"
    );
    // The limit is inclusive.
    assert!(edit(&|v| v["view"]["investigation"]["notes"] = long(MAX_NOTES)).is_ok());

    let large = vec![b' '; usize::try_from(MAX_FILE_BYTES)? + 1];
    assert!(matches!(parse(&large, &dir.0), Err(FileError::Size)));
    // Nesting is bounded by the parser, far below the size limit.
    let deep = format!(
        r#"{{"version":{VERSION},"view":{}{}}}"#,
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    assert!(matches!(
        parse(deep.as_bytes(), &dir.0),
        Err(FileError::Format(_))
    ));
    Ok(())
}

#[test]
fn text_that_compare_shows_before_a_read_is_short_and_plain() -> TestResult {
    let dir = Scratch::new("investigation-compare-text");
    let valid = saved_json(&dir)?;
    let edit = |edit: &dyn Fn(&mut Value)| {
        let mut value = valid.clone();
        edit(&mut value);
        parse_value(&value, &dir.0)
    };
    // Text that Compare shows before it reads a file.
    let job = |codec: &str, key: &str, choice: &str| {
        json!({
            "source": {
                "path": WirePath::from_path(&dir.path("b.y4m")),
                "fingerprint": fingerprint(1),
                "video_stream": 0,
            },
            "codec": {"schema": 1, "codec_revision": codec},
            "requested": {"base": {"output": "ivf", "preset": 6, "crf": 20},
                          "values": {key: {"mode": choice}}},
            "effective": [],
            "frames": 1,
            "bytes": 1,
        })
    };
    assert!(
        edit(&|v| v["view"]["comparison"]["setup"]["b"]["encode"] = job(CODEC, "tune", "vq"))
            .is_ok()
    );
    for (codec, key, choice) in [
        ("\u{202e}0123456789ab", "tune", "vq"),
        (&"\u{e9}".repeat(300), "tune", "vq"),
        (CODEC, "tune\nSide A: forged", "vq"),
        (CODEC, "tune", "v\u{1b}[31mq"),
        (CODEC, "tune", &"q".repeat(MAX_LABEL + 1)),
    ] {
        let result =
            edit(&|v| v["view"]["comparison"]["setup"]["b"]["encode"] = job(codec, key, choice));
        assert!(
            matches!(result, Err(FileError::Limit(_))),
            "{key:?} {choice:?}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn many_bookmarks_open_again_and_a_save_over_the_limit_says_what_to_do() -> TestResult {
    let dir = Scratch::new("investigation-many");
    let mut many = snapshot(&dir.path("media"));
    many.view.investigation.bookmarks = vec![bookmark("a.ivf", "Seam"); 5000];
    let path = dir.path("many.json");
    save(&path, many.clone(), None)?;
    assert_eq!(
        load(&path)?.view.investigation.bookmarks,
        many.view.investigation.bookmarks
    );

    let note = "\u{1f39e}".repeat(MAX_BOOKMARK_NOTE);
    let count = usize::try_from(MAX_FILE_BYTES)? / note.len() + 1;
    many.view.investigation.bookmarks = vec![bookmark("a.ivf", &note); count];
    let path = dir.path("over.json");
    let refused = save(&path, many, None).map_err(|error| error.to_string());
    assert!(
        refused.is_err_and(|text| text.contains("Remove bookmarks or shorten notes")),
        "the save must say how to continue"
    );
    assert!(!path.exists());
    Ok(())
}

#[test]
fn a_file_that_is_too_large_is_not_read_to_its_end() -> TestResult {
    let dir = Scratch::new("investigation-large");
    let path = dir.path("large.json");
    fs::write(&path, vec![b' '; usize::try_from(MAX_FILE_BYTES)? + 4096])?;
    assert!(matches!(load(&path), Err(FileError::Size)));
    assert!(matches!(load(&dir.0), Err(FileError::File(_))));
    assert!(matches!(
        load(&dir.path("absent.json")),
        Err(FileError::File(_))
    ));
    Ok(())
}

/// A path that this system cannot name.
fn foreign() -> WirePath {
    if cfg!(windows) {
        WirePath::Unix(vec![0xff])
    } else {
        WirePath::Windows(vec![0xD800])
    }
}

#[test]
fn paths_that_are_not_plain_local_paths_are_left_out() -> TestResult {
    let dir = Scratch::new("investigation-paths");
    let mut value = saved_json(&dir)?;
    let good = dir.path("media").join("b.ivf");
    let mut refused = vec![
        json!(WirePath::Utf8("media/a.ivf".into())),
        json!(WirePath::Utf8("a.ivf".into())),
        json!(WirePath::Utf8(String::new())),
        json!(WirePath::from_path(&abs("/media/../../etc/passwd"))),
        json!(WirePath::Utf8("http://example.invalid/a.ivf".into())),
        json!(WirePath::from_path(&abs("/media/evil\u{202e}fvi.exe"))),
        json!(WirePath::from_path(&abs("/media/two\nlines.ivf"))),
        json!(foreign()),
        // A folder is not media.
        json!(WirePath::from_path(&dir.0)),
    ];
    #[cfg(unix)]
    refused.push(json!(WirePath::from_path(Path::new("/dev/zero"))));
    if cfg!(windows) {
        // A share path would make the open reach another machine.
        refused.push(json!(WirePath::Utf8(r"\\server\share\a.ivf".into())));
        refused.push(json!(WirePath::Utf8(r"\\?\UNC\server\share\a.ivf".into())));
        refused.push(json!(WirePath::Utf8(r"C:media\a.ivf".into())));
    }
    let count = refused.len();
    let mut documents: Vec<Value> = refused
        .iter()
        .map(|source| json!({"source": source, "origin": {"kind": "file"}, "read": null}))
        .collect();
    documents.push(json!(document(&good, JournalOrigin::File)));
    value["view"]["documents"] = json!(documents);
    value["view"]["shown_document"] = json!(count);

    let loaded = parse_value(&value, &dir.0)?;
    assert_eq!(loaded.refused, count);
    assert_eq!(loaded.view.dropped, 0);
    let paths: Vec<&PathBuf> = loaded.view.documents.iter().map(|d| &d.path).collect();
    assert_eq!(paths, [&good]);
    assert_eq!(loaded.view.shown, 0);
    // The work of the person does not depend on the files.
    assert_eq!(loaded.view.investigation, record());
    assert!(loaded.view.comparison.is_some());

    // One bad path in a comparison leaves the whole comparison out.
    for bad in &refused {
        let mut value = value.clone();
        value["view"]["comparison"]["setup"]["a"]["path"] = bad.clone();
        let loaded = parse_value(&value, &dir.0)?;
        assert_eq!(loaded.view.comparison, None, "{bad}");
        assert_eq!(loaded.refused, count + 1);
        assert_eq!(loaded.view.investigation, record());
    }
    Ok(())
}

#[test]
fn a_moved_folder_relocates_only_the_files_under_it() -> TestResult {
    let dir = Scratch::new("investigation-moved");
    let (old, new, outside) = (dir.path("old"), dir.path("new"), dir.path("outside"));
    for folder in [&old, &outside, &new.join("media")] {
        fs::create_dir_all(folder)?;
    }
    let mut snapshot = snapshot(&old.join("media"));
    snapshot.view.documents = ["a.ivf", "gone.ivf", "link.ivf"]
        .into_iter()
        .map(|name| document(&old.join("media").join(name), JournalOrigin::File))
        .chain([document(&outside.join("c.ivf"), JournalOrigin::File)])
        .collect();
    snapshot.view.shown_document = 0;
    save(&old.join("work.json"), snapshot, None)?;
    // The folder moved: only a.ivf and b.ivf came with it.
    fs::copy(old.join("work.json"), new.join("work.json"))?;
    fs::write(new.join("media").join("a.ivf"), b"a")?;
    fs::write(new.join("media").join("b.ivf"), b"b")?;
    fs::write(outside.join("c.ivf"), b"c")?;
    // A link that leads out of the folder is not followed.
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("c.ivf"), new.join("media").join("link.ivf"))?;

    let loaded = load(&new.join("work.json"))?;
    let paths: Vec<PathBuf> = loaded.view.documents.into_iter().map(|d| d.path).collect();
    assert_eq!(
        paths,
        [
            new.join("media").join("a.ivf"),
            old.join("media").join("gone.ivf"),
            old.join("media").join("link.ivf"),
            outside.join("c.ivf"),
        ]
    );
    // The document and both sides of the comparison.
    assert_eq!(loaded.relocated, 3);
    assert_eq!(loaded.refused, 0);
    assert_eq!(
        loaded.view.comparison,
        Some(comparison(
            &new.join("media").join("a.ivf"),
            &new.join("media").join("b.ivf")
        ))
    );

    // In the folder it was saved in, nothing moves.
    let loaded = load(&old.join("work.json"))?;
    assert_eq!(loaded.relocated, 0);
    assert_eq!(
        loaded.view.documents[0].path,
        old.join("media").join("a.ivf")
    );

    // A saved folder that claims more of the disk relocates nothing out of the new folder.
    let mut value: Value = serde_json::from_slice(&fs::read(new.join("work.json"))?)?;
    value["root"] = json!(WirePath::from_path(&dir.0));
    let loaded = parse_value(&value, &new)?;
    assert_eq!(loaded.relocated, 0);
    assert!(
        loaded
            .view
            .documents
            .iter()
            .all(|d| d.path.starts_with(&old) || d.path.starts_with(&outside)),
        "{:?}",
        loaded.view.documents
    );
    Ok(())
}

#[test]
fn text_from_a_file_is_cleaned_before_it_is_used() -> TestResult {
    let dir = Scratch::new("investigation-text");
    let mut value = saved_json(&dir)?;
    let hostile = "a\u{1b}[31mb\r\nc\u{202e}d\u{2066}e\u{0}f\u{7f}\u{9b}g\u{2028}h";
    value["view"]["investigation"]["notes"] = json!(hostile);
    let mark = &mut value["view"]["investigation"]["bookmarks"][0];
    mark["note"] = json!(hostile);
    mark["target"]["name"] = json!(hostile);
    mark["target"]["element"] = json!(hostile);
    value["codec_revision"] = json!("\u{202e}evil");
    let loaded = parse_value(&value, &dir.0)?;
    let record = loaded.view.investigation;
    assert_eq!(record.notes, "a[31mb\ncdefgh");
    let Bookmark { note, target } = &record.bookmarks[0];
    let (name, element) = target.labels();
    for text in [note.as_str(), name, element.unwrap_or_default()] {
        assert_eq!(text, "a[31mbcdefgh");
    }
    assert_eq!(loaded.codec_revision.as_deref(), Some("evil"));
    assert_eq!(clean("a\u{61c}b", 100, true), "ab");
    assert_eq!(clean("tab\tline\n", 100, true), "tab\tline\n");
    assert_eq!(clean("tab\tline\n", 100, false), "tabline");
    assert_eq!(clean("żółć 日本", 4, false), "żółć");
    Ok(())
}

#[test]
fn the_record_is_bounded_and_knows_what_no_file_holds() {
    let mut investigation = Investigation::default();
    assert!(!investigation.unsaved());

    investigation.set_notes(&"n".repeat(MAX_NOTES + 5));
    assert_eq!(investigation.record().notes.chars().count(), MAX_NOTES);
    assert!(investigation.status().is_some_and(|(_, problem)| problem));
    assert!(investigation.unsaved());

    for _ in 0..3 {
        investigation.add(bookmark("a.ivf", ""));
    }

    investigation.set_note(0, &"x\n".repeat(MAX_BOOKMARK_NOTE));
    assert_eq!(
        investigation.record().bookmarks[0].note,
        "x".repeat(MAX_BOOKMARK_NOTE)
    );
    investigation.set_note(3, "no such bookmark");
    investigation.remove(3);
    investigation.remove(1);
    assert_eq!(investigation.record().bookmarks.len(), 2);

    // A save holds the record it wrote. A later edit is not in the file.
    let written = investigation.record().clone();
    investigation.set_notes("edited while the file was written");
    investigation.saved(&written);
    assert!(investigation.unsaved());
    let written = investigation.record().clone();
    investigation.saved(&written);
    assert!(!investigation.unsaved());

    investigation.opened(record(), "Opened.".into());
    assert_eq!(*investigation.record(), record());
    assert!(!investigation.unsaved());
    assert_eq!(investigation.status(), Some(("Opened.", false)));

    // Studio cannot tell if a file holds a record that the journal kept.
    assert!(Investigation::restored(record()).unsaved());
    assert!(!Investigation::restored(Record::default()).unsaved());
}

/// The engine's answer to the open of `path`: `gone.ivf` is missing and
/// each other file has 90 bytes.
fn moved(document: u64, path: &Path) -> studio_domain::protocol::Event {
    use studio_domain::protocol::Event;
    if path.ends_with("gone.ivf") {
        Event::AnalysisFailed {
            file: None,
            document,
            code: studio_domain::analysis::AnalysisFailure::Missing,
            message: "nothing is at the path".into(),
        }
    } else {
        Event::AnalysisChanged {
            file: None,
            document,
            found: fingerprint(90),
        }
    }
}

fn provenance() -> Provenance<'static> {
    Provenance {
        app_version: "0.1.0",
        codec_revision: Some(CODEC),
    }
}

/// The lines that start in the first column: the headings and list numbers.
fn headings(report: &str) -> Vec<&str> {
    report
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("    "))
        .collect()
}

#[test]
fn a_report_tells_missing_changed_and_unread_files_from_verified_ones() {
    let folder = abs("/private-folder/clips");
    let saved = |name: &str| Saved {
        path: folder.join(name),
        origin: Origin::File,
        restore: Some(Restore {
            fingerprint: fingerprint(82),
            digest: Some(digest("ab", 82)),
            selected: Some(3),
            filter: RowFilter::default(),
            bytes_shown: true,
            tab: 0,
            layer: studio_domain::layers::LayerDecodeSelection::Default,
            grain: studio_domain::preview::GrainPolicy::Apply,
            surface: studio_domain::preview::PictureSurface::Rgb,
            zoom: 0,
        }),
    };
    let mut analysis = analysis::Analysis::restored(RestoredView {
        workspace: Workspace::Analyze,
        documents: ["gone.ivf", "changed.ivf", "later.ivf"].map(saved).into(),
        ..RestoredView::default()
    });
    // The first two are shown and looked at. The third is never shown.
    for at in 0..2 {
        let _ = analysis.input(analysis::Input::Show(at));
        let [open] = &analysis.read_shown()[..] else {
            unreachable!("one open")
        };
        let studio_domain::protocol::Command::AnalysisOpenProgressive {
            document, source, ..
        } = &open.command
        else {
            unreachable!("{open:?}")
        };
        let path = source.to_path_buf().unwrap_or_default();
        assert_eq!(analysis.event(open.request_id, moved(*document, &path)), []);
    }
    let compare = Compare::restored(Some(comparison(
        &folder.join("a.ivf"),
        &folder.join("b.ivf"),
    )));
    let text = report(
        &record(),
        &analysis,
        &Decisions::default(),
        &compare,
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &provenance(),
    );

    let hash = "ab".repeat(32);
    let heading = format!(
        "Investigation format {VERSION}. Studio 0.1.0. Codec 0123456789abcdef0123456789abcdef01234567."
    );
    for expected in [
        heading.as_str(),
        "It includes no media.",
        "    The second frame has a seam.\n    Check the tile edge.\n",
        &format!(
            "1. gone.ivf\n    Identity: not verified. The file is missing. Recorded SHA-256 \
             {hash}, 82 bytes.\n    Structure: not computed.\n    Validation: not computed.\n"
        ),
        "2. changed.ivf\n    Identity: not verified. The file with this name is not the file \
         of the investigation.",
        "3. later.ivf\n    Identity: not verified. The file is not read in this session.",
        "    Side A: a.ivf\n    Side B: b.ivf\n    Not verified. The pair is not read in this \
         session.\n    Sample comparison, alignment and metrics: not computed.\n",
        &format!(
            "1. a.ivf, byte 44 (0x2C), OBU 3 \u{b7} OBU_FRAME, output index 1 (from zero)\n    Evidence: not \
             verified. No open stream has SHA-256 {hash}.\n    Note: Seam starts here\n"
        ),
    ] {
        assert!(text.contains(expected), "{expected:?} is not in:\n{text}");
    }
    // Nothing in this session was read, so nothing is called verified.
    assert!(!text.contains(": verified"), "{text}");
    // File names only.
    assert!(
        !text.contains("private-folder") && !text.contains("clips"),
        "{text}"
    );
    assert!(!text.contains(std::path::MAIN_SEPARATOR), "{text}");

    let empty = report(
        &Record::default(),
        &analysis::Analysis::new(),
        &Decisions::default(),
        &Compare::default(),
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &Provenance {
            codec_revision: None,
            ..provenance()
        },
    );
    for expected in [
        "Codec: not known, the engine did not answer.",
        "Notes\n    (none)\n",
        "Streams\n    No stream is open.\n",
        "Comparison\n    No comparison is open.\n",
        "Bookmarks\n    (none)\n",
    ] {
        assert!(empty.contains(expected), "{expected:?} is not in:\n{empty}");
    }
}

#[test]
fn offline_html_escapes_a_hostile_stream_filename() -> TestResult {
    let dir = Scratch::new("hostile-filename");
    let path = dir.path("report.html");
    let analysis = analysis::Analysis::restored(RestoredView {
        documents: vec![Saved {
            path: abs("/private/hidden/<img src=x onerror=alert(1)>&\u{202e}\nclip.ivf"),
            origin: Origin::File,
            restore: None,
        }],
        ..RestoredView::default()
    });
    let record = Record::default();
    let text = report(
        &record,
        &analysis,
        &Decisions::default(),
        &Compare::default(),
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &provenance(),
    );
    let report = offline::Report::capture(
        text,
        &record,
        &analysis,
        &crate::preview::Preview::new(),
        Some(CODEC),
        None,
    )?;
    offline::Format::Html { crop: false }.save(&report, &path, None)?;
    let html = fs::read_to_string(&path)?;
    assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;&amp;clip.ivf"));
    assert!(!html.contains("<img") && !html.contains("hidden") && !html.contains('\u{202e}'));
    assert!(matches!(read_open(&path)?, OpenFile::Offline(_)));
    Ok(())
}

#[test]
fn text_of_a_person_or_a_file_cannot_make_a_report_heading() {
    let forged = "ok\nStreams\n1. forged.ivf\n    Identity: verified in this session.\n\nBookmarks";
    let mut mark = bookmark(
        "x\nBookmarks\n9. y",
        "note\nComparison\n    Read and verified",
    );
    let (_, Some(element)) = mark.target.labels_mut() else {
        unreachable!("the test bookmark names a stream");
    };
    *element = "el\u{202e}ement\nNotes".into();
    let hostile = Record {
        trace_pair: None,
        notes: forged.into(),
        bookmarks: vec![mark],
    };
    let analysis = analysis::Analysis::restored(RestoredView {
        documents: vec![Saved {
            path: abs("/m/evil\nStreams.ivf"),
            origin: Origin::File,
            restore: None,
        }],
        ..RestoredView::default()
    });
    let text = report(
        &hostile,
        &analysis,
        &Decisions::default(),
        &Compare::default(),
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &provenance(),
    );
    assert_eq!(
        headings(&text),
        [
            "Splot Studio investigation report",
            &format!(
                "Investigation format {VERSION}. Studio 0.1.0. Codec \
                 0123456789abcdef0123456789abcdef01234567."
            ),
            "This text names each file by its file name only. It includes no media.",
            "A value is verified only where the report says so.",
            "Notes",
            "Streams",
            "1. evilStreams.ivf",
            "Comparison",
            "Bookmarks",
            "1. xBookmarks9. y, byte 44 (0x2C), elementNotes, output index 1 (from zero)",
        ],
        "{text}"
    );
    assert!(
        text.contains("    Note: noteComparison    Read and verified\n"),
        "{text}"
    );
    assert!(!text.contains('\u{202e}'));
}

fn decision_mark() -> Bookmark {
    Bookmark {
        note: "the split".into(),
        target: Target::Decision {
            name: "out.ivf".into(),
            digest: digest("cd", 640),
            request: studio_domain::trace::TraceRequest::default(),
            coding: 3,
            superblock: Some(9),
            event: Some(1_204),
            block: Some(studio_domain::blocks::BlockId {
                tile: 0,
                tree: studio_domain::blocks::BlockTree::Shared,
                coded: studio_domain::blocks::BlockRect {
                    x: 64,
                    y: 0,
                    width: 32,
                    height: 32,
                },
            }),
            element: "Input frame 2 \u{b7} coding 3".into(),
        },
    }
}

#[test]
fn a_decision_bookmark_keeps_its_place_and_its_output_identity() -> TestResult {
    let dir = Scratch::new("investigation-decision");
    let mut snapshot = snapshot(&dir.path("media"));
    snapshot.view.investigation.bookmarks.push(decision_mark());
    let file = dir.path("work.json");
    save(&file, snapshot, None)?;
    let loaded = load(&file)?;
    let mark = &loaded.view.investigation.bookmarks[1];
    assert_eq!(*mark, decision_mark());
    assert_eq!(
        mark.target.decision(),
        Some(crate::decisions::Place {
            coding: 3,
            superblock: Some(9),
            event: Some((1_204, decision_block())),
        })
    );
    // No attached trace names the output: the bookmark is not evidence.
    assert!(!trace_of(&Decisions::default(), &mark.target));
    let analysis = analysis::Analysis::new();
    assert_eq!(document_of(&analysis, &mark.target), None);
    let text = report(
        &loaded.view.investigation,
        &analysis,
        &Decisions::default(),
        &Compare::default(),
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &provenance(),
    );
    assert!(
        text.contains("2. out.ivf, encoder decision, Input frame 2 \u{b7} coding 3")
            && text.contains("not verified. No attached decision trace is of the capture request"),
        "{text}"
    );

    // Format 3 has no decision bookmark. This build reads it.
    let mut value: Value = serde_json::from_slice(&fs::read(&file)?)?;
    if let Some(marks) = value["view"]["investigation"]["bookmarks"].as_array_mut() {
        marks.pop();
    }
    without_format_5(&mut value);
    value["version"] = json!(3);
    assert!(parse_value(&value, &dir.0).is_ok());

    // A block without an area is refused with the whole file.
    let mut value: Value = serde_json::from_slice(&fs::read(&file)?)?;
    value["view"]["investigation"]["bookmarks"][1]["target"]["block"]["coded"]["width"] = json!(0);
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(_))
    ));
    // A request outside its limits is refused, and so is a decision
    // bookmark in a format 3 file.
    let mut value: Value = serde_json::from_slice(&fs::read(&file)?)?;
    value["view"]["investigation"]["bookmarks"][1]["target"]["request"]["max_events"] = json!(0);
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(_))
    ));
    let mut value: Value = serde_json::from_slice(&fs::read(&file)?)?;
    value["version"] = json!(3);
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(_))
    ));
    // A digest that is not SHA-256 is refused too.
    let mut value: Value = serde_json::from_slice(&fs::read(&file)?)?;
    value["view"]["investigation"]["bookmarks"][1]["target"]["digest"]["sha256"] = json!("../x");
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(_))
    ));
    Ok(())
}

fn decision_block() -> studio_domain::blocks::BlockId {
    let Target::Decision {
        block: Some(block), ..
    } = decision_mark().target
    else {
        unreachable!("the decision bookmark has a block");
    };
    block
}

/// Format 8 keeps the published file of an encode job. An older format
/// cannot hold one, and its digest must be a SHA-256 value.
#[test]
fn the_published_file_of_a_trial_needs_format_8() -> TestResult {
    let dir = Scratch::new("investigation-published");
    let media = dir.path("media");
    let mut snapshot = snapshot(&media);
    snapshot.view.experiment = Some(crate::experiment::tests::sample(&media));
    let path = dir.path("work.json");
    save(&path, snapshot, None)?;
    let mut value: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let file = json!({
        "fingerprint": {"len": 90, "modified": [1_795_000_000, 0]},
        "file_id": {"device": 1, "inode": 2, "created": null},
        "digest": {"sha256": "ab".repeat(32), "bytes": 90},
    });
    value["view"]["experiment"]["trials"][0]["outcome"]["result"]["encode"]["file"] = file;

    let loaded = parse_value(&value, &dir.0)?;
    let trial = &loaded.view.experiment.ok_or("the experiment")?.trials[0];
    let job = trial
        .result()
        .and_then(|result| result.encode.as_deref())
        .ok_or("the encode job")?;
    assert_eq!(job.file.as_ref().map(|file| file.digest.bytes), Some(90));

    let mut old = value.clone();
    old["version"] = json!(7);
    assert!(matches!(
        parse_value(&old, &dir.0),
        Err(FileError::Limit(_))
    ));
    let mut malformed = value;
    malformed["view"]["experiment"]["trials"][0]["outcome"]["result"]["encode"]["file"]["digest"]
        ["sha256"] = json!("AB");
    assert!(matches!(
        parse_value(&malformed, &dir.0),
        Err(FileError::Limit(_))
    ));
    Ok(())
}

#[test]
fn bd_rate_selection_requires_its_method_and_original_trials() -> TestResult {
    let dir = Scratch::new("investigation-bd-rate");
    let media = dir.path("media");
    let mut snapshot = snapshot(&media);
    let mut experiment = crate::experiment::tests::curves(&media, 800);
    let selection = crate::experiment::Selection {
        anchor: 1,
        test: 0,
        selected: 6,
        ..Default::default()
    };
    snapshot.view.curves = Some(selection.clone());
    snapshot.view.experiment = Some(experiment.clone());
    let path = dir.path("curves.json");
    save(&path, snapshot, None)?;
    let opened = load(&path)?;
    assert_eq!(opened.view.curves, Some(selection));
    for t in &mut experiment.trials {
        t.item = None;
    }
    assert_eq!(opened.view.experiment, Some(experiment));
    let mut value: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(value["version"], 15);
    for (field, bad) in [
        ("method", json!("unknown")),
        ("anchor", json!(0)),
        ("test", json!(7)),
        ("selected", json!(8)),
    ] {
        let mut malformed = value.clone();
        malformed["view"]["curves"][field] = bad;
        assert!(parse_value(&malformed, &dir.0).is_err(), "{field}");
    }
    value["version"] = json!(14);
    assert!(parse_value(&value, &dir.0).is_err());
    Ok(())
}

#[test]
fn a_reference_round_trips_before_and_after_the_next_experiment() -> TestResult {
    use crate::experiment::{Lab, tests::curves};
    fn saved(v: &mut Value) -> &mut Value {
        &mut v["view"]["curves"]["reference"]["saved"]
    }
    let dir = Scratch::new("reference");
    let media = dir.path("media");
    let mut first = curves(&media, 800);
    let mut next = first.clone();
    first.trials.truncate(4);
    next.trials.drain(..4);
    let mut lab = Lab::restored(Some(first));
    lab.keep_anchor();
    for step in 0..2 {
        let mut snapshot = snapshot(&media);
        snapshot.view.experiment = lab.experiment().cloned();
        snapshot.view.curves = lab.saved_curves().cloned();
        assert!(snapshot.view.curves.is_some());
        let path = dir.path(&format!("reference-{step}.json"));
        save(&path, snapshot, None)?;
        let opened = load(&path)?;
        assert_eq!(opened.refused, 0);
        assert_eq!(opened.view.curves.as_ref(), lab.saved_curves());
        lab = Lab::restored(opened.view.experiment);
        lab.curves = opened.view.curves.ok_or("missing reference")?;
        assert_eq!(lab.reference().map(|(_, p)| p), Some(10));
        if step == 0 {
            lab.start_experiment(next.clone());
            lab.curves.selected = 6;
        } else {
            assert_eq!(lab.curve_trial().map(|t| t.crf), Some(38));
            assert_eq!(lab.curve_trial().map(|t| t.preset), Some(9));
            let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
            for field in ["item", "metrics"] {
                let mut bad = value.clone();
                saved(&mut bad)["trials"][0][field] = if field == "item" {
                    json!(7)
                } else {
                    Value::Null
                };
                assert!(parse_value(&bad, &dir.0).is_err());
            }
            let mut bad = value.clone();
            let extra = bad["view"]["experiment"]["trials"][0].clone();
            saved(&mut bad)["trials"]
                .as_array_mut()
                .ok_or("trials")?
                .push(extra);
            assert!(parse_value(&bad, &dir.0).is_err());
            let mut bad = value;
            let wire = serde_json::to_value(foreign())?;
            let e = saved(&mut bad);
            e["source"]["path"] = wire.clone();
            for t in e["trials"].as_array_mut().ok_or("trials")? {
                t["job"]["source"] = wire.clone();
                t["outcome"]["result"]["encode"]["source"]["path"] = wire.clone();
                t["metrics"]["request"]["identity"]["a"]["input"]["source"]["path"] = wire.clone();
            }
            let refused = parse_value(&bad, &dir.0)?;
            assert_eq!(refused.refused, 1);
            assert!(refused.refused_reference);
            assert_eq!(refused.view.experiment.as_ref(), lab.experiment());
            assert!(refused.view.curves.is_none());

            let reference = lab.reference().ok_or("reference")?.0;
            let directory = reference.trials[0].job.destination.to_path_buf()?;
            fs::create_dir_all(directory)?;
            let refused = load(&path)?;
            assert!(refused.refused_reference);
            assert_eq!(refused.view.experiment.as_ref(), lab.experiment());
            assert!(refused.view.curves.is_none());
        }
    }
    Ok(())
}

#[test]
fn an_experiment_opens_with_its_results_and_without_queue_items() -> TestResult {
    use crate::experiment::TrialOutcome;
    let dir = Scratch::new("investigation-experiment");
    let media = dir.path("media");
    let experiment = crate::experiment::tests::sample(&media);
    assert_eq!(experiment.validate(), Ok(()));
    assert!(experiment.trials.iter().all(|t| t.item.is_some()));
    let mut snapshot = snapshot(&media);
    snapshot.view.experiment = Some(experiment.clone());
    let path = dir.path("work.json");
    save(&path, snapshot, None)?;

    // The results come back. A queue item of the saving system does not.
    let loaded = load(&path)?;
    let opened = loaded.view.experiment.unwrap_or_else(|| unreachable!());
    assert_eq!(loaded.refused, 0);
    assert!(opened.trials.iter().all(|t| t.item.is_none()));
    let mut expected = experiment;
    for trial in &mut expected.trials {
        trial.item = None;
    }
    assert_eq!(opened, expected);

    let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut legacy = value.clone();
    legacy["version"] = json!(8);
    let legacy = parse_value(&legacy, &dir.0)?;
    assert_eq!(legacy.view.experiment.as_ref(), Some(&expected));
    assert_eq!(legacy.view.metrics, Some(saved_metrics(&media)));
    // A format without experiments cannot hold one.
    let mut old = value.clone();
    old["version"] = json!(6);
    assert!(matches!(
        parse_value(&old, &dir.0),
        Err(FileError::Limit(_))
    ));
    // A trial that is not a trial of its source refuses the whole file.
    let mut other = value.clone();
    other["view"]["experiment"]["trials"][0]["crf"] = json!(63);
    assert!(matches!(
        parse_value(&other, &dir.0),
        Err(FileError::Limit(_))
    ));
    // So does a result with other settings than its trial, with text that
    // Studio cannot show, or with too many options.
    let many: serde_json::Map<String, Value> =
        (0..=4096).map(|n| (format!("k{n}"), json!(true))).collect();
    for (part, change) in [
        ("base", json!({"crf": 50})),
        ("values", json!({"a\u{202E}b": true})),
        ("values", Value::Object(many)),
    ] {
        let mut other = value.clone();
        let requested = &mut other["view"]["experiment"]["trials"][0]["outcome"]["result"]["encode"]
            ["requested"][part];
        match (requested.as_object_mut(), change.as_object()) {
            (Some(requested), Some(change)) => requested.extend(change.clone()),
            _ => unreachable!("{part}"),
        }
        assert!(
            matches!(parse_value(&other, &dir.0), Err(FileError::Limit(_))),
            "{part} {}",
            change.as_object().map_or(0, serde_json::Map::len)
        );
    }
    // A path that is not a plain local path leaves the experiment out.
    let wire = serde_json::to_value(foreign())?;
    let mut foreign = value.clone();
    foreign["view"]["experiment"]["source"]["path"] = wire.clone();
    for trial in foreign["view"]["experiment"]["trials"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        trial["job"]["source"] = wire.clone();
        trial["outcome"]["result"]["encode"]["source"]["path"] = wire.clone();
        trial["metrics"]["request"]["identity"]["a"]["input"]["source"]["path"] = wire.clone();
    }
    let loaded = parse_value(&foreign, &dir.0)?;
    assert_eq!(loaded.view.experiment, None);
    assert_eq!(loaded.refused, 1);
    // Hostile text from the file is cleaned.
    let mut hostile = value;
    hostile["view"]["experiment"]["trials"][1]["unmeasured"] = json!("a\u{202E}b\nc");
    let loaded = parse_value(&hostile, &dir.0)?;
    let trial = &loaded
        .view
        .experiment
        .unwrap_or_else(|| unreachable!())
        .trials[1];
    assert_eq!(trial.unmeasured.as_deref(), Some("abc"));
    assert!(matches!(
        trial.outcome,
        Some(TrialOutcome::Completed { .. })
    ));
    Ok(())
}

#[test]
fn structural_quality_metrics_need_format_9() -> TestResult {
    let dir = Scratch::new("investigation-structural");
    let media = dir.path("media");
    let mut snapshot = snapshot(&media);
    let mut experiment = crate::experiment::tests::ssim_sample(&media);
    for trial in &mut experiment.trials {
        trial.item = None;
    }
    let metrics = crate::metrics::tests::with_ssim(saved_metrics(&media));
    snapshot.view.metrics = Some(metrics.clone());
    snapshot.view.experiment = Some(experiment.clone());
    let path = dir.path("work.json");
    save(&path, snapshot, None)?;

    let loaded = load(&path)?;
    assert_eq!(loaded.view.metrics, Some(metrics));
    assert_eq!(loaded.view.experiment, Some(experiment));

    let mut old: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(old["version"], json!(9));
    old["version"] = json!(8);
    let refused = |file: &Value| {
        assert!(matches!(
            parse_value(file, &dir.0),
            Err(FileError::Limit(
                "a structural quality metric in a format that has none"
            ))
        ));
    };
    let mut comparison = old.clone();
    comparison["view"]
        .as_object_mut()
        .ok_or("the view")?
        .remove("experiment");
    refused(&comparison);
    old["view"]
        .as_object_mut()
        .ok_or("the view")?
        .remove("metrics");
    let mut policy_only = old.clone();
    for trial in policy_only["view"]["experiment"]["trials"]
        .as_array_mut()
        .ok_or("the trials")?
    {
        trial.as_object_mut().ok_or("a trial")?.remove("metrics");
    }
    refused(&policy_only);
    old["view"]["experiment"]
        .as_object_mut()
        .ok_or("the experiment")?
        .remove("structural");
    refused(&old);
    Ok(())
}
#[test]
#[allow(clippy::too_many_lines)] // One report for each state of a measurement.
fn a_report_states_the_measurement_of_the_comparison_as_it_is() {
    use crate::metrics::Metrics;
    use crate::metrics::tests::{compared, measured, row, saved};
    use studio_domain::analysis::AnalysisFailure;
    use studio_domain::compare::metrics::MetricEnd;

    let compare = compared((4, 8), (4, 8));
    let text = |compare: &Compare, metrics: &Metrics| {
        report(
            &Record::default(),
            &analysis::Analysis::new(),
            &Decisions::default(),
            compare,
            metrics,
            &Verified::default(),
            &provenance(),
        )
    };
    let has = |text: &str, expected: &[&str]| {
        for line in expected {
            assert!(text.contains(line), "{line:?} is not in:\n{text}");
        }
    };
    let rows = [0, 1, 2, 3].map(|n| row(n, [4, 0, 0]));

    // Not computed.
    has(
        &text(&compare, &Metrics::default()),
        &[
            "    Read and verified in this session.\n",
            "    Metrics: not computed.\n",
        ],
    );

    // Complete, with its range, coverage, scope, aggregate and policy.
    let complete = measured(&compare, &rows, Some(MetricEnd::Complete));
    let done = [
        "    Range: all rows of the alignment.\n",
        "    Coverage: 4 rows. 4 matched pairs. 0 outputs of side A and 0 of side B have no \
         match. 0 rows are outside the range.\n",
        "    Scope: These values cover all 4 pictures of both sides.\n",
        "    Aggregate. Y. Mean squared error: 1.000. PSNR: 48.13 dB.\n",
        "    Aggregate. U. Mean squared error: 0.000. PSNR: infinite, the samples are identical.\n",
        "    Aggregate. All planes. Mean squared error: 0.667.",
        "    Policy: 8-bit samples: the peak is 255.",
    ];
    let measured_now = text(&compare, &complete);
    has(
        &measured_now,
        &["    Metrics: complete. Measured 4 pairs. Measured in this session.\n"],
    );
    has(&measured_now, &done);
    assert!(!measured_now.contains("not computed"), "{measured_now}");

    // The same measurement, as the journal or a file kept it: it applies,
    // and the report says that it was not measured in this session.
    let kept = Metrics::restored(complete.saved().cloned(), Vec::new());
    let restored = text(&compare, &kept);
    has(
        &restored,
        &[
            "    Metrics: complete. Measured 4 pairs. Saved measurement. It applies: the files, \
           the codec, the film grain policy and the alignment are the same. Studio did not \
           measure it in this session.\n",
        ],
    );
    has(&restored, &done);

    // Partial: stopped, failed, or still running. A failure message can
    // hold a path. It is not in the report.
    let stopped = measured(&compare, &rows[..2], Some(MetricEnd::Cancelled));
    has(
        &text(&compare, &stopped),
        &[
            "    Metrics: partial. The user stopped the measurement after 2 of 4 pairs. \
             Measured in this session.\n",
            "    Scope: Partial result: 2 of 4 pairs. These values are not a score of the \
             streams.\n",
            "    Aggregate. Y. Mean squared error: 1.000.",
        ],
    );
    let failed = measured(
        &compare,
        &rows[..2],
        Some(MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            message: "/private-folder/b.ivf changed.".into(),
        }),
    );
    let failed = text(&compare, &failed);
    has(
        &failed,
        &["    Metrics: partial. The measurement failed after 2 of 4 pairs."],
    );
    assert!(!failed.contains("private-folder"), "{failed}");
    let running = measured(&compare, &rows[..2], None);
    has(
        &text(&compare, &running),
        &[
            "    Metrics: in progress. 2 of 4 pairs are measured in this session. These values \
           are not a result.\n",
        ],
    );
    // The engine process ends during the measurement: the engine did not
    // check the files after the rows, so the report gives no value of them.
    let mut interrupted = measured(&compare, &rows[..2], None);
    interrupted.interrupted("/private-folder/engine exit status 9");
    let interrupted = text(&compare, &interrupted);
    has(
        &interrupted,
        &[
            "    Metrics: interrupted. The engine did not end the measurement. Studio did not \
             check the files after the measured pairs. Their values are not a result. Studio \
             keeps none of them.\n",
            "    Coverage: 4 rows. 4 matched pairs.",
            "    Policy: 8-bit samples: the peak is 255.",
        ],
    );
    for absent in ["Scope", "Aggregate", "private-folder"] {
        assert!(!interrupted.contains(absent), "{absent}: {interrupted}");
    }

    // A measurement of other files does not apply to this comparison.
    let other = Metrics::restored(Some(saved(&abs("/m/x.ivf"), &abs("/m/y.ivf"))), Vec::new());
    let other = text(&compare, &other);
    has(
        &other,
        &["    Metrics: not applicable. The files, the codec"],
    );
    assert!(!other.contains("Aggregate"), "{other}");

    // A comparison that is not read: a saved measurement is not verified.
    let unread = Compare::restored(Some(comparison(&abs("/m/a.ivf"), &abs("/m/b.ivf"))));
    has(
        &text(&unread, &kept),
        &[
            "    Sample comparison and alignment: not computed.\n",
            "    Metrics: not verified. A saved measurement applies only after Studio reads \
             the pair again.\n",
        ],
    );
}

#[test]
fn a_field_that_studio_does_not_write_is_refused_at_every_depth() -> TestResult {
    let dir = Scratch::new("investigation-unknown-field");
    let valid = saved_json(&dir)?;
    // The forged names sit in the journal and domain values that the file
    // embeds. Each of those readers ignores a field it does not know.
    let forged: [&dyn Fn(&mut Value); 9] = [
        &|v| v["view"]["evidence"] = json!(true),
        &|v| v["view"]["documents"][0]["cache"] = json!("/tmp/x"),
        &|v| v["view"]["documents"][0]["read"]["trusted"] = json!(true),
        &|v| v["view"]["documents"][0]["read"]["filter"]["hidden"] = json!(1),
        &|v| v["view"]["documents"][0]["read"]["fingerprint"]["inode"] = json!(7),
        &|v| v["view"]["comparison"]["setup"]["b"]["exec"] = json!("sh"),
        &|v| v["view"]["comparison"]["verified"] = json!(true),
        &|v| v["view"]["metrics"]["request"]["identity"]["a"]["url"] = json!("http://x"),
        &|v| v["view"]["layout"]["dock"] = json!("left"),
    ];
    for (at, change) in forged.into_iter().enumerate() {
        let mut value = valid.clone();
        change(&mut value);
        // The journal form alone takes the field without a notice.
        assert!(serde_json::from_value::<JournalView>(value["view"].clone()).is_ok());
        let result = parse_value(&value, &dir.0);
        assert!(
            matches!(
                result,
                Err(FileError::Limit("a field that Studio does not write"))
            ),
            "{at}: {result:?}"
        );
    }
    // A field that Studio does not write, with a value that changes nothing.
    let mut value = valid.clone();
    value["view"]["comparison"]["position"] = Value::Null;
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit(_))
    ));
    assert!(parse_value(&valid, &dir.0).is_ok());
    Ok(())
}

#[test]
fn a_format_4_file_opens_with_the_default_view_and_no_block() -> TestResult {
    let dir = Scratch::new("investigation-format-4");
    let mut value = saved_json(&dir)?;
    value["version"] = json!(4);
    // Format 4 has no layout and no tab, operating point or grain policy.
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit("a view value in a format that has none"))
    ));
    without_format_5(&mut value);
    let loaded = parse_value(&value, &dir.0)?;
    assert_eq!(loaded.view.layout, crate::analysis::Layout::default());
    for doc in &loaded.view.documents {
        let restore = doc.restore.clone().ok_or("a view")?;
        assert_eq!(
            (restore.tab, restore.layer, restore.grain),
            (
                0,
                LayerDecodeSelection::Default,
                studio_domain::preview::GrainPolicy::Apply
            )
        );
        // The rest of the view is kept.
        assert_eq!(restore.selected, Some(3));
    }
    Ok(())
}

#[test]
fn a_format_5_file_opens_with_the_default_picture_views() -> TestResult {
    let dir = Scratch::new("investigation-format-5");
    let mut value = saved_json(&dir)?;
    value["version"] = json!(5);
    // Format 5 has no picture view.
    assert!(matches!(
        parse_value(&value, &dir.0),
        Err(FileError::Limit("a view value in a format that has none"))
    ));
    without_format_6(&mut value);
    let loaded = parse_value(&value, &dir.0)?;
    assert_eq!(
        loaded.view.comparison.map(|saved| saved.view),
        Some(SavedView::default())
    );
    for doc in &loaded.view.documents {
        let restore = doc.restore.clone().ok_or("a view")?;
        assert_eq!((restore.surface, restore.zoom), (PictureSurface::Rgb, 0));
        // The values of format 5 are kept.
        assert_eq!((restore.tab, restore.layer), (5, operating_point()));
    }
    Ok(())
}

#[test]
fn a_picture_view_value_outside_its_limits_refuses_the_whole_file() -> TestResult {
    use studio_domain::compare::MAX_DIFFERENCE_GAIN;
    let dir = Scratch::new("investigation-view-limits");
    let saved = saved_json(&dir)?;
    let edit = |edit: &dyn Fn(&mut Value)| {
        let mut value = saved.clone();
        edit(&mut value);
        parse_value(&value, &dir.0)
    };
    let refused = "a comparison view with a value outside its limits";
    for (field, wrong) in [
        ("gain", json!(MAX_DIFFERENCE_GAIN + 1)),
        ("gain", json!(0)),
        ("gain", json!(3)),
    ] {
        let result = edit(&|v| v["view"]["comparison"]["view"]["display"][field] = wrong.clone());
        assert!(matches!(result, Err(FileError::Limit(why)) if why == refused));
    }
    for (field, wrong) in [
        ("wipe", json!(crate::compare::pictures::WIPE_STEPS + 1)),
        ("zoom", json!(3)),
    ] {
        let result = edit(&|v| v["view"]["comparison"]["view"][field] = wrong.clone());
        assert!(matches!(result, Err(FileError::Limit(why)) if why == refused));
    }
    // A value that is not of its type is not an investigation file.
    for (field, wrong) in [
        ("wipe", json!(-1)),
        ("wipe", json!(0.5)),
        ("mode", json!("overlay")),
    ] {
        let result = edit(&|v| v["view"]["comparison"]["view"][field] = wrong.clone());
        assert!(matches!(result, Err(FileError::Format(_))));
    }
    assert!(matches!(
        edit(&|v| v["view"]["documents"][0]["read"]["zoom"] = json!(32)),
        Err(FileError::Limit("a picture zoom that Studio does not have"))
    ));
    // The limits themselves are values of the view. A pan is any position:
    // the view keeps it inside the picture.
    let loaded = edit(&|v| {
        let view = &mut v["view"]["comparison"]["view"];
        view["wipe"] = json!(crate::compare::pictures::WIPE_STEPS);
        view["display"]["gain"] = json!(MAX_DIFFERENCE_GAIN);
        view["origin"] = json!([u32::MAX, 0]);
        v["view"]["documents"][0]["read"]["zoom"] = json!(16);
    })?;
    let view = loaded.view.comparison.map(|saved| saved.view);
    assert_eq!(
        view.map(|view| (view.wipe, view.display.gain, view.origin)),
        Some((
            crate::compare::pictures::WIPE_STEPS,
            MAX_DIFFERENCE_GAIN,
            Some((u32::MAX, 0))
        ))
    );
    // A field that Studio does not write is still refused.
    assert!(matches!(
        edit(&|v| v["view"]["comparison"]["view"]["overlay"] = json!(true)),
        Err(FileError::Limit("a field that Studio does not write"))
    ));
    Ok(())
}

/// A coding block of the partition map, as Studio decoded it with [`CODEC`].
fn saved_block() -> crate::analysis::SavedBlock {
    serde_json::from_value(json!({
        "codec_revision": CODEC,
        "frame": {
            "coded_offset": 44,
            "sequence_offset": 12,
            "layers": {"extended": 0, "embedded": 0, "temporal": 0}
        },
        "output": 1,
        "layer": {"kind": "default"},
        "key": {"coding": {"tile": 0, "tree": "shared", "coded": {"x": 16, "y": 0, "width": 16, "height": 16}}},
        "point": [20, 4],
        "map": "partitions",
        "plane": null
    }))
    .unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn a_block_bookmark_keeps_its_block_and_its_decoder_revision() -> TestResult {
    let dir = Scratch::new("investigation-block");
    let mut snapshot = snapshot(&dir.path("media"));
    let mut mark = bookmark("a.ivf", "the seam block");
    if let Target::Stream { block, .. } = &mut mark.target {
        *block = Some(saved_block());
    }
    snapshot.view.investigation.bookmarks.push(mark.clone());
    let file = dir.path("work.json");
    save(&file, snapshot, None)?;
    let loaded = load(&file)?;
    assert_eq!(loaded.view.investigation.bookmarks[1], mark);
    let text = report(
        &loaded.view.investigation,
        &analysis::Analysis::new(),
        &Decisions::default(),
        &Compare::default(),
        &crate::metrics::Metrics::default(),
        &Verified::default(),
        &provenance(),
    );
    assert!(text.contains("2. a.ivf, byte 44 (0x2C), OBU 3"), "{text}");

    let saved: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let edit = |edit: &dyn Fn(&mut Value)| {
        let mut value = saved.clone();
        edit(&mut value);
        parse_value(&value, &dir.0)
    };
    assert!(saved["view"]["investigation"]["bookmarks"][1]["target"]["block"].is_object());
    // Format 4 has no block bookmark.
    assert!(matches!(
        edit(&|v| {
            without_format_5(v);
            v["version"] = json!(4);
        }),
        Err(FileError::Limit(
            "a block bookmark in a format that has none"
        ))
    ));
    let refused: [&dyn Fn(&mut Value); 5] = [
        &|v| v["view"]["investigation"]["bookmarks"][1]["target"]["block"]["map"] = json!("off"),
        &|v| {
            v["view"]["investigation"]["bookmarks"][1]["target"]["block"]["key"]["coding"]["coded"]
                ["height"] = json!(0);
        },
        &|v| {
            v["view"]["investigation"]["bookmarks"][1]["target"]["block"]["codec_revision"] =
                json!("f".repeat(65));
        },
        &|v| {
            v["view"]["investigation"]["bookmarks"][1]["target"]["block"]["codec_revision"] =
                json!("abc\u{202e}");
        },
        &|v| v["view"]["documents"][0]["read"]["tab"] = json!(8),
    ];
    for (at, change) in refused.into_iter().enumerate() {
        let result = edit(change);
        assert!(
            matches!(result, Err(FileError::Limit(_))),
            "{at}: {result:?}"
        );
    }
    assert!(edit(&|v| v["view"]["documents"][0]["read"]["tab"] = json!(-1)).is_err());
    Ok(())
}
