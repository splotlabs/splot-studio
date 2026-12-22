// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::RefCell;

use slint::platform::Key;
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};
use slint::{ComponentHandle, Model, SharedString};
use studio_app::EntropyView;
use studio_app::analysis::{BlockOverlayInput, EntropyInput, Input};

use super::{Rig, Scratch, overlays};

const RECTANGLE: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-hrect-intra-64x64-q120.ivf");
// Lossless 64 × 64 luma and chroma blocks. Each has more symbols than the list shows at once.
const LOSSLESS: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-lossless-sdp-nondc-chroma-v-intra-64x64-10bit.ivf"
);

/// The end of the status of a capture that holds the whole scope.
const WHOLE: &str = " captured symbols in this scope.";

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch, clipboard: &RefCell<String>) {
    overlays::open(rig, scratch, "entropy symbols.ivf", RECTANGLE);
    // The tab needs a block. It shows the one in the middle of the picture.
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    rig.session.analysis_input(Input::EvidenceView(7));
    rig.idle("the symbols of the middle block");
    assert!(rig.session.analysis().selected_block().is_some());
    assert!(view(rig).get_rows().row_count() > 0, "read without a click");
    rig.session.block_overlay_input(BlockOverlayInput::Mode(1));
    rig.idle("the coding block map");
    let pick = |rig: &mut Rig, y| {
        rig.session.block_overlay_input(BlockOverlayInput::Pick {
            x: 42,
            y,
            width: 160,
            height: 160,
        });
    };
    pick(rig, 42);
    rig.session.analysis_input(Input::EvidenceView(7));
    rig.idle("the entropy symbols of the upper block");
    assert!(view(rig).get_rows().row_count() > 0, "read without a click");
    assert!(!view(rig).get_can_read());
    assert!(view(rig).get_scope().contains("Coding block (0, 0)"));
    assert!(view(rig).get_accounting().contains("estimated bits"));
    assert!(view(rig).get_accounting().contains("Tile payload"));
    assert!(view(rig).get_statistics().contains("captured blocks"));
    assert!(
        view(rig)
            .invoke_capture_text()
            .starts_with("Entropy capture TSV 3\n")
    );
    assert!(view(rig).invoke_capture_text().contains("Coverage\t"));

    view(rig).invoke_search("all_zero".into());
    rig.idle("the filtered transform start symbols");
    assert!(view(rig).get_rows().row_count() > 0);
    assert!(view(rig).get_can_read_transform());
    assert!(view(rig).get_detail().contains("Q15"));
    view(rig).invoke_read_transform();
    rig.idle("the owning transform");
    assert!(view(rig).get_scope().contains("transform"));
    let row = view(rig)
        .get_rows()
        .row_data(0)
        .unwrap_or_else(|| unreachable!("symbol"));
    assert_eq!(row.ordinal, "0");
    assert_eq!(row.operation, "all_zero");
    copy_with_keyboard(rig, clipboard);
    assert!(!view(rig).get_can_read_transform());
    assert!(view(rig).get_can_read_block());
    view(rig).invoke_read_block();
    rig.idle("the parent coding block");
    assert!(!view(rig).get_scope().contains(" transform"));
    assert!(view(rig).get_rows().row_count() > 0);

    pick(rig, 118);
    rig.idle("the new coding block");
    assert!(view(rig).get_scope().contains("Coding block (0, 32)"));
    assert!(view(rig).get_rows().row_count() > 0, "read without a click");
    assert!(
        view(rig)
            .invoke_capture_text()
            .starts_with("Entropy capture TSV 3\n")
    );

    whole_capture(rig, scratch);
    scroll_with_keys(rig, clipboard);
    stop_and_read_again(rig);
}

