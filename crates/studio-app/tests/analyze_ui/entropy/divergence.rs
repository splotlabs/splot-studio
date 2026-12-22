// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c11-divergence. File dialogs return paths in the test's private directory.

use slint::private_unstable_api::re_exports::ItemRc;
use std::path::Path;
use studio_app::analysis::EntropyFile;
use studio_app::investigation::{RelinkError, verify_source};
use studio_app::session::UiEffect;
use studio_domain::blocks::{
    BlockCoverage, EntropyComparison, EntropyTrace, MAX_ENTROPY_TRACE_BYTES,
};

use super::*;

type Check = Result<(), Box<dyn std::error::Error>>;

fn task(viewer: &mut Viewer<'_>, save: bool) -> EntropyFile {
    let ui = viewer.window.global::<EntropyView>();
    if save {
        ui.invoke_save_trace();
    } else {
        ui.invoke_compare_trace();
    }
    requested(viewer, save)
}

fn requested(viewer: &mut Viewer<'_>, save: bool) -> EntropyFile {
    let ui = viewer.window.global::<EntropyView>();
    let input = viewer
        .inputs
        .borrow_mut()
        .pop()
        .unwrap_or_else(|| unreachable!("File action"));
    let outcome = viewer.session.analysis_input(input);
    let [UiEffect::ShowEntropyDialog { id, save: dialog }] = outcome.ui.as_slice() else {
        unreachable!("Expected the entropy dialog. {}", ui.get_file_notice());
    };
    assert_eq!(*dialog, save);
    viewer.flush();
    assert!(ui.get_trace_busy() && !ui.get_can_trace());
    viewer
        .session
        .analysis()
        .entropy_file(*id)
        .unwrap_or_else(|| unreachable!("Missing entropy snapshot"))
}

fn run(viewer: &mut Viewer<'_>, save: bool, path: &Path) {
    let reply = task(viewer, save).run(path, None);
    assert!(viewer.session.entropy_file_finished(reply).analysis);
    viewer.flush();
    assert!(!viewer.window.global::<EntropyView>().get_trace_busy());
}

fn keyboard_request(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    save: bool,
    path: &Path,
) {
    let window = viewer.window;
    let label = if save { "Save Trace" } else { "Compare Trace" };
    window.global::<EntropyView>().set_trace_open(true);
    assert!(
        (0..96).any(|_| {
            press(window, Key::Tab);
            accessibility::focused(window, label)
        }),
        "Cannot focus {label}"
    );
    press(window, Key::Return);
    let work = requested(viewer, save);
    render_once(platform, window);
    assert!(
        accessibility::focused(window, label),
        "Lost {label} while checking"
    );
    viewer.session.entropy_file_finished(work.run(path, None));
    viewer.flush();
    render_once(platform, window);
    assert!(
        accessibility::focused(window, label),
        "Lost {label} after checking"
    );
}

pub(super) fn adaptive(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) -> Check {
    let window = viewer.window;
    let ui = window.global::<EntropyView>();
    let path = scratch.0.join("adaptive.json");
    keyboard_request(platform, viewer, true, &path);
    let saved = fs::read(&path)?;
    assert!(!std::str::from_utf8(&saved)?.contains(".ivf"));
    run(viewer, true, &path);
    assert!(ui.get_file_notice().contains("Cannot save"));
    assert_eq!(fs::read(&path)?, saved);
    keyboard_request(platform, viewer, false, &path);
    assert!(
        ui.get_comparison().starts_with("All 35 operations match"),
        "{}",
        ui.get_file_notice()
    );

    let mut trace: EntropyTrace = serde_json::from_slice(&saved)?;
    assert_eq!(trace.frame.coded_offset, 83);
    incompatible(&trace);
    let cutoff = &mut trace.page.symbols[6]
        .cdf_after
        .as_mut()
        .ok_or("Missing CDF")?
        .cutoffs_q15[0];
    assert_eq!(*cutoff, 31684);
    *cutoff = 31685;
    fs::write(&path, serde_json::to_vec(&trace)?)?;
    ui.invoke_search("hidden".into());
    viewer.settle();
    run(viewer, false, &path);
    let message = ui.get_comparison();
    assert!(
        message.contains("ordinal 6 (all_zero). 6 preceding operations match."),
        "{message}"
    );
    assert!(message.contains("CDF Q15 after. Current [31684]. Imported [31685]."));
    assert!(message.contains("Trace SHA-256"));
    assert!(ui.get_query().is_empty() && ui.get_detail().contains("symbol 6."));
    assert!(ui.invoke_capture_text().contains(message.as_str()));
    assert!(
        viewer
            .session
            .offline_report()?
            .text()
            .contains(message.as_str())
    );
    ui.invoke_pick(0);
    viewer.settle();
    assert!(!ui.get_detail().contains("symbol 6."));
    assert!(
        viewer
            .session
            .offline_report()?
            .text()
            .contains("Current operation at the first difference\n6\tall_zero")
    );
    render_once(platform, window);
    assert!((0..96).any(|_| {
        press(window, Key::Tab);
        accessibility::focused(window, "Show Difference")
    }));
    press(window, Key::Return);
    viewer.settle();
    assert!(ui.get_detail().contains("symbol 6."));
    // The list scrolls to the operation.
    render_once(platform, window);
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let label = ui.get_rows().row_data(6).ok_or("Missing row")?.accessible;
    assert!(
        accessibility::find_accessible_item(&root, &|_, name| label == name).is_some(),
        "{label} is not in the list"
    );

    let stale = task(viewer, false).run(&path, None);
    ui.invoke_cancel_trace();
    viewer.settle();
    let pending = task(viewer, false);
    assert!(!viewer.session.entropy_file_finished(stale).analysis);
    ui.invoke_cancel_trace();
    viewer.settle();
    assert!(
        !viewer
            .session
            .entropy_file_finished(pending.run(&path, None))
            .analysis
    );
    assert!(ui.get_comparison().is_empty() && ui.get_file_notice().contains("stopped"));

    invalid_files(viewer, scratch, &path, &saved)
}

