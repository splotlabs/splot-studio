// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

#[test]
fn a_version_11_view_opens_with_the_default_layout_and_view() -> serde_json::Result<()> {
    let dir = Scratch::new("migrate-11");
    let path = dir.path(FILE_NAME);
    let mut value = serde_json::to_value(journal())?;
    value["version"] = serde_json::json!(11);
    let view = &mut value["view"];
    if let Some(view) = view.as_object_mut() {
        view.remove("layout");
    }
    if let Some(read) = view["documents"][1]["read"].as_object_mut() {
        for name in ["tab", "layer", "grain"] {
            read.remove(name);
        }
    }
    // The journal is lenient: a field that this build does not know is ignored.
    view["documents"][1]["read"]["later"] = serde_json::json!(true);
    assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
    let Loaded::Found(migrated) = load(&path) else {
        unreachable!("{:?}", load(&path))
    };
    assert_eq!(migrated.version, PRE_REFERENCE_VERSION);
    assert_eq!(migrated.view.layout, Layout::default());
    let read = migrated.view.documents[1].read.clone();
    assert_eq!(
        read.map(|r| (r.tab, r.layer, r.grain, r.selected_element)),
        Some((
            0,
            LayerDecodeSelection::Default,
            GrainPolicy::Apply,
            Some(3)
        ))
    );
    Ok(())
}

#[test]
fn a_version_14_view_opens_with_the_default_picture_views() -> serde_json::Result<()> {
    let dir = Scratch::new("migrate-14");
    let path = dir.path(FILE_NAME);
    let mut value = serde_json::to_value(journal())?;
    value["version"] = serde_json::json!(14);
    let view = &mut value["view"];
    if let Some(comparison) = view["comparison"].as_object_mut() {
        comparison.remove("view");
    }
    if let Some(read) = view["documents"][1]["read"].as_object_mut() {
        for name in ["surface", "zoom"] {
            read.remove(name);
        }
    }
    assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
    let Loaded::Found(migrated) = load(&path) else {
        unreachable!("{:?}", load(&path))
    };
    assert_eq!(migrated.version, PRE_REFERENCE_VERSION);
    assert_eq!(
        migrated.view.comparison.map(|saved| saved.view),
        Some(crate::compare::pictures::SavedView::default())
    );
    let read = migrated.view.documents[1].read.clone();
    assert_eq!(
        read.map(|r| (r.surface, r.zoom, r.tab, r.selected_element)),
        Some((PictureSurface::Rgb, 0, 0, Some(3)))
    );
    Ok(())
}

/// A version 16 journal has no published file: its results keep their
/// jobs and are identified by the size, as before. Version 17 keeps the
/// published file of a report, a converted result and a compared job.
#[test]
fn a_version_16_journal_keeps_results_that_only_their_size_identifies() -> serde_json::Result<()> {
    use studio_domain::job::PublishedFile;

    let dir = Scratch::new("migrate-16");
    let path = dir.path(FILE_NAME);
    let mut old = journal();
    let mut done = old.items[0].clone();
    done.id = 5;
    let report = JobReport {
        timing: None,
        trace: None,
        destination: job().destination,
        pass_digest: None,
        frames: 5,
        bytes: 82,
        published: None,
        checks: Vec::new(),
        disclosures: Vec::new(),
    };
    done.state = JournalState::Completed {
        job: job(),
        report: report.clone(),
    };
    old.items.push(done);
    let mut value = serde_json::to_value(&old)?;
    value["version"] = serde_json::json!(16);
    assert!(
        value["items"][4]["state"]["report"]
            .get("published")
            .is_none()
    );
    assert!(
        value["view"]["documents"][1]["origin"]
            .get("file")
            .is_none()
    );
    assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
    let Loaded::Found(migrated) = load(&path) else {
        unreachable!("{:?}", load(&path))
    };
    assert_eq!(migrated.version, PRE_REFERENCE_VERSION);
    assert!(matches!(
        &migrated.items[4].state,
        JournalState::Completed { report: r, .. } if r.published.is_none() && r.bytes == 82
    ));
    let result = saved(&migrated.view.documents[1]).map(|s| s.origin);
    assert!(
        matches!(&result, Some(Origin::Result(r)) if r.file.is_none() && r.bytes == 82),
        "{result:?}"
    );

    // Version 17 keeps the published file everywhere.
    let file = PublishedFile {
        fingerprint: SourceFingerprint {
            len: 82,
            modified: Some((5, 6)),
        },
        file_id: None,
        digest: digest(),
    };
    let mut new = migrated;
    let JournalState::Completed { report, .. } = &mut new.items[4].state else {
        unreachable!("expected a completed job");
    };
    report.published = Some(Box::new(file.clone()));
    let JournalOrigin::Result { file: kept, .. } = &mut new.view.documents[1].origin else {
        unreachable!("expected a result document");
    };
    *kept = Some(file.clone());
    let encode = new
        .view
        .comparison
        .as_mut()
        .and_then(|saved| saved.setup.b.encode.as_mut())
        .unwrap_or_else(|| unreachable!("expected a compared encode job"));
    encode.file = Some(file);
    new.version = 17;
    assert!(fs::write(&path, serde_json::to_vec(&new)?).is_ok());
    new.version = PRE_REFERENCE_VERSION;
    assert_eq!(load(&path), Loaded::Found(new));
    Ok(())
}

