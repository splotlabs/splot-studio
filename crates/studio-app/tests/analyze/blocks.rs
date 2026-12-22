// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fs;

use slint::platform::Key;
use slint::private_unstable_api::re_exports::WindowInner;
use slint::{ComponentHandle, Model};
use studio_app::Blocks;
use studio_app::analysis::Input;

use super::{Rig, Scratch, accessibility, activate_analyze_key};

const MULTI_TILE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-2tile-zone1-edge-128x64-q192.ivf"
);
const PADDED: &[u8] = include_bytes!(
    "../../../studio-engine/tests/preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"
);

const DENSE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
);

/// The list scrolls through every record of a frame, and the keys reach the
/// last one.
pub(super) fn scroll(rig: &mut Rig, scratch: &Scratch) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("dense blocks.ivf");
    fs::write(&path, DENSE).unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the dense source");
    // The frame follows its temporal delimiter and sequence header.
    rig.session.analysis_input(Input::GoTo("74".into()));
    rig.global().invoke_evidence_view(5);
    rig.idle("the records of the dense frame");

    let rows = rig.window.global::<Blocks>().get_rows();
    assert!(rows.row_count() > 128, "{}", rows.row_count());
    let shown = |rig: &Rig, index: usize| {
        let row = rows
            .row_data(index)
            .unwrap_or_else(|| unreachable!("record {index}"));
        let label = format!(
            "{}. {}. {}. {}",
            row.title, row.prediction, row.quantizer, row.identity
        );
        let root = slint::private_unstable_api::re_exports::ItemRc::new_root(
            WindowInner::from_pub(rig.window.window()).component(),
        );
        accessibility::find_accessible_item(&root, &|_, text| text == label).is_some()
    };
    let last = rows.row_count() - 1;
    rig.animate();
    assert!(shown(rig, 0) && !shown(rig, last));
    let reached = (0..50).any(|_| {
        rig.press(Key::Tab);
        accessibility::focused(&rig.window, "Blocks of the picture")
    });
    assert!(reached, "Tab does not reach the block list");
    rig.press(Key::End);
    rig.animate();
    assert!(shown(rig, last) && !shown(rig, 0));
    rig.press(Key::Home);
    rig.animate();
    assert!(shown(rig, 0) && !shown(rig, last));
}

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch) {
    for (name, bytes, offset, quantizer) in [
        ("8-bit tiles.ivf", MULTI_TILE, "60", "Q 192"),
        ("10-bit padded.ivf", PADDED, "62", "Q 168"),
    ] {
        while rig.session.analysis().shown().is_some() {
            rig.session.analysis_input(Input::Close);
        }
        let path = scratch.0.join(name);
        fs::write(&path, bytes).unwrap_or_else(|error| unreachable!("{error}"));
        rig.session.analysis_input(Input::Open(vec![path]));
        rig.idle("the block evidence source");
        rig.session.analysis_input(Input::GoTo(offset.into()));
        rig.global().invoke_evidence_view(5);
        rig.idle("the selected coded frame");

        // The tab reads the blocks when it is shown.
        assert!(!rig.window.global::<Blocks>().get_can_inspect());
        let view = rig.window.global::<Blocks>();
        assert!(
            view.get_context()
                .contains(&format!("Coded byte {offset}."))
        );
        assert!(
            view.get_rows()
                .iter()
                .any(|row| row.quantizer.starts_with(quantizer))
        );
    }

    // This small decode can finish before the stop reaches it. The unit test
    // of a stopped block read has the exact order.
    if read_and_stop(rig) {
        activate_analyze_key(rig, &Input::InspectBlocks);
        rig.idle("the blocks read again");
    }
    assert!(rig.window.global::<Blocks>().get_rows().row_count() > 0);
}

/// Sends Read and Stop in one turn and returns whether the decode stopped.
fn read_and_stop(rig: &mut Rig) -> bool {
    rig.session.analysis_input(Input::InspectBlocks);
    studio_app::render_analysis(&rig.window, rig.session.analysis());
    assert!(rig.window.global::<Blocks>().get_busy());
    rig.window.global::<Blocks>().invoke_cancel();
    assert!(
        rig.inputs
            .borrow_mut()
            .drain(..)
            .any(|input| input == Input::StopBlocks)
    );
    rig.session.analysis_input(Input::StopBlocks);
    studio_app::render_analysis(&rig.window, rig.session.analysis());
    assert!(rig.window.global::<Blocks>().get_stopping());
    rig.idle("the stopped decode");
    assert!(!rig.window.global::<Blocks>().get_busy());
    rig.window.global::<Blocks>().get_can_inspect()
}