fn invalid_files(
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
    path: &Path,
    saved: &[u8],
) -> Check {
    let ui = viewer.window.global::<EntropyView>();
    let oversized = scratch.0.join("oversized.json");
    fs::File::create(&oversized)?.set_len(MAX_ENTROPY_TRACE_BYTES + 1)?;
    run(viewer, false, &oversized);
    assert!(ui.get_comparison().is_empty());
    assert!(
        ui.get_file_notice().contains("64 MiB"),
        "{}",
        ui.get_file_notice()
    );
    for bytes in [b"{}".as_slice(), &saved[..saved.len() - 1]] {
        fs::write(path, bytes)?;
        run(viewer, false, path);
        assert!(ui.get_comparison().is_empty() && !ui.get_file_notice().is_empty());
    }
    // The short parts cannot hold a long value for the parser to copy.
    for part in ["/source", "/selection", "/page/scope"] {
        let mut long: serde_json::Value = serde_json::from_slice(saved)?;
        let part = long.pointer_mut(part).ok_or("no such part")?;
        part["extra"] = serde_json::json!(vec![0; 4096]);
        fs::write(path, serde_json::to_vec(&long)?)?;
        run(viewer, false, path);
        assert!(ui.get_comparison().is_empty() && !ui.get_file_notice().is_empty());
    }
    let mut extra: serde_json::Value = serde_json::from_slice(saved)?;
    extra["page"]["symbols"][0]["command"] = serde_json::json!("open /private/example");
    fs::write(path, serde_json::to_vec(&extra)?)?;
    run(viewer, false, path);
    assert!(ui.get_comparison().is_empty());
    assert!(!ui.get_file_notice().contains("/private"));
    Ok(())
}

fn incompatible(original: &EntropyTrace) {
    let rejected = |change: fn(&mut EntropyTrace)| {
        let mut other = original.clone();
        change(&mut other);
        assert!(original.compare(&other).is_err());
    };
    rejected(|t| t.source.sha256 = "0".repeat(64));
    rejected(|t| t.page.schema += 1);
    rejected(|t| t.page.codec_revision = "0".repeat(40));
    rejected(|t| t.frame.layers.temporal += 1);
    rejected(|t| t.page.end_ordinal += 1);
    rejected(|t| {
        let mut block = t.page.scope.block();
        block.tile += 1;
        t.page.scope = studio_domain::blocks::EntropyScope::Block(block);
    });
    rejected(|t| t.page.symbols.insert(3, t.page.symbols[3].clone()));
    rejected(|t| {
        t.page.symbols.remove(3);
    });
    rejected(|t| {
        t.page.symbols.drain(..6);
        t.page.start = 6;
    });
    rejected(|t| {
        t.page.symbols[6].before.value += 1;
    });
    let mut altered = original.clone();
    altered.page.symbols[6].value = 1;
    assert!(
        matches!(original.compare(&altered), Ok(EntropyComparison::Different { matched: 6, difference }) if difference.field == "Decoded value")
    );
    let mut other = original.clone();
    other.page.symbols[6].syntax = Some("different".into());
    assert_eq!(
        original.compare(&other),
        Ok(EntropyComparison::Unaligned { matched: 6 })
    );
    other.page.symbols.truncate(6);
    other.coverage = BlockCoverage::Truncated;
    assert_eq!(
        original.compare(&other),
        Ok(EntropyComparison::Equal {
            matched: 6,
            complete: false
        })
    );
}