#[test]
fn a_journalled_zoom_that_the_viewer_does_not_offer_is_fit() -> serde_json::Result<()> {
    let mut value = serde_json::to_value(journal())?;
    value["view"]["documents"][1]["read"]["zoom"] = serde_json::json!(3);
    let journal: Journal = serde_json::from_value(value)?;
    let restore = |journal: &Journal| saved(&journal.view.documents[1]).and_then(|s| s.restore);
    assert_eq!(restore(&journal).map(|r| r.zoom), Some(0));
    let mut valid = journal.clone();
    if let Some(read) = &mut valid.view.documents[1].read {
        read.zoom = 16;
    }
    assert_eq!(restore(&valid).map(|r| r.zoom), Some(16));
    Ok(())
}

#[test]
fn a_version_19_journal_defaults_workbench_and_v20_clamps_restored_sizes() -> serde_json::Result<()>
{
    let dir = Scratch::new("version-20");
    let path = dir.path(FILE_NAME);
    let mut old = serde_json::to_value(journal())?;
    old["version"] = serde_json::json!(19);
    assert!(old.get("workbench").is_none());
    old["view"]["layout"]["timeline"] = serde_json::json!(false);
    assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
    let Loaded::Found(migrated) = load(&path) else {
        unreachable!("{:?}", load(&path));
    };
    assert_eq!(migrated.version, PRE_REFERENCE_VERSION);
    assert_eq!(migrated.workbench, None);

    old["view"]["layout"]["timeline"] = serde_json::json!(true);
    assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
    let Loaded::Found(with_timeline) = load(&path) else {
        unreachable!("{:?}", load(&path));
    };
    assert_eq!(
        with_timeline.workbench,
        Some(WorkbenchPrefs {
            task: AnalyzeTask::Statistics.as_index(),
            ..WorkbenchPrefs::default()
        })
    );

    let mut custom = migrated;
    custom.workbench = Some(WorkbenchPrefs {
        task: 1,
        inspect_detail: 5,
        navigator_open: true,
        inspector_open: false,
        dock_open: false,
        inspect_bytes_open: true,
        navigator_width: 9999,
        inspector_width: 12,
        dock_height: 800,
    });
    custom.version = 20;
    assert!(fs::write(&path, serde_json::to_vec(&custom)?).is_ok());
    custom.version = PRE_REFERENCE_VERSION;
    let Loaded::Found(loaded) = load(&path) else {
        unreachable!("{:?}", load(&path));
    };
    assert_eq!(loaded, custom);
    let layout = loaded.workbench.map_or_default(WorkbenchPrefs::into_layout);
    assert_eq!(layout.task, AnalyzeTask::Bitstream);
    assert_eq!(layout.inspect_detail, InspectDetail::Blocks);
    assert!(layout.navigator_open);
    assert!(!layout.inspector_open);
    assert!(!layout.dock_open);
    assert!(layout.inspect_bytes_open);
    assert!(!layout.focus_viewer);
    assert_eq!(layout.navigator_width, WorkbenchLayout::NAV_RANGE.1);
    assert_eq!(layout.inspector_width, WorkbenchLayout::INSPECTOR_RANGE.0);
    assert_eq!(layout.dock_height, WorkbenchLayout::DOCK_RANGE.1);
    Ok(())
}

