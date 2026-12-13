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

fn stream(scratch: &Scratch, name: &str) -> Result<PathBuf> {
    let file = scratch.media(name);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../studio-engine/tests/inspect/fixtures")
        .join(name);
    fs::copy(path, &file)?;
    Ok(file)
}

fn block_handoff(rig: &mut Rig, scratch: &Scratch) -> Result {
    let whole = stream(scratch, "syn-output-ci-2frame-64x64.ivf")?;
    let split = stream(scratch, "syn-hrect-intra-64x64-q120.ivf")?;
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
    assert!(next.detail.contains("OBU byte 83") && next.detail.contains("OBU byte 60"));
    inspect(rig, Action::Locate);
    rig.pictured("selected region", &[]);
    for action in [Action::PictureA, Action::PictureB] {
        inspect(rig, action);
        rig.settle("verified output", ANSWER_TIMEOUT, |s| {
            s.analysis().shown().is_some_and(|d| {
                d.timeline().selection().and_then(|at| at.output_ordinal) == Some(0)
            })
        });
        back(rig, pos);
        let _ = rig
            .session
            .analysis_input(studio_app::analysis::Input::Close);
    }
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
    let html = scratch.media("semantic.html");
    report.save(&html, None)?;
    let source = rig.session().a.digest.as_ref();
    let opened = investigation::offline::load(&html)?;
    assert_eq!(
        opened
            .for_source(source, Some(&rig.session().codec_revision))?
            .offset,
        Some(83)
    );
    let text = fs::read_to_string(html)?;
    assert!(
        text.contains("Geometry Changed")
            && !text.contains(&scratch.0.to_string_lossy().to_string())
    );
    let file = scratch.media("semantic.json");
    investigation::save(&file, rig.session.investigation_snapshot(), None)?;
    let saved = investigation::load(&file)?;
    assert!(saved.semantic.is_some());
    let _ = rig.session.investigation_opened(saved, Instant::now());
    rig.settle("replay saved region", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.semantic_worker().is_none()
    });
    let reopened = rig.window.global::<Semantic>().get_view();
    assert_eq!(reopened.title, next.title, "{}", reopened.notice);
    assert_eq!(reopened.detail, next.detail);
    assert_eq!(rig.window.global::<Semantic>().get_scope_index(), 3);
    rig.global().invoke_close();
    rig.settle("release media", ANSWER_TIMEOUT, |s| !s.comparing_pictures());
    fs::write(split, [1, 8])?;
    let _ = rig
        .session
        .investigation_opened(investigation::load(&file)?, Instant::now());
    rig.settle("changed source", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.semantic_worker().is_none()
    });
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
    block_handoff(rig, scratch)?;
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
    rig.window
        .global::<Semantic>()
        .invoke_request(Action::Blocks);
    let input = rig.inputs.borrow_mut().pop().ok_or("Missing action")?;
    let _ = rig.session.compare_input(input, Instant::now());
    let old = rig.session.semantic_worker().ok_or("Missing worker")?;
    let start = Instant::now();
    rig.window.global::<Semantic>().invoke_request(Action::Stop);
    let stop = rig.inputs.borrow_mut().pop().ok_or("Missing stop")?;
    let _ = rig.session.compare_input(stop, Instant::now());
    assert_eq!(rig.session.semantic_worker(), None);
    eprintln!("Dense cancellation took {:?}", start.elapsed());
    let _ = rig.session.deliver(
        Route::Semantic(old),
        Delivery::Event(studio_domain::protocol::Envelope::new(
            1,
            Event::CancelRequested,
        )),
        Instant::now(),
    );
    assert!(
        !rig.session
            .investigation_report()
            .contains("Selected AV2 evidence")
    );
    let dense = inspect(rig, Action::Blocks);
    assert!(dense.detail.contains("Complete capture"));
    assert!(dense.title.contains("(0, 0) 16×32"));
    let lossless = stream(
        scratch,
        "syn-lossless-sdp-nondc-chroma-v-intra-64x64-10bit.ivf",
    )?;
    pick(rig, lossless.clone(), lossless);
    rig.global().invoke_edit_offset(0);
    rig.pictured("lossless pair", &[]);
    let view = inspect(rig, Action::Transforms);
    assert!(
        view.detail.contains("Partial") && view.title.contains("Unknown"),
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
