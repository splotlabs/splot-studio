// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c15-composition-facts. Expected rectangles come from the independent
//! fixture generator. The file coordinates are Annex B OBU header bytes.

use super::*;
use splot_core::ivf::{IvfHeader, write_ivf_frame, write_ivf_header};
use studio_domain::blocks::BlockRect;
use studio_domain::layers::{AtlasGeometry, CanvasStatus};

const EIGHT: &[u8] = include_bytes!("../fixtures/syn-atlas-multistream-side-by-side-8bit.obu");
const TEN: &[u8] = include_bytes!("../fixtures/syn-atlas-multistream-side-by-side-10bit.obu");
const SCOPED_8: &[u8] = include_bytes!("../fixtures/syn-atlas-global-local-id-scope-8bit.obu");
const SCOPED_10: &[u8] = include_bytes!("../fixtures/syn-atlas-global-local-id-scope-10bit.obu");
const GRID: &[u8] = include_bytes!("../fixtures/syn-atlas-mode-0.obu");

fn at(elements: &[Element], offset: u64) -> Result<u64, Box<dyn Error>> {
    elements
        .iter()
        .position(|row| matches!(row, Element::Obu { obu } if obu.header.offset == offset))
        .map(|index| index as u64)
        .ok_or_else(|| format!("No OBU at byte {offset}").into())
}

const ALPHA_8: &[u8] = include_bytes!("../fixtures/syn-atlas-alpha-paired-8bit.obu");
const ALPHA_10: &[u8] = include_bytes!("../fixtures/syn-atlas-alpha-paired-10bit.obu");

