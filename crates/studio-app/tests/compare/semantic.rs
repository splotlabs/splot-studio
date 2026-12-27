// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c07-header-diff and c07-block-diff in the compiled Compare workspace.

#[path = "../../../../tests/fixtures/c01-reference-layout/reset.rs"]
mod reset;

use super::*;
use studio_app::{Semantic, SemanticAction as Action, SemanticView, investigation};
use studio_domain::compare::Position;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn pick(rig: &mut Rig, a: PathBuf, b: PathBuf) {
    rig.global().invoke_close();
    rig.settle("closed pair", ANSWER_TIMEOUT, |s| !s.comparing());
    rig.picks.extend([a, b]);
    rig.global().invoke_pick(0);
    rig.global().invoke_pick(1);
    rig.compared("semantic inputs");
    assert_eq!(rig.global().get_state(), CompareState::Ready);
}

fn inspect(rig: &mut Rig, action: Action) -> SemanticView {
    rig.window.global::<Semantic>().invoke_request(action);
    rig.settle("semantic evidence", ANSWER_TIMEOUT, |s| {
        s.semantic_worker().is_none()
    });
    rig.window.global::<Semantic>().get_view()
}

fn back(rig: &mut Rig, position: Position) {
    studio_app::render_first_difference(&rig.window, &rig.session);
    assert!(
        rig.window
            .global::<studio_app::FirstDifference>()
            .get_return_available()
    );
    let _ = rig.session.return_to_mismatch_comparison(Instant::now());
    rig.settle("Back to Compare", ANSWER_TIMEOUT, |s| {
        s.state().workspace() == Workspace::Compare
    });
    assert_eq!(rig.session.compare_position(), Some(position));
    assert!(!rig.session.comparing());
}

fn headers(rig: &mut Rig, scratch: &Scratch, depth: u8, shift: u64) -> Result {
    let dir = scratch.media(&format!("headers-{depth}"));
    fs::create_dir(&dir)?;
    let (a, b) = reset::reset_pair(&dir, depth)?;
    pick(rig, a, b);
    let position = Position {
        a: Some(1),
        b: Some(0),
    };
    let _ = rig.session.seek_comparison(position);
    rig.pictured("verified reset output", &[]);
    let mut view = inspect(rig, Action::Sequence);
    assert!(view.context.contains("Exact timestamps"), "{}", view.notice);
    for _ in 0..256 {
        if view.title.contains("obu_type") || !view.next {
            break;
        }
        view = inspect(rig, Action::Next);
    }
    assert!(
        view.title.contains("Moved") && view.title.contains("obu_type"),
        "{}",
        view.title
    );
    for (action, byte) in [(Action::SyntaxA, 47 + shift), (Action::SyntaxB, 47)] {
        assert!(view.detail.contains(&format!("file bit {}", 8 * byte + 1)));
        inspect(rig, action);
        rig.settle("verified syntax", ANSWER_TIMEOUT, |s| {
            !s.analysis().waiting()
                && s.analysis()
                    .shown()
                    .is_some_and(|doc| doc.bytes().cursor == byte && doc.tab() == 1)
        });
        back(rig, position);
        let _ = rig
            .session
            .analysis_input(studio_app::analysis::Input::Close);
    }
    if depth == 8 {
        previous_page(rig, scratch)?;
    }
    let unmatched = Position {
        a: Some(0),
        b: None,
    };
    let _ = rig.session.seek_comparison(unmatched);
    let view = inspect(rig, Action::Coded);
    assert!(view.title.contains("Unmatched"));
    assert!(view.has_a && !view.has_b);
    Ok(())
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../studio-engine/tests/inspect/fixtures")
        .join(name)
}

fn stream(scratch: &Scratch, name: &str) -> Result<PathBuf> {
    let file = scratch.media(name);
    fs::copy(fixture(name), &file)?;
    Ok(file)
}