/// One read gets every symbol of the block, and each view counts them all.
fn whole_capture(rig: &mut Rig, scratch: &Scratch) {
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    super::a_byte_only_finding_keeps_both_offsets(rig, scratch);
    rig.session.investigation_input(
        studio_app::investigation::Input::Add,
        std::time::Instant::now(),
    );
    overlays::append(rig, scratch, "lossless entropy.ivf", LOSSLESS);
    rig.session.block_overlay_input(BlockOverlayInput::Mode(1));
    rig.idle("the lossless coding block map");
    rig.session.block_overlay_input(BlockOverlayInput::Pick {
        x: 40,
        y: 40,
        width: 160,
        height: 160,
    });
    rig.session.analysis_input(Input::EvidenceView(7));
    rig.idle("the lossless entropy capture");

    let count = view(rig).get_rows().row_count();
    assert!(count > 200, "{count}");
    assert_eq!(
        view(rig).get_status(),
        format!("{count} captured symbols in this scope.")
    );
    assert!(
        view(rig)
            .get_title()
            .starts_with(&format!("{count} symbols"))
    );
    assert!(!view(rig).get_can_read_next() && !view(rig).get_can_read());
    let accounting = view(rig).get_accounting();
    assert!(
        accounting.contains(&format!("of {count} symbols for this owner.")),
        "{accounting}"
    );
    assert!(!accounting.contains("partial"));
    // One TSV line for each captured symbol, after the column header.
    let copied = view(rig).invoke_capture_text();
    let symbols = copied
        .lines()
        .skip_while(|line| !line.starts_with("Ordinal\t"))
        .skip(1)
        .take_while(|line| !line.is_empty())
        .count();
    assert_eq!(symbols, count);
    evidence_report(rig, scratch, count).unwrap_or_else(|error| unreachable!("{error}"));
}

/// c06-evidence-report. Keep the selected capture while measuring
/// two copies of the lossless fixture and reading one native Y sample.
fn evidence_report(
    rig: &mut Rig,
    scratch: &Scratch,
    count: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, time::Instant};
    use studio_app::{
        compare,
        investigation::{Input as Note, offline},
        metrics, preview,
    };
    use studio_domain::compare::Side;

    for (side, name) in [(Side::A, "identity-a.ivf"), (Side::B, "identity-b.ivf")] {
        let path = scratch.0.join(name);
        fs::write(&path, LOSSLESS)?;
        rig.session
            .compare_input(compare::Input::Pick(side), Instant::now());
        rig.session
            .compare_picked_for(rig.session.compare_dialog_generation(), Some(path));
    }
    rig.settle("the identity comparison", |s| {
        matches!(s.compare().status(), compare::Status::Ready(_))
    });
    rig.session.metrics_input(metrics::Input::Measure);
    rig.settle("lossless identity scores", |s| s.metrics().can_export());
    rig.session.preview_input(preview::Input::ReadSample {
        x: Some(0),
        y: Some(0),
    });
    rig.settle("the native sample", |s| {
        !s.preview().view().viewer.sample_copy.is_empty()
    });
    let sample = rig.session.preview().view().viewer.sample_copy;
    let note = "<script>alert(1) </script>\n/private/My Videos/clip.ivf";
    rig.session
        .investigation_input(Note::Notes(note.into()), Instant::now());
    let report = rig.session.offline_report()?;
    let path = scratch.0.join("c06-evidence-report.html");
    report.save(&path, None)?;
    let html = fs::read_to_string(&path)?;
    for expected in [
        "&lt;script&gt;alert(1) [path]",
        "PSNR: infinite, the samples are identical.",
        "Native 10-bit sample.",
        "obu-header/global-xlayer-required",
        "File byte 1. Stream byte 1.",
        "1. delimiter layer 5.obu, byte",
        &format!("Y (0, 0) = {sample}"),
        &format!("{count} captured symbols in this scope."),
        "Tile payload bytes",
        "CDF Q15 cutoffs after",
        "Tile cursor bits before",
        "Implementation registers are unavailable",
        "Literal span",
        "Estimated bits",
        "default-src 'none'",
    ] {
        assert!(html.contains(expected), "Missing {expected} in {html}");
    }
    for forbidden in ["<script", "<img", "/private", "My Videos", "href=", "src="] {
        assert!(!html.contains(forbidden));
    }
    assert!(report.save(&path, None).is_err());
    assert_eq!(fs::read_to_string(&path)?, html);
    let illustrated = scratch.0.join("c06-evidence-report-crop.html");
    report.save_with_crop(&illustrated, None)?;
    let crop = fs::read_to_string(&illustrated)?;
    assert!(crop.contains("Rendered RGB8 crop") && crop.contains("32 × 32 px at (0, 0)"));
    assert!(
        crop.contains("Native 10-bit sample.") && crop.contains("captured symbols in this scope.")
    );
    assert!(!crop.contains("<script") && !crop.contains("/private"));
    let imported = offline::load(&path)?;
    let codec = rig.session.investigation_snapshot().codec_revision;
    let digest = rig
        .session
        .analysis()
        .shown()
        .and_then(studio_app::analysis::Document::digest);
    let doc = rig.session.analysis().shown().ok_or("missing source")?;
    let sample = imported.verified_sample(doc, rig.session.preview(), codec.as_deref());
    assert_eq!(
        sample.map(|s| (s.output, s.point.x, s.point.y)),
        Some((0, 0, 0))
    );
    assert!(imported.for_source(None, codec.as_deref()).is_err());
    assert!(imported.for_source(digest, Some("another codec")).is_err());
    assert_eq!(imported.notes, "<script>alert(1) [path]\n[path]");
    rig.session.preview_input(preview::Input::ReadSample {
        x: Some(64),
        y: Some(0),
    });
    let doc = rig.session.analysis().shown().ok_or("missing source")?;
    assert!(
        imported
            .verified_sample(doc, rig.session.preview(), codec.as_deref())
            .is_none()
    );
    rig.session
        .investigation_input(Note::Remove(0), Instant::now());
    rig.session
        .investigation_input(Note::Notes(String::new()), Instant::now());
    rig.session
        .compare_input(compare::Input::Close, Instant::now());
    Ok(())
}

