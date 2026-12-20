// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c19-hdr-metadata. File coordinates exclude the OBU length prefix.

use super::*;
use splot_core::ivf::{IvfHeader, write_ivf_frame, write_ivf_header};
use studio_domain::layers::{HdrField, MasteringDisplay};
use studio_domain::validation::{Severity, ValidationCompletion, ValidationSettings};

const LAYERS: &[u8] = include_bytes!("../fixtures/c19-hdr-metadata.obu");
const PQ: &[u8] = include_bytes!("../../preview/fixtures/syn-pq-420-10bit-64x64.ivf");
const SDR: &[u8] = include_bytes!("../../preview/fixtures/syn-frame-sef-families-64x64.ivf");

#[test]
fn hdr_findings_retain_the_native_rule_and_file_position() -> TestResult {
    assert_eq!(
        super::super::batch::sha256(LAYERS),
        "176915163ee7f9473c872a8de9daf0ff91b2c11a41be524cdeb7dcb05d42772a"
    );
    let mut display = LAYERS[46..75].to_vec();
    display[27] = 100;
    let mut inspect = Inspect::spawn()?;
    let dir = tempfile::tempdir()?;
    for (index, (replacement, rule, offset, severity)) in [
        (
            &LAYERS[816..825],
            "metadata/hdr-cll-repeat-content-differs",
            817,
            Severity::Error,
        ),
        (
            display.as_slice(),
            "metadata/hdr-mdcv-repeat-content-differs",
            817,
            Severity::Error,
        ),
        (
            &[6, 0x20, 0x21, 1, 3, 232, 0x80][..],
            "metadata/unit-payload-underflow",
            822,
            Severity::Error,
        ),
        (
            &[8, 0x20, 0x24, 1, 3, 232, 1, 144, 0x80][..],
            "metadata/persistence-idc-reserved",
            817,
            Severity::Warning,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let document = index as u64 + 1;
        let path = dir.path().join(format!("{document}.obu"));
        let bytes = [&LAYERS[..816], replacement, &LAYERS[825..]].concat();
        fs::write(&path, &bytes)?;
        inspect.open(document, &path)?;
        let validation = inspect.next_id;
        let Event::AnalysisValidated { summary, total, .. } =
            inspect.ask(Command::AnalysisValidate {
                document,
                settings: ValidationSettings::default(),
            })?
        else {
            return Err("Expected validation results.".into());
        };
        assert_eq!(summary.completion, ValidationCompletion::EndOfInput);
        let Event::AnalysisFindings { findings, .. } = inspect.ask(Command::AnalysisFindings {
            document,
            validation,
            first: 0,
            count: 8,
        })?
        else {
            return Err("Expected the HDR finding.".into());
        };
        assert_eq!(total, 1, "{findings:?}");
        let [finding] = findings.as_slice() else {
            return Err("Expected one finding.".into());
        };
        assert_eq!(
            (
                finding.rule_id.as_str(),
                finding.file_offset,
                finding.severity
            ),
            (rule, Some(offset), severity)
        );
        assert_eq!(fs::read(path)?, bytes);
    }
    Ok(())
}

#[test]
fn transfer_codes_remain_distinct_from_light_levels() -> TestResult {
    let dir = tempfile::tempdir()?;
    for (name, bytes, expected) in [
        ("pq", PQ[44..].to_vec(), [9, 16, 9]),
        (
            "hlg",
            [
                &PQ[44..70],
                &[0x64, 8, 0x20, 0x21, 1, 0, 0, 0, 0, 0x80],
                &PQ[71..],
            ]
            .concat(),
            [9, 18, 9],
        ),
        (
            "unspecified",
            [&PQ[44..70], &[0xa2], &PQ[71..]].concat(),
            [2, 2, 2],
        ),
        (
            "sdr10",
            [&PQ[44..70], &[0x24], &PQ[71..]].concat(),
            [1, 1, 1],
        ),
        (
            "sdr8",
            [&SDR[44..70], &[3, 0x60, 0x60, 0x24], &SDR[70..86]].concat(),
            [1, 1, 1],
        ),
    ] {
        let mut inspect = Inspect::spawn()?;
        let source = dir.path().join(format!("{name}.obu"));
        fs::write(&source, bytes)?;
        let opened = inspect.open(1, &source)?;
        let (_, evidence, rows) = report(
            &mut inspect,
            opened.elements - 1,
            LayerDecodeSelection::Default,
        )?;
        assert!(evidence.metadata_complete);
        assert!(
            rows.iter().any(|row| matches!(&row.fact,
            LayerFact::ContentInterpretation{
                value:ContentState::Signaled{color_codes:Some(codes),full_range:Some(false),..},..
            } if *codes==expected)),
            "{name} {rows:?}"
        );
        if name == "unspecified" {
            assert!(rows.iter().any(|row| matches!(
                row.fact,
                LayerFact::ContentInterpretation {
                    value: ContentState::Signaled {
                        color_description: Some(6),
                        ..
                    },
                    ..
                }
            )));
        }
        if name == "hlg" {
            let (light, display) = fields(&rows, 0)?;
            assert!(
                matches!(light,HdrField::Declared{origin,value:[None,None],unresolved:None} if origin.offset==28)
            );
            assert_eq!(display, &HdrField::Absent);
        } else if name == "pq" {
            let (light, display) = fields(&rows, 0)?;
            assert_eq!(light, &HdrField::Absent);
            assert_eq!(display, &HdrField::Absent);
        } else {
            assert!(
                !rows
                    .iter()
                    .any(|row| matches!(row.fact, LayerFact::Hdr { .. }))
            );
        }
    }
    Ok(())
}

type Fields<'a> = (
    &'a HdrField<[Option<u16>; 2]>,
    &'a HdrField<MasteringDisplay>,
);