#[test]
fn a_version_20_journal_drops_retired_report_checks_on_migration() -> serde_json::Result<()> {
    use studio_domain::job::{Check, CheckKind, CheckOutcome};

    let dir = Scratch::new("version-21");
    let path = dir.path(FILE_NAME);
    let mut old: serde_json::Value = serde_json::from_str(VERSION_1)?;
    old["version"] = serde_json::json!(20);
    old["items"][0]["state"]["report"]["checks"] = serde_json::json!([
        {"kind": "structure", "outcome": {"outcome": "passed"}},
        {"kind": "splot_decode", "outcome": {"outcome": "passed"}},
        {"kind": "avm_decode", "outcome": {"outcome": "not_run", "reason": "not installed"}}
    ]);
    let expected_checks = vec![
        Check {
            kind: CheckKind::Structure,
            outcome: CheckOutcome::Passed,
        },
        Check {
            kind: CheckKind::SplotDecode,
            outcome: CheckOutcome::Passed,
        },
    ];

    assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
    let loaded = load(&path);
    let Loaded::Found(migrated) = loaded else {
        unreachable!("{loaded:?}");
    };
    assert_eq!(migrated.version, PRE_REFERENCE_VERSION);
    let JournalState::Completed { report, .. } = &migrated.items[0].state else {
        unreachable!("{:?}", migrated.items[0].state);
    };
    assert_eq!(report.checks, expected_checks);

    // Pre-v21 with the retired check and a corrupt view recovers the queue.
    let mut bad_view = old.clone();
    bad_view["view"] = serde_json::json!({"workspace": "invalid"});
    assert!(fs::write(&path, serde_json::to_vec(&bad_view)?).is_ok());
    let recovered = load(&path);
    let Loaded::ViewUnreadable { journal, .. } = recovered else {
        unreachable!("{recovered:?}");
    };
    let JournalState::Completed { report, .. } = &journal.items[0].state else {
        unreachable!("{:?}", journal.items[0].state);
    };
    assert_eq!(report.checks, expected_checks);

    // A duplicate top-level view field still discards the view and recovers the queue.
    let dup_view =
        serde_json::to_string(&bad_view)?.replacen("\"view\":", "\"view\":{},\"view\":", 1);
    assert!(fs::write(&path, dup_view.as_bytes()).is_ok());
    assert!(matches!(load(&path), Loaded::ViewUnreadable { .. }));

    // Any other unknown check kind in pre-v21 is still moved aside.
    let mut unknown_kind = old.clone();
    unknown_kind["items"][0]["state"]["report"]["checks"] = serde_json::json!([
        {"kind": "bogus_check", "outcome": {"outcome": "failed", "detail": "broken"}}
    ]);
    assert!(fs::write(&path, serde_json::to_vec(&unknown_kind)?).is_ok());
    assert!(matches!(load(&path), Loaded::MovedAside { .. }));

    // A pre-v21 journal with a malformed check entry is still moved aside.
    let mut corrupt = old.clone();
    corrupt["items"][0]["state"]["report"]["checks"] = serde_json::json!([{"kind": 123}]);
    assert!(fs::write(&path, serde_json::to_vec(&corrupt)?).is_ok());
    assert!(matches!(load(&path), Loaded::MovedAside { .. }));

    // Duplicate top-level keys in pre-v21 are rejected rather than collapsed.
    let duplicate =
        serde_json::to_string(&old)?.replacen("\"items\":", "\"items\":[],\"items\":", 1);
    assert!(fs::write(&path, duplicate.as_bytes()).is_ok());
    assert!(matches!(load(&path), Loaded::MovedAside { .. }));

    // Version 21 and the current format reject the retired check.
    for version in [21, VERSION] {
        old["version"] = serde_json::json!(version);
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let loaded = load(&path);
        assert!(
            matches!(loaded, Loaded::MovedAside { .. }),
            "{version}: {loaded:?}"
        );
    }
    Ok(())
}