/// Arrow, Page and Home/End keys on the focused list move the selection, and
/// the list scrolls to it.
fn scroll_with_keys(rig: &mut Rig, clipboard: &RefCell<String>) {
    let count = view(rig).get_rows().row_count();
    // Copy Capture copies every line of every symbol.
    let capture = view(rig).invoke_capture_text();
    assert!(capture.lines().count() > count);
    assert!((0..96).any(|_| {
        rig.press(Key::Tab);
        super::accessibility::focused(&rig.window, "Copy Capture")
    }));
    clipboard.borrow_mut().clear();
    rig.press(Key::Return);
    assert!(
        *clipboard.borrow() == capture.as_str(),
        "the copied capture"
    );
    // The focus scrolls the pane to the list.
    copy_with_keyboard(rig, clipboard);
    assert_selected(rig, 0);
    rig.press(Key::PageDown);
    rig.idle("the next page of symbols");
    let page = usize::try_from(view(rig).get_selected()).unwrap_or_default();
    assert!(page >= 5 && count > 3 * page, "{page} rows of {count}");
    for (key, expected) in [
        (Key::Home, 0),
        (Key::UpArrow, 0),
        (Key::DownArrow, 1),
        (Key::PageDown, 1 + page),
        (Key::PageDown, 1 + 2 * page),
        (Key::PageUp, 1 + page),
        (Key::UpArrow, page),
        (Key::End, count - 1),
        (Key::DownArrow, count - 1),
        (Key::PageDown, count - 1),
        (Key::PageUp, count - 1 - page),
    ] {
        rig.press(key);
        rig.idle("the moved symbol selection");
        assert_selected(rig, expected);
    }
    // A filter goes back to the first row, and its removal lists all symbols.
    let last = view(rig).get_rows().row_data(count - 1);
    let operation = last.map_or_default(|row| row.operation);
    let listed = view(rig)
        .get_rows()
        .iter()
        .filter(|row| row.operation == operation)
        .count();
    assert!((2..count).contains(&listed), "{listed} {operation}");
    view(rig).invoke_search(operation);
    rig.idle("the found symbols");
    assert_eq!(view(rig).get_rows().row_count(), listed);
    assert_eq!(
        view(rig).get_matches(),
        format!("{listed} symbols match the filters.")
    );
    assert_selected(rig, 0);
    view(rig).invoke_search(SharedString::new());
    rig.idle("all symbols");
    assert!(view(rig).get_matches().is_empty());
    assert_eq!(view(rig).get_rows().row_count(), count);
    copy_with_keyboard(rig, clipboard);
    // A click on the first row, with the rows after it below the pane,
    // focuses the table and does not scroll the pane (#222). Its keys work.
    super::click_cut_in_pane(rig, false, -14, (60, 12), Key::UpArrow);
    assert_eq!(
        rig.inputs.take(),
        [
            Input::Entropy(EntropyInput::Pick(0)),
            Input::Entropy(EntropyInput::Move(-1))
        ]
    );
    assert_selected(rig, 0);
}