const LOSSLESS: &str = "syn-lossless-sdp-nondc-chroma-v-intra-64x64-10bit.ivf";

fn block_handoff(rig: &mut Rig, scratch: &Scratch, name: &str, byte: u64) -> Result {
    let whole = stream(scratch, name)?;
    // The previous pair can still hold its changed B stream open on Windows.
    let split = scratch.media(&format!("split-{byte}.ivf"));
    fs::copy(fixture("syn-hrect-intra-64x64-q120.ivf"), &split)?;
    pick(rig, whole, split.clone());
    rig.global().invoke_edit_offset(0);
    rig.pictured("block comparison", &[]);
    let pos = Position {
        a: Some(0),
        b: Some(0),
    };
    assert_eq!(rig.session.compare_position(), Some(pos));
    let view = inspect(rig, Action::Blocks);
    assert!(
        view.title.contains("(0, 0) 64×32"),
        "{} {}",
        view.notice,
        view.title
    );
    assert!(view.detail.contains("64×64") && view.detail.contains("Q 120"));
    let next = inspect(rig, Action::Next);
    assert!(next.title.contains("(0, 32) 64×32"));
    assert!(next.detail.contains("Geometry Changed"));
    assert!(next.detail.contains("overlaps 2 B records"));
    assert!(
        next.detail
            .contains(&format!("A · Output 1 · OBU byte {byte}"))
    );
    assert!(next.detail.contains("B · Output 1 · OBU byte 60"));
    inspect(rig, Action::Locate);
    rig.settle("selected region", ANSWER_TIMEOUT, |s| {
        !pictures::view(s.compare_pictures()).sample_copy.is_empty()
    });
    let selected = pictures::view(rig.session.compare_pictures());
    assert_eq!(selected.sample_lines[0], "Y luma (0, 32)");
    let overlay = rig.window.global::<Semantic>().get_view();
    for (actual, expected) in [
        (overlay.region_x, 0.0),
        (overlay.region_y, 0.5),
        (overlay.region_width, 1.0),
        (overlay.region_height, 0.5),
    ] {
        assert!(
            (actual - expected).abs() < f32::EPSILON,
            "{actual} != {expected}"
        );
    }
    if byte == 83 && std::env::var_os("SPLOT_STUDIO_TEST_SNAPSHOTS").is_some() {
        rig.area().set_focus_viewer(true);
        rig.snapshot(slint::language::ColorScheme::Dark, 2.0, "region.ppm");
        rig.area().set_focus_viewer(false);
    }
    for (side, action) in [(Side::A, Action::PictureA), (Side::B, Action::PictureB)] {
        let expected = rig
            .session()
            .facts(side)
            .digest
            .clone()
            .ok_or("Missing source")?;
        inspect(rig, action);
        rig.settle("verified output", ANSWER_TIMEOUT, |s| {
            s.analysis().shown().is_some_and(|d| {
                d.timeline().selection().and_then(|at| at.output_ordinal) == Some(0)
            })
        });
        let opened = rig.session.analysis().shown().ok_or("Missing document")?;
        assert_eq!(opened.digest(), Some(&expected));
        rig.session
            .preview_input(studio_app::preview::Input::Resized {
                stage: studio_domain::preview::PictureBox::clamped(256, 128),
                thumb: studio_domain::preview::PictureBox::clamped(64, 36),
            });
        rig.settle("semantic sample", ANSWER_TIMEOUT, |s| {
            s.preview().view().viewer.reading.is_some()
        });
        for input in [
            studio_app::analysis::StageInput::ExplainSample,
            studio_app::analysis::StageInput::Step(2),
            studio_app::analysis::StageInput::Calculation(true),
        ] {
            rig.session
                .analysis_input(studio_app::analysis::Input::Stage(input));
        }
        rig.settle("semantic sample operations", ANSWER_TIMEOUT, |s| {
            !s.analysis().waiting()
        });
        let report = rig.session.offline_report()?;
        let coded = if side == Side::A { byte } else { 60 };
        assert!(
            report
                .text()
                .contains(&format!("reconstruction/{coded}/Y/0/32/")),
            "{}",
            report.text()
        );
        back(rig, pos);
        let _ = rig
            .session
            .analysis_input(studio_app::analysis::Input::Close);
    }
    verify_handoff(rig, scratch, &next, &split, byte)
}