fn fields(rows: &[LayerRow], layer: u8) -> Result<Fields<'_>, Box<dyn Error>> {
    rows.iter()
        .find_map(|row| match &row.fact {
            LayerFact::Hdr {
                embedded,
                temporal: 0,
                content_light,
                mastering_display,
            } if *embedded == layer && row.scope == (LayerScope::Extended { id: 0 }) => {
                Some((content_light, mastering_display))
            }
            _ => None,
        })
        .ok_or_else(|| format!("Missing HDR evidence for layer {layer}.").into())
}

#[test]
fn ivf_packet_ends_and_in_packet_delimiters_bound_hdr_updates() -> TestResult {
    let dir = tempfile::tempdir()?;
    // The first two temporal units start at bytes 0 and 814. Each starts
    // with a two-byte delimiter. IVF adds 32 file bytes and 12 per packet.
    for (name, packets, first, second) in [
        (
            "no-delimiters",
            vec![&LAYERS[2..814], &LAYERS[816..1435]],
            80,
            869,
        ),
        (
            "two-packets",
            vec![&LAYERS[..814], &LAYERS[814..1435]],
            82,
            873,
        ),
        ("one-packet", vec![&LAYERS[..1435]], 82, 861),
    ] {
        let mut bytes = Vec::new();
        write_ivf_header(
            &mut bytes,
            &IvfHeader::new(*b"AV02", 64, 64, 30, 1, u32::try_from(packets.len())?),
        )?;
        for (index, packet) in packets.iter().enumerate() {
            write_ivf_frame(&mut bytes, index as u64, packet)?;
        }
        let source = dir.path().join(format!("{name}.ivf"));
        fs::write(&source, bytes)?;
        let mut inspect = Inspect::spawn()?;
        let opened = inspect.open(1, &source)?;
        let elements = inspect.all(1, opened.elements)?;
        for (offset, unit, expected) in [(first, 1, 1000), (second, 2, 900)] {
            let at = elements
                .iter()
                .position(|row| matches!(row, Element::Obu { obu } if obu.header.offset == offset))
                .ok_or("Missing IVF content light OBU.")?;
            let (_, evidence, rows) =
                report(&mut inspect, at as u64, LayerDecodeSelection::Default)?;
            assert_eq!(evidence.temporal_unit, Some(unit), "{name}");
            let (light, _) = fields(&rows, 1)?;
            let HdrField::Declared {
                origin,
                value,
                unresolved: None,
            } = light
            else {
                return Err(format!("Missing IVF light levels for {name}.").into());
            };
            assert_eq!(
                (value[0], origin.offset),
                (Some(expected), offset),
                "{name}"
            );
        }
    }
    Ok(())
}