pub(super) fn save_across_tiles(viewer: &mut Viewer<'_>, scratch: &ScratchDir) -> Check {
    let path = scratch.0.join("earlier.json");
    let ui = viewer.window.global::<EntropyView>();
    for (x, expected) in [(2, "Studio saved"), (52, "Cannot save")] {
        let reply = task(viewer, true).run(&path, None);
        ui.invoke_cancel_trace();
        viewer.settle();
        assert!(ui.get_trace_busy());
        pick(viewer, x);
        ui.invoke_read();
        viewer.settle();
        assert!(viewer.session.entropy_file_finished(reply).analysis);
        viewer.flush();
        assert!(ui.get_file_notice().is_empty() && ui.get_comparison().is_empty());
        assert!(
            viewer
                .window
                .global::<Analysis>()
                .get_notice()
                .contains(expected)
        );
        let trace: EntropyTrace = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(trace.page.scope.block().tile, 1);
    }
    Ok(())
}

pub(super) fn ten_bit(viewer: &mut Viewer<'_>, scratch: &ScratchDir) -> Check {
    let ui = viewer.window.global::<EntropyView>();
    let path = scratch.0.join("ten.json");
    run(viewer, true, &path);
    run(viewer, false, &path);
    let count = ui.get_rows().row_count();
    let message = ui.get_comparison();
    assert!(
        message.starts_with(&format!("All {count} operations match")),
        "{message} {}",
        ui.get_file_notice()
    );
    // Earlier versions saved at most 96 operations.
    let mut trace: EntropyTrace = serde_json::from_slice(&fs::read(&path)?)?;
    assert!(count > 96 && trace.page.symbols.len() == count);
    trace.page.symbols.truncate(96);
    trace.coverage = BlockCoverage::Truncated;
    fs::write(&path, serde_json::to_vec(&trace)?)?;
    run(viewer, false, &path);
    assert!(ui.get_comparison().starts_with("Partial comparison."));
    assert_eq!(trace.frame.coded_offset, 73);
    let first = &mut trace.page.symbols[0];
    first.cdf.as_mut().ok_or("Missing CDF")?.cutoffs_q15[0] = 605;
    first.cdf_after.clone_from(&first.cdf);
    fs::write(&path, serde_json::to_vec(&trace)?)?;
    run(viewer, false, &path);
    assert!(ui.get_comparison().contains("ordinal 0 (all_zero)"));
    assert!(
        ui.get_comparison()
            .contains("CDF Q15 before. Current [604]. Imported [605].")
    );
    assert!(ui.get_comparison().contains("Truncated"));
    assert!(
        viewer
            .session
            .offline_report()?
            .text()
            .contains(ui.get_comparison().as_str())
    );
    let source = viewer
        .session
        .analysis()
        .shown()
        .ok_or("Missing document")?
        .path()
        .to_owned();
    let mut replacement = TEN.to_vec();
    replacement[0] ^= 1;
    let copy = scratch.0.join("replacement.ivf");
    fs::write(&copy, &replacement)?;
    assert!(matches!(
        verify_source(&copy, &trace.source, &|| false),
        Err(RelinkError::Changed)
    ));
    let write = fs::write(&source, replacement);
    if cfg!(windows) {
        // The verified reader shares the source only with other readers.
        const ERROR_SHARING_VIOLATION: i32 = 32;
        assert!(matches!(write, Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)));
        assert_eq!(fs::read(&source)?, TEN);
        run(viewer, false, &path);
        assert!(ui.get_comparison().contains("ordinal 0 (all_zero)"));
    } else {
        write?;
        run(viewer, false, &path);
        assert!(ui.get_comparison().is_empty());
        assert!(!ui.get_file_notice().is_empty());
        fs::write(&source, TEN)?;
    }
    let path = scratch.0.join("quit.json");
    let checking = task(viewer, true);
    // This session has no journal. It still stops pending source checks.
    assert_eq!(
        viewer.session.shutdown().as_ref().err().map(String::as_str),
        Some("The journal is unavailable.")
    );
    let late = checking.run(&path, None);
    assert!(!viewer.session.entropy_file_finished(late).analysis);
    assert!(!path.exists());
    Ok(())
}