fn verify_handoff(
    rig: &mut Rig,
    scratch: &Scratch,
    next: &SemanticView,
    split: &Path,
    byte: u64,
) -> Result {
    let report = rig.session.offline_report()?;
    assert!(report.text().contains(next.title.as_str()));
    for side in [Side::A, Side::B] {
        assert!(
            report.text().contains(
                &rig.session()
                    .facts(side)
                    .digest
                    .as_ref()
                    .ok_or("Missing digest")?
                    .sha256
            )
        );
    }
    let html = scratch.media(&format!("semantic-{byte}.html"));
    report.save(&html, None)?;
    let source = rig.session().a.digest.as_ref();
    let opened = investigation::offline::load(&html)?;
    assert_eq!(
        opened
            .for_source(source, Some(&rig.session().codec_revision))?
            .offset,
        Some(byte)
    );
    let text = fs::read_to_string(html)?;
    assert!(
        text.contains("Geometry Changed")
            && !text.contains(&scratch.0.to_string_lossy().to_string())
    );
    let file = scratch.media(&format!("semantic-{byte}.json"));
    investigation::save(&file, rig.session.investigation_snapshot(), None)?;
    let mut saved = investigation::load(&file)?;
    let selection = saved.semantic.ok_or("Missing saved region")?;
    saved.view.workspace = Workspace::Analyze;
    let _ = rig.session.investigation_opened(saved, Instant::now());
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    let pending = rig.session.investigation_snapshot();
    assert_eq!(pending.semantic, Some(selection));
    assert!(
        !rig.session
            .investigation_report()
            .contains("Selected AV2 evidence")
    );
    let copy = scratch.media(&format!("pending-{byte}.json"));
    investigation::save(&copy, pending, None)?;
    assert_eq!(investigation::load(&copy)?.semantic, Some(selection));
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.settle("replay saved region", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.semantic_worker().is_none()
    });
    let reopened = rig.window.global::<Semantic>().get_view();
    assert_eq!(reopened.title, next.title, "{}", reopened.notice);
    assert_eq!(reopened.detail, next.detail);
    assert_eq!(rig.window.global::<Semantic>().get_scope_index(), 3);
    rig.global().invoke_close();
    rig.settle("release media", ANSWER_TIMEOUT, |s| !s.comparing_pictures());
    // Change the IVF timestamp. The stream remains valid and has the same length.
    let mut after = fs::read(split)?;
    after[36] ^= 1;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while let Err(error) = fs::write(split, &after) {
        if Instant::now() >= deadline {
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = rig
        .session
        .investigation_opened(investigation::load(&file)?, Instant::now());
    rig.settle("changed source", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.semantic_worker().is_none()
    });
    assert_eq!(rig.global().get_state(), CompareState::Ready);
    assert!(
        rig.session
            .compare()
            .notice()
            .is_some_and(|s| s.contains("changed"))
    );
    assert!(rig.window.global::<Semantic>().get_view().title.is_empty());
    assert!(
        !rig.session
            .investigation_report()
            .contains("Selected AV2 evidence")
    );
    Ok(())
}