#[test]
fn declarations_follow_the_selected_unit_and_reset() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("layers.obu");
    fs::write(&source, LAYERS)?;
    let mut inspect = Inspect::spawn()?;
    let opened = inspect.open(1, &source)?;
    let elements = inspect.all(1, opened.elements)?;
    for (offset, unit, cll, origin) in [
        (1421, 2, 900, 817),
        (800, 1, 1000, 38),
        (2051, 3, 900, 817),
        (2843, 4, 0, 0),
    ] {
        let at = elements
            .iter()
            .position(|row| matches!(row,Element::Obu{obu} if obu.header.offset==offset))
            .ok_or("Missing selected OBU.")?;
        let (_, evidence, rows) = report(&mut inspect, at as u64, LayerDecodeSelection::Default)?;
        assert_eq!(evidence.temporal_unit, Some(unit));
        if unit < 4 {
            assert!(rows.iter().any(|row| matches!(&row.fact,
                LayerFact::ContentInterpretation {embedded: 1, value: ContentState::Signaled {
                    inherited_from, color_codes: Some([9, 16, 9]), full_range: Some(false), ..
                }} if inherited_from == &[0] && row.origin == Some(34)
            )));
        }
        for layer in [0, 1] {
            let (light, display) = fields(&rows, layer)?;
            if unit == 4 {
                assert_eq!(light, &HdrField::Absent);
                assert_eq!(display, &HdrField::Absent);
                continue;
            }
            let inherited = (layer == 1).then_some(0);
            let HdrField::Declared {
                origin: o,
                value,
                unresolved: None,
            } = light
            else {
                return Err("Missing light levels.".into());
            };
            assert_eq!(*value, [Some(cll), Some(400)]);
            assert_eq!(
                (
                    o.offset,
                    o.size,
                    o.inherited_from,
                    o.layer_idc,
                    o.persistence_idc
                ),
                (origin, 8, inherited, 2, 1)
            );
            let HdrField::Declared {
                origin: o,
                value,
                unresolved: None,
            } = display
            else {
                return Err("Missing mastering display.".into());
            };
            assert_eq!((o.offset, o.size, o.inherited_from), (47, 28, inherited));
            assert_eq!(value.luminance, [Some(50), Some(10_000_000)]);
            assert_eq!(
                value.coordinates,
                [[13250, 34500], [7500, 3000], [34000, 16000], [15635, 16450]]
                    .map(|pair| pair.map(Some))
            );
        }
    }
    Ok(())
}

#[test]
fn incomplete_or_ambiguous_metadata_never_supplies_an_effective_value() -> TestResult {
    let dir = tempfile::tempdir()?;
    for (name, update) in [
        ("enhanced", vec![8, 0x20, 0x23, 1, 3, 132, 1, 144, 0x80]),
        ("external", vec![8, 0x20, 1, 1, 3, 132, 1, 144, 0x80]),
        ("reserved", vec![8, 0x20, 0x24, 1, 3, 132, 1, 144, 0x80]),
        ("malformed", vec![6, 0x20, 0x21, 1, 3, 232, 0x80]),
        ("limit", LAYERS[816..825].repeat(1025)),
    ] {
        let mut inspect = Inspect::spawn()?;
        let path = dir.path().join(format!("{name}.obu"));
        fs::write(
            &path,
            [&LAYERS[..816], &update, &LAYERS[825..1435]].concat(),
        )?;
        let opened = inspect.open(1, &path)?;
        let (_, _, rows) = report(
            &mut inspect,
            opened.elements - 1,
            LayerDecodeSelection::Default,
        )?;
        match fields(&rows, 1)?.0 {
            HdrField::Declared {
                origin,
                value,
                unresolved: Some(reason),
            } => {
                assert_eq!(origin.offset, 817);
                assert_eq!(*value, [Some(900), Some(400)]);
                assert!(reason.to_lowercase().contains(name), "{reason}");
            }
            HdrField::Unavailable { reason, offset } => {
                assert_eq!(
                    *offset,
                    Some(if name == "limit" { 817 + 1024 * 9 } else { 817 })
                );
                assert!(reason.to_lowercase().contains(name), "{reason}");
            }
            field => return Err(format!("Unexpected {name} field {field:?}").into()),
        }
    }
    Ok(())
}