#[test]
fn alpha_inputs_use_the_effective_layout_and_sequence_for_each_display() -> TestResult {
    for (bytes, layers, depth, events) in [
        (
            ALPHA_8,
            [3, 7],
            8,
            &[
                (37, 12, 37, [59, 621]),
                (1298, 12, 37, [59, 621]),
                (1877, 1852, 1877, [1899, 2576]),
                (3300, 1852, 1877, [1899, 2576]),
            ][..],
        ),
        (
            ALPHA_10,
            [2, 9],
            10,
            &[
                (38, 13, 38, [60, 1191]),
                (2495, 13, 38, [60, 1191]),
                (3641, 13, 38, [60, 1191]),
                (4225, 13, 38, [60, 1191]),
                (4624, 13, 38, [60, 1191]),
                (5263, 5238, 5263, [5285, 6416]),
                (7720, 5238, 5263, [5285, 6416]),
                (8866, 5238, 5263, [5285, 6416]),
                (9450, 5238, 5263, [5285, 6416]),
                (9849, 5238, 5263, [5285, 6416]),
            ][..],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("alpha.obu");
        fs::write(&path, bytes)?;
        let mut inspect = Inspect::spawn()?;
        let opened = inspect.open(1, &path)?;
        let elements = inspect.all(1, opened.elements)?;
        for &(offset, lcr, layout, sequences) in events {
            let (_, _, rows) = report(
                &mut inspect,
                at(&elements, offset)?,
                LayerDecodeSelection::Default,
            )?;
            assert!(
                rows.contains(&LayerRow {
                    origin: Some(layout),
                    scope: LayerScope::Global,
                    fact: LayerFact::Canvas {
                        id: Some(5),
                        status: CanvasStatus::Verified {
                            width: 144,
                            height: 64,
                            depth
                        }
                    }
                }),
                "At {offset} got {:?}",
                rows.first()
            );
            let areas = if layout == events[0].2 {
                [(20, 8, 64, 48), (12, 2, 100, 64)]
            } else {
                [(66, 14, 48, 50), (48, 0, 108, 68)]
            };
            for (((stream, seq), (index, label)), (x, y, width, height)) in layers
                .into_iter()
                .zip(sequences)
                .zip([(0, 41), (1, 77)])
                .zip(areas)
            {
                assert!(rows.iter().any(|r| matches!(r.fact,LayerFact::AtlasOutput{
                    id:5,layout:Some(origin),configuration:Some(config),sequence,segment:Some(segment),layers,..
                } if origin==layout && config==lcr && sequence==seq && segment==index && layers.extended==stream)), "At {offset} expected stream {stream} sequence {seq}");
                if offset == layout {
                    assert!(rows.contains(&LayerRow {
                        origin: Some(layout),
                        scope: LayerScope::Global,
                        fact: LayerFact::AtlasRegion {
                            id: 5,
                            index,
                            label,
                            stream: Some(stream),
                            alpha: index == 0,
                            area: BlockRect {
                                x,
                                y,
                                width,
                                height
                            }
                        }
                    }));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn incomplete_malformed_and_mixed_depth_alpha_cannot_render() -> TestResult {
    let bad_mask = [
        19, 196, 31, 165, 1, 34, 4, 21, 12, 42, 38, 12, 103, 26, 192, 202, 4, 25, 74, 106,
    ];
    let invalid = [&ALPHA_8[..36], &bad_mask, &ALPHA_8[58..1294]].concat();
    let mut mixed = [&ALPHA_10[..59], &ALPHA_8[58..620], &ALPHA_10[1190..2491]].concat();
    for header in [61, 88] {
        assert_eq!(mixed[header], 3);
        mixed[header] = 2;
    }
    for (bytes, expected) in [
        (
            &ALPHA_8[..620],
            CanvasStatus::MissingPicture { extended: 7 },
        ),
        (&mixed[..], CanvasStatus::Unsupported),
    ] {
        let rows = inspect_last(bytes, LayerDecodeSelection::Default)?;
        assert!(
            rows.iter()
                .any(|r| matches!(&r.fact,LayerFact::Canvas{status,..} if status==&expected)),
            "{:?}",
            rows.first()
        );
    }
    let rows = inspect_last(&invalid, LayerDecodeSelection::Default)?;
    assert!(rows.iter().any(|r| matches!(
        r.fact,
        LayerFact::InvalidAtlas
            | LayerFact::Canvas {
                status: CanvasStatus::Unavailable { .. },
                ..
            }
    )));
    assert!(!rows.iter().any(|r| matches!(
        r.fact,
        LayerFact::Canvas {
            status: CanvasStatus::Verified { .. },
            ..
        }
    )));
    Ok(())
}

#[test]
fn atlas_replacement_keeps_the_labels_and_changes_both_rectangles() -> TestResult {
    for (bytes, layers, first, next) in [(EIGHT, [3, 7], 37, 1876), (TEN, [2, 9], 38, 5262)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mosaic.obu");
        fs::write(&path, bytes)?;
        let mut inspect = Inspect::spawn()?;
        let opened = inspect.open(1, &path)?;
        let elements = inspect.all(1, opened.elements)?;
        for (offset, areas) in [
            (first, [(0, 0, 64, 64), (64, 0, 80, 64)]),
            (next, [(4, 2, 88, 64), (82, 8, 68, 64)]),
        ] {
            let (_, _, rows) = report(
                &mut inspect,
                at(&elements, offset)?,
                LayerDecodeSelection::Default,
            )?;
            let depth = if layers[0] == 3 { 8 } else { 10 };
            assert!(
                rows.contains(&LayerRow {
                    origin: Some(offset),
                    scope: LayerScope::Global,
                    fact: LayerFact::Canvas {
                        id: Some(5),
                        status: CanvasStatus::Verified {
                            width: 144,
                            height: 64,
                            depth
                        }
                    },
                }),
                "{:?}",
                rows.first()
            );
            assert!(rows.iter().any(|r| r.origin == Some(offset)
                && r.scope == LayerScope::Global
                && matches!(
                    r.fact,
                    LayerFact::Atlas {
                        id: 5,
                        segments: 2,
                        geometry: AtlasGeometry::Multistream {
                            width: 144,
                            height: 64,
                            alpha: false
                        }
                    }
                )));
            for (((x, y, width, height), stream), (index, label)) in
                areas.into_iter().zip(layers).zip([(0, 41), (1, 77)])
            {
                assert!(rows.iter().any(|row| matches!(row.fact, LayerFact::AtlasOutput {
                    id:5, layout:Some(layout), configuration:Some(lcr), label:Some(value), segment:Some(seg), layers, ..
                } if layout == offset && lcr == offset - 25 && value == label && index == seg && layers.extended == stream)));
                assert!(rows.contains(&LayerRow {
                    scope: LayerScope::Global,
                    origin: Some(offset),
                    fact: LayerFact::AtlasRegion {
                        id: 5,
                        index,
                        label,
                        stream: Some(stream),
                        alpha: false,
                        area: BlockRect {
                            x,
                            y,
                            width,
                            height
                        },
                    },
                }));
            }
        }
    }
    Ok(())
}

#[test]
fn a_local_layout_does_not_replace_a_global_layout_with_the_same_id() -> TestResult {
    for (bytes, xlayer, global, local) in [(SCOPED_8, 3, 1899, 1932), (SCOPED_10, 2, 5285, 5318)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scoped.obu");
        fs::write(&path, bytes)?;
        let mut inspect = Inspect::spawn()?;
        let opened = inspect.open(1, &path)?;
        let elements = inspect.all(1, opened.elements)?;
        let (_, _, rows) = report(
            &mut inspect,
            at(&elements, local)?,
            LayerDecodeSelection::Default,
        )?;
        assert!(rows.iter().any(|r| r.scope == LayerScope::Global
            && r.origin == Some(global)
            && matches!(
                r.fact,
                LayerFact::Atlas {
                    id: 5,
                    geometry: AtlasGeometry::Multistream { alpha: true, .. },
                    ..
                }
            )));
        assert!(rows.contains(&LayerRow {
            scope: LayerScope::Extended { id: xlayer },
            origin: Some(local),
            fact: LayerFact::Atlas {
                id: 5,
                geometry: AtlasGeometry::Single {
                    width: 64,
                    height: 64
                },
                segments: 1
            },
        }));
        assert!(
            rows.iter()
                .any(|r| r.scope == LayerScope::Extended { id: xlayer }
                    && matches!(
                        r.fact,
                        LayerFact::Configuration {
                            atlas_id: Some(5),
                            local_id: Some(1),
                            ..
                        }
                    ))
        );
    }
    Ok(())
}

#[test]
fn a_grid_is_not_a_pixel_rectangle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid.obu");
    fs::write(&path, GRID)?;
    let mut inspect = Inspect::spawn()?;
    let opened = inspect.open(1, &path)?;
    let elements = inspect.all(1, opened.elements)?;
    let (_, _, rows) = report(
        &mut inspect,
        at(&elements, 37)?,
        LayerDecodeSelection::Default,
    )?;
    assert!(rows.iter().any(|r| matches!(
        r.fact,
        LayerFact::Atlas {
            id: 5,
            geometry: AtlasGeometry::Enhanced {
                columns: 2,
                rows: 1
            },
            segments: 2
        }
    )));
    assert!(
        rows.iter().any(|r| matches!(
            r.fact,
            LayerFact::Canvas {
                id: Some(5),
                status: CanvasStatus::Unsupported,
            }
        )),
        "{:?}",
        rows.first()
    );
    assert!(
        !rows
            .iter()
            .any(|r| matches!(r.fact, LayerFact::AtlasRegion { .. }))
    );
    Ok(())
}

fn inspect_last(
    bytes: &[u8],
    selection: LayerDecodeSelection,
) -> Result<Vec<LayerRow>, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.obu");
    fs::write(&path, bytes)?;
    let mut inspect = Inspect::spawn()?;
    let opened = inspect.open(1, &path)?;
    let elements = inspect.all(1, opened.elements)?;
    let anchor = elements
        .iter()
        .rposition(|row| matches!(row, Element::Obu { .. }))
        .ok_or("Missing indexed OBU")? as u64;
    let (_, _, rows) = report(&mut inspect, anchor, selection)?;
    Ok(rows)
}

#[test]
fn the_operating_point_can_remove_a_required_picture() -> TestResult {
    let ops = include_bytes!("../../preview/fixtures/syn-msdo-ops-random-access.obu");
    // The global mode 3 layout follows the MSDO and names X3 and X7.
    let bytes = [&ops[..12], &EIGHT[36..57], &ops[12..345]].concat();
    let both = inspect_last(&bytes, LayerDecodeSelection::Default)?;
    assert!(
        both.iter().any(|r| matches!(
            r.fact,
            LayerFact::Canvas {
                status: CanvasStatus::Verified { .. },
                ..
            }
        )),
        "{:?}",
        both.first()
    );
    let one = inspect_last(
        &bytes,
        LayerDecodeSelection::OperatingPoint {
            scope: LayerScope::Global,
            set: 0,
            point: 1,
        },
    )?;
    assert!(
        one.iter().any(|r| matches!(
            r.fact,
            LayerFact::Canvas {
                status: CanvasStatus::MissingPicture { extended: 7 },
                ..
            }
        )),
        "{:?}",
        one.first()
    );
    assert!(
        !one.iter().any(
            |r| matches!(r.fact, LayerFact::AtlasOutput { layers, .. } if layers.extended == 7)
        )
    );
    Ok(())
}

#[test]
fn missing_layouts_and_broken_syntax_cannot_produce_a_verified_canvas() -> TestResult {
    let selection = LayerDecodeSelection::Default;
    let no_global = [&EIGHT[..36], &EIGHT[57..1293]].concat();
    let rows = inspect_last(&no_global, selection)?;
    assert!(
        rows.iter().any(|r| matches!(
            r.fact,
            LayerFact::Canvas {
                id: Some(5),
                status: CanvasStatus::MissingLayout
            }
        )),
        "{:?}",
        rows.first()
    );
    for bytes in [&SCOPED_8[1862..], &SCOPED_10[5247..]] {
        let rows = inspect_last(bytes, selection)?;
        assert!(rows.iter().any(|r| matches!(
            r.fact,
            LayerFact::Configuration {
                local_id: Some(1),
                atlas_id: Some(5),
                ..
            }
        )));
        assert!(rows.iter().any(|r| matches!(&r.fact, LayerFact::Canvas {status:CanvasStatus::Unavailable {reason},..} if reason.contains("atlas"))), "{:?}", rows.first());
    }
    let short = [&EIGHT[..36], &[3], &EIGHT[37..40], &EIGHT[57..1293]].concat();
    let rows = inspect_last(&short, selection)?;
    assert!(
        rows.iter()
            .any(|r| matches!(r.fact, LayerFact::InvalidAtlas))
    );
    assert!(!rows.iter().any(|r| matches!(
        r.fact,
        LayerFact::Canvas {
            status: CanvasStatus::Verified { .. },
            ..
        }
    )));
    Ok(())
}

#[test]
fn ivf_locations_include_packet_headers_and_expire_with_the_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mosaic.ivf");
    let mut bytes = Vec::new();
    write_ivf_header(&mut bytes, &IvfHeader::new(*b"AV02", 64, 64, 30, 1, 2))?;
    write_ivf_frame(&mut bytes, 0, &EIGHT[..1293])?;
    write_ivf_frame(&mut bytes, 1, &EIGHT[1293..1839])?;
    fs::write(&path, bytes)?;
    let mut inspect = Inspect::spawn()?;
    let opened = inspect.open(1, &path)?;
    let elements = inspect.all(1, opened.elements)?;
    let selection = LayerDecodeSelection::Default;
    let (old, _, _) = report(&mut inspect, at(&elements, 81)?, selection)?;
    let (current, _, rows) = report(&mut inspect, at(&elements, 1353)?, selection)?;
    assert!(
        rows.iter().any(|r| r.origin == Some(1353)
            && matches!(
                r.fact,
                LayerFact::AtlasOutput {
                    layout: Some(81),
                    configuration: Some(56),
                    sequence: 102,
                    coded: 1353,
                    output: 2,
                    label: Some(41),
                    ..
                }
            )),
        "{:?}",
        rows.get(..3)
    );
    let page = |inspection| Command::AnalysisLayerPage {
        document: 1,
        inspection,
        first: 0,
        count: 8,
    };
    assert!(matches!(
        inspect.ask(page(old))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    let replace = || fs::write(&path, TEN);
    #[cfg(windows)]
    {
        let error = replace()
            .err()
            .ok_or("A verified reader allowed a write.")?;
        assert_eq!(error.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
        assert!(matches!(
            inspect.ask(page(current))?,
            Event::AnalysisLayerPage { inspection, .. } if inspection == current
        ));
        assert!(matches!(
            inspect.ask(Command::AnalysisClose { document: 1 })?,
            Event::AnalysisClosed { document: 1 }
        ));
    }
    replace()?;
    let expected = if cfg!(windows) {
        AnalysisFailure::UnknownDocument
    } else {
        AnalysisFailure::SourceChanged
    };
    assert!(matches!(
        inspect.ask(page(current))?,
        Event::AnalysisFailed { code, .. } if code == expected
    ));
    Ok(())
}

#[test]
fn invalid_geometry_and_a_cut_frame_leave_declarations_visible() -> TestResult {
    // Splot tools/decoder-fixtures/atlas.py, with the first width set to zero.
    let layout = [
        18, 196, 31, 164, 1, 34, 4, 20, 31, 2, 9, 192, 131, 2, 136, 16, 101, 41, 168,
    ];
    let zero = [&EIGHT[..36], &layout, &EIGHT[57..1293]].concat();
    for bytes in [zero.as_slice(), &EIGHT[..1292]] {
        let rows = inspect_last(bytes, LayerDecodeSelection::Default)?;
        assert!(
            rows.iter()
                .any(|r| matches!(r.fact, LayerFact::Atlas { id: 5, .. }))
        );
        assert!(
            rows.iter().any(|r| matches!(
                r.fact,
                LayerFact::Canvas {
                    status: CanvasStatus::Unavailable { .. },
                    ..
                }
            )),
            "{:?}",
            rows.first()
        );
        assert!(!rows.iter().any(|r| matches!(
            r.fact,
            LayerFact::Canvas {
                status: CanvasStatus::Verified { .. },
                ..
            }
        )));
    }
    Ok(())
}