pub(super) fn exercise(rig: &mut Rig, scratch: &Scratch) -> Result {
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    headers(rig, scratch, 8, 218)?;
    headers(rig, scratch, 10, 441)?;
    block_handoff(rig, scratch, "syn-output-ci-2frame-64x64.ivf", 83)?;
    block_handoff(rig, scratch, LOSSLESS, 60)?;
    let tiled = stream(scratch, "syn-2tile-zone1-edge-128x64-q192.ivf")?;
    pick(rig, tiled.clone(), tiled);
    rig.global().invoke_edit_offset(0);
    rig.pictured("second tile", &[PictureInput::Sample(Some(64), Some(0))]);
    let transform = inspect(rig, Action::TransformPoint);
    assert!(transform.cells, "{} {}", transform.notice, transform.detail);
    assert!(transform.detail.contains("Tile 1"));
    let cells = inspect(rig, Action::Cells);
    assert!(cells.detail.contains("0 changed cells in the 32×32 grid"));
    assert!(!cells.cells);
    let path = stream(scratch, "syn-gdf-xtile-lr-512x256-q190.ivf")?;
    pick(rig, path.clone(), path);
    rig.global().invoke_edit_offset(0);
    rig.pictured("dense frame", &[]);
    delayed_reply(rig)?;
    rig.settle("dense retry", ANSWER_TIMEOUT, |s| {
        s.semantic_worker().is_none()
    });
    let dense = rig.window.global::<Semantic>().get_view();
    assert!(dense.detail.contains("Complete capture"));
    assert!(dense.title.contains("(0, 0) 16×32"));
    #[cfg(unix)]
    retarget(rig, scratch)?;
    let lossless = scratch.media(LOSSLESS);
    pick(rig, lossless.clone(), lossless);
    rig.global().invoke_edit_offset(0);
    rig.pictured("last sample", &[PictureInput::Sample(Some(63), Some(63))]);
    let corner = inspect(rig, Action::Blocks);
    assert!(corner.context.contains("63, 63) 1×1"), "{}", corner.context);
    assert!(!rig.window.global::<Semantic>().get_single());
    rig.pictured("lossless pair", &[PictureInput::Sample(Some(0), Some(0))]);
    let view = inspect(rig, Action::Transforms);
    assert!(
        view.detail.contains("Complete capture") && view.title.contains("1 of 256"),
        "{} {} {}",
        view.title,
        view.notice,
        view.detail
    );
    assert!((0..120).any(|_| {
        rig.press(Key::Tab);
        focused_label(rig).as_deref() == Some("Inspect")
    }));
    rig.snapshot_at_width(
        slint::language::ColorScheme::Light,
        1.0,
        740.0,
        "semantic-light.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Dark,
        2.0,
        740.0,
        "semantic-dark.ppm",
    );
    Ok(())
}

fn delayed_reply(rig: &mut Rig) -> Result {
    rig.window
        .global::<Semantic>()
        .invoke_request(Action::Blocks);
    let input = rig.inputs.borrow_mut().pop().ok_or("Missing action")?;
    let _ = rig.session.compare_input(input, Instant::now());
    let old = rig.session.semantic_worker().ok_or("Missing worker")?;
    let (route, reply) = loop {
        let (route, delivery) = rig.rx.recv_timeout(ANSWER_TIMEOUT)?;
        if matches!(route, Route::Semantic(generation) if generation == old)
            && matches!(&delivery, Delivery::Event(event)
                if event.request_id == 7 && matches!(event.body, Event::AnalysisBlocksReady { .. }))
        {
            break (route, delivery);
        }
        rig.session.deliver(route, delivery, Instant::now());
        assert_eq!(rig.session.semantic_worker(), Some(old));
    };
    let start = Instant::now();
    rig.window.global::<Semantic>().invoke_request(Action::Stop);
    let stop = rig.inputs.borrow_mut().pop().ok_or("Missing stop")?;
    let _ = rig.session.compare_input(stop, Instant::now());
    assert_eq!(rig.session.semantic_worker(), None);
    eprintln!("Dense cancellation took {:?}", start.elapsed());
    rig.window
        .global::<Semantic>()
        .invoke_request(Action::Blocks);
    let input = rig.inputs.borrow_mut().pop().ok_or("Missing retry")?;
    let _ = rig.session.compare_input(input, Instant::now());
    let new = rig.session.semantic_worker().ok_or("Missing new worker")?;
    assert_ne!(old, new);
    let pending = rig.session.investigation_snapshot().semantic;
    let _ = rig.session.deliver(route, reply, Instant::now());
    assert_eq!(rig.session.semantic_worker(), Some(new));
    assert_eq!(rig.session.investigation_snapshot().semantic, pending);
    assert!(
        !rig.session
            .investigation_report()
            .contains("Selected AV2 evidence")
    );
    Ok(())
}