/// The list shows the selected row whole, marks only that row, and the detail
/// describes that symbol.
fn assert_selected(rig: &mut Rig, index: usize) {
    rig.animate();
    assert_eq!(usize::try_from(view(rig).get_selected()).ok(), Some(index));
    let row = view(rig)
        .get_rows()
        .row_data(index)
        .unwrap_or_else(|| unreachable!("symbol {index}"));
    let detail = view(rig).get_detail();
    assert!(
        detail.contains(&format!(" symbol {}. ", row.ordinal)),
        "{detail}"
    );

    let inner = WindowInner::from_pub(rig.window.window());
    let root = ItemRc::new_root(inner.component());
    let find = |label: &str| {
        super::accessibility::find_accessible_item(&root, &|_, name| name == label)
            .unwrap_or_else(|| unreachable!("{label} is not in view"))
    };
    let span = |item: &ItemRc| {
        let top = item.map_to_window(item.geometry().origin).y;
        (top, top + item.geometry().height())
    };
    let list = find("Captured entropy symbols");
    let item = find(&row.accessible);
    let ((above, below), (top, bottom)) = (span(&list), span(&item));
    assert!(
        above <= top && bottom <= below,
        "{top}..{bottom} in {above}..{below}"
    );
    let selected = |item: &ItemRc| {
        item.accessible_string_property(AccessibleStringProperty::ItemSelected)
            .is_some_and(|value| value == "true")
    };
    assert!(selected(&item));
    let other = super::accessibility::find_accessible_item(&list, &|other, name| {
        row.accessible != name && selected(other)
    });
    assert!(other.is_none(), "two selected rows");
}

/// Stop shows a stopping state at once, then a stopped result, and the
/// inspector reads again.
fn stop_and_read_again(rig: &mut Rig) {
    // The engine can finish a small capture before the cancel reaches it. That
    // outcome is correct, so repeat the race until one capture stops: about
    // one try in ten finishes first.
    let stopped = (0..8).any(|_| read_and_stop(rig));
    assert!(stopped, "no capture stopped in eight tries");

    view(rig).invoke_read();
    rig.idle("the entropy capture after a stop");
    assert!(view(rig).get_status().ends_with(WHOLE));
    assert!(view(rig).get_rows().row_count() > 0);
    assert_selected(rig, 0);
}

/// Sends Read and Stop in one turn and returns whether the capture stopped.
fn read_and_stop(rig: &mut Rig) -> bool {
    assert!(!view(rig).get_busy(), "Stop is shown only during a capture");
    view(rig).invoke_read();
    view(rig).invoke_stop();
    // Hand both inputs to the session, but no engine reply yet.
    let inputs: Vec<Input> = rig.inputs.borrow_mut().drain(..).collect();
    for input in inputs {
        rig.session.analysis_input(input);
    }
    studio_app::render_analysis(&rig.window, rig.session.analysis());
    assert!(view(rig).get_busy(), "Stop is shown during a capture");
    assert!(view(rig).get_stopping(), "Stop is disabled while stopping");
    assert!(!view(rig).get_can_read());
    assert_eq!(view(rig).get_rows().row_count(), 0);
    assert_eq!(view(rig).get_status(), "Stopping entropy capture…");

    rig.idle("the stopped entropy capture");
    assert!(!view(rig).get_busy());
    assert!(!view(rig).get_stopping());
    assert!(view(rig).get_can_read());
    let status = view(rig).get_status();
    let stopped = status == "Entropy capture stopped." || status.starts_with("Capture stopped. ");
    assert!(stopped || status.ends_with(WHOLE), "{status}");
    stopped
}

/// The list and the details support Copy. Page keys must go to the list.
fn copy_with_keyboard(rig: &mut Rig, clipboard: &RefCell<String>) {
    let expected = view(rig).get_copied_symbol();
    assert!(expected.contains("CDF Q15 cutoffs"));
    assert!(expected.contains("Source SHA-256"));
    assert!((0..96).any(|_| {
        rig.press(Key::Tab);
        super::accessibility::focused(&rig.window, "Captured entropy symbols")
    }));
    // The smooth scroll of an earlier focus can end after the last focus.
    rig.animate();
    rig.press(Key::Backtab);
    rig.animate();
    rig.press(Key::Tab);
    rig.animate();
    clipboard.borrow_mut().clear();
    rig.chord(Key::Control, "c");
    assert_eq!(clipboard.borrow().as_str(), expected.as_str());
}

fn view(rig: &Rig) -> EntropyView<'_> {
    rig.window.global::<EntropyView>()
}
