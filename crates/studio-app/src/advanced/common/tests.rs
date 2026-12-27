// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::collections::BTreeMap;

use studio_domain::options::{OptionMember, OptionMode, UnsignedLimit};

use super::*;
use crate::state::INITIAL_SETTINGS;

fn number(max: u64) -> ValueShape {
    ValueShape::Unsigned {
        min: 1,
        max: UnsignedLimit::Fixed { value: max },
        unit: None,
    }
}

fn modes(modes: &[(&str, &[&str])]) -> ValueShape {
    let fields = |names: &[&str]| {
        names
            .iter()
            .map(|name| {
                let member = OptionMember {
                    shape: number(100_000),
                    help: String::new(),
                    applicability: String::new(),
                    read_only: None,
                };
                ((*name).into(), member)
            })
            .collect::<BTreeMap<_, _>>()
    };
    ValueShape::Modes {
        modes: modes
            .iter()
            .map(|(mode, names)| {
                let mode_shape = OptionMode {
                    help: String::new(),
                    fields: fields(names),
                };
                ((*mode).into(), mode_shape)
            })
            .collect(),
    }
}

fn catalog() -> Vec<OptionDescriptor> {
    let choice = |values: &[&str]| ValueShape::Choice {
        values: values.iter().map(ToString::to_string).collect(),
    };
    [
        (
            "rate_control",
            modes(&[
                ("constant_qp", &["qp"]),
                ("crf", &["crf"]),
                (
                    "capped_crf",
                    &["crf", "max_bitrate_kbps", "buffer_ms", "initial_ms"],
                ),
                ("vbr", &["bitrate_kbps"]),
                ("cbr", &["bitrate_kbps", "buffer_ms", "initial_ms"]),
            ]),
        ),
        ("cbr_padding", ValueShape::Bool),
        ("tune", choice(&["psnr", "ssim", "vq"])),
        ("keyint", number(9999)),
        (
            "resize_denominator",
            ValueShape::Optional {
                value: Box::new(number(16)),
            },
        ),
        (
            "tiles",
            modes(&[
                ("auto", &[]),
                ("uniform", &["cols_log2", "rows_log2"]),
                ("explicit", &["widths"]),
            ]),
        ),
        ("fast_decode", ValueShape::Bool),
    ]
    .into_iter()
    .map(|(key, shape)| OptionDescriptor {
        key: key.into(),
        group: "Encoder".into(),
        help: String::new(),
        shape,
        expert: true,
    })
    .collect()
}

fn request() -> OptionRequest {
    INITIAL_SETTINGS.into()
}

fn shown(request: &OptionRequest) -> Vec<(String, String)> {
    settings(&catalog(), request, &[])
        .into_iter()
        .map(|setting| (setting.field.label, setting.field.text))
        .collect()
}

fn change(request: &OptionRequest, key: &str, id: &str, text: &str) -> OptionRequest {
    edit(&catalog(), request, &[], key, id, text).unwrap_or_else(|error| unreachable!("{error}"))
}

#[test]
fn the_default_choice_removes_the_override() {
    let start = request();
    for (key, id, label, default, value) in [
        (
            "tune",
            VALUE,
            "SSIM",
            "PSNR",
            OptionValue::Choice("ssim".into()),
        ),
        ("fast_decode", VALUE, "On", "Off", OptionValue::Bool(true)),
        (
            "resize_denominator",
            VALUE,
            "50%",
            "Same as the source",
            OptionValue::Integer(16),
        ),
    ] {
        let changed = change(&start, key, id, label);
        assert_eq!(changed.values.get(key), Some(&value), "{key}");
        let row = settings(&catalog(), &changed, &[])
            .into_iter()
            .find(|setting| setting.option == key)
            .unwrap_or_else(|| unreachable!("{key}"));
        assert!(row.modified);
        assert_eq!(row.field.text, label);
        assert_eq!(change(&changed, key, id, default), start, "{key}");
    }
    assert!(edit(&catalog(), &start, &[], "tune", VALUE, "VMAF").is_err());
    assert!(edit(&catalog(), &start, &[], "keyint", VALUE, "0").is_err());
}

#[test]
fn a_bitrate_mode_starts_usable_and_shows_only_its_values() {
    let start = request();
    assert_eq!(
        shown(&start)[..2],
        [
            ("Rate control".into(), "Constant quality".into()),
            ("Optimize for".into(), "PSNR".into())
        ]
    );
    let vbr = change(&start, "rate_control", MODE, "Average bitrate");
    assert_eq!(shown(&vbr)[1], ("Bitrate".into(), "5000".into()));

    // The bitrate stays from mode to mode. Padding stays only in its own mode.
    let vbr = change(&vbr, "rate_control", "value/bitrate_kbps", "3000");
    let cbr = change(&vbr, "rate_control", MODE, "Constant bitrate");
    let cbr = change(&cbr, "cbr_padding", VALUE, "On");
    assert_eq!(
        shown(&cbr)[1..5],
        [
            ("Bitrate".into(), "3000".into()),
            ("Buffer".into(), "1000".into()),
            ("Buffer at the start".into(), "500".into()),
            ("Fill to the bitrate".into(), "On".into()),
        ]
    );
    let capped = change(&cbr, "rate_control", MODE, "Quality with a limit");
    assert!(!capped.values.contains_key("cbr_padding"));
    assert_eq!(
        shown(&capped)[1..3],
        [
            ("Rate factor".into(), start.base.crf.get().to_string()),
            ("Maximum bitrate".into(), "3000".into()),
        ]
    );
    // The smallest quantizer would select lossless coding.
    let fixed = change(&capped, "rate_control", MODE, "Fixed quantizer");
    assert_eq!(shown(&fixed)[1], ("Quantizer".into(), "128".into()));
    assert_eq!(
        change(&fixed, "rate_control", MODE, "Constant quality"),
        start
    );
}

#[test]
fn tiles_use_counts_and_keep_a_layout_from_the_editor() {
    let grid = change(&request(), "tiles", MODE, "Grid");
    let grid = change(&grid, "tiles", ROWS, "4");
    let values = |request: &OptionRequest| match request.values.get("tiles") {
        Some(OptionValue::Record(members)) => members.clone(),
        other => unreachable!("{other:?}"),
    };
    assert_eq!(values(&grid)["cols_log2"], OptionValue::Integer(1));
    assert_eq!(values(&grid)["rows_log2"], OptionValue::Integer(2));
    let rows = shown(&grid);
    assert!(rows.contains(&("Columns".into(), "2".into())));
    assert!(rows.contains(&("Rows".into(), "4".into())));

    let mut custom = request();
    custom.values.insert(
        "tiles".into(),
        OptionValue::Record(BTreeMap::from([(
            "mode".into(),
            OptionValue::Choice("explicit".into()),
        )])),
    );
    assert!(shown(&custom).contains(&("Tiles".into(), CUSTOM.into())));
}