#[cfg(unix)]
fn retarget(rig: &mut Rig, scratch: &Scratch) -> Result {
    use std::os::unix::fs::symlink;
    let original = scratch.media(LOSSLESS);
    let alias = scratch.media("alias.ivf");
    symlink(&original, &alias)?;
    pick(rig, alias.clone(), original);
    rig.global().invoke_edit_offset(0);
    rig.pictured("alias", &[]);
    let position = rig.session.compare_position().ok_or("Missing position")?;
    let view = inspect(rig, Action::Coded);
    assert!(view.has_a);
    inspect(rig, Action::SyntaxA);
    rig.settle("alias syntax", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting() && s.analysis().shown().is_some_and(|doc| doc.tab() == 1)
    });
    let held = rig.session.analysis().shown().ok_or("Missing source")?;
    let old = held.id();
    let previous = held.restore().ok_or("Missing view")?;
    back(rig, position);
    fs::remove_file(&alias)?;
    symlink(scratch.media("syn-output-ci-2frame-64x64.ivf"), &alias)?;
    inspect(rig, Action::SyntaxA);
    rig.settle("retargeted source", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    let doc = rig.session.analysis().shown().ok_or("Missing source")?;
    assert_ne!(doc.id(), old);
    assert!(doc.source_changed(), "{:?}", doc.phase());
    assert!(doc.digest().is_none());
    assert_eq!(doc.restore(), Some(previous));
    assert!(rig.session.investigation_snapshot().semantic.is_none());
    back(rig, position);
    let _ = rig
        .session
        .analysis_input(studio_app::analysis::Input::Close);
    Ok(())
}

// A saved header window can start at any field. Jump across its left edge
// without asking for fresh documents and identity scans.
fn previous_page(rig: &mut Rig, scratch: &Scratch) -> Result {
    let path = scratch.media("window.json");
    investigation::save(&path, rig.session.investigation_snapshot(), None)?;
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    json["semantic"]["first"] = 1.into();
    json["semantic"]["row"] = 0.into();
    fs::write(&path, serde_json::to_vec(&json)?)?;
    let _ = rig
        .session
        .investigation_opened(investigation::load(&path)?, Instant::now());
    rig.settle("saved header window", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.semantic_worker().is_none()
    });
    let panel = rig.window.global::<Semantic>();
    assert!(panel.get_view().title.starts_with("2 of "));
    panel.invoke_request(Action::Previous);
    let input = rig
        .inputs
        .borrow_mut()
        .pop()
        .ok_or("Missing page request")?;
    let _ = rig.session.compare_input(input, Instant::now());
    let generation = rig.session.semantic_worker().ok_or("Missing page worker")?;
    loop {
        let (route, delivery) = rig.rx.recv_timeout(ANSWER_TIMEOUT)?;
        let current = matches!(route, Route::Semantic(id) if id == generation);
        if current {
            assert!(matches!(&delivery, Delivery::Event(event)
                if event.request_id == 6 && matches!(event.body, Event::HeadersCompared { .. })));
        }
        rig.session.deliver(route, delivery, Instant::now());
        if current {
            break;
        }
    }
    assert!(rig.session.investigation_report().contains("1 of "));
    assert!(rig.session.semantic_worker().is_none());
    Ok(())
}
