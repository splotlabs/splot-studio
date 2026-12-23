// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! What the Summary panel says about the shown picture.

use std::fmt::Write as _;

use slint::ComponentHandle;
use studio_domain::preview::{
    DocumentPictureInfo, GrainPolicy, OutputEvent, PictureColor, PictureHeader, PictureOrigin,
    PictureSurface,
};
use studio_domain::timeline::{TimelineEntry, TimelineQuantizer};

use super::refill;
use crate::analysis::{Analysis, Document};
use crate::present;
use crate::preview::Preview;
use crate::ui::{AppWindow, Fact, PictureFacts, Playback};

/// Writes the headline, the facts and the file location of the shown Analyze
/// picture. They stay still during playback, because nobody can read values
/// that change with each frame. The end of the playback writes them again.
pub fn render_picture(window: &AppWindow, analysis: &Analysis, preview: &Preview) {
    if preview.playing_document() {
        return;
    }
    let view = window.global::<PictureFacts>();
    let document = analysis.shown();
    let header = document.and_then(|doc| preview.document_header(doc.id()));
    render_output(
        &window.global::<Playback>(),
        header.and_then(|header| header.output),
    );
    let (title, detail, facts) = header.map_or_else(
        || {
            let detail = if document.is_some() {
                "Its facts appear here when the viewer shows it."
            } else {
                "Open an AV2 file to inspect it."
            };
            ("No picture yet".to_owned(), detail.to_owned(), Vec::new())
        },
        |header| {
            let entry = document.and_then(|doc| entry(doc, header.output?.coded_offset?));
            let total = document
                .and_then(|doc| doc.timeline().page())
                .filter(|page| page.complete)
                .map(|page| page.outputs);
            describe(header, entry.as_ref(), total)
        },
    );
    view.set_title(title.into());
    view.set_detail(detail.into());
    if let Some(facts) = refill(&view.get_facts(), facts) {
        view.set_facts(facts);
    }
}

/// Where the shown picture is in the file.
fn render_output(playback: &Playback<'_>, output: Option<OutputEvent>) {
    let offset = |offset: Option<u64>| {
        offset
            .map_or_else(String::new, |offset| format!("byte 0x{offset:X}"))
            .into()
    };
    playback.set_output_unit(
        output
            .map_or_else(String::new, |event| {
                format!(
                    "byte 0x{:X} · {}",
                    event.unit_offset,
                    present::bytes(event.unit_len)
                )
            })
            .into(),
    );
    playback.set_output_coded(offset(output.and_then(|event| event.coded_offset)));
    playback.set_output_showing(offset(output.and_then(|event| event.showing_offset)));
    playback.set_output_sequence(offset(output.and_then(|event| event.sequence_offset)));
    playback.set_output_layers(
        output
            .map_or_else(String::new, |event| {
                format!(
                    "Layers · extended {} · embedded {} · temporal {}",
                    event.extended_layer, event.embedded_layer, event.temporal_layer
                )
            })
            .into(),
    );
}

/// The indexed picture whose coded frame starts at `coded_offset`, when the
/// loaded timeline range holds it.
pub(super) fn entry(document: &Document, coded_offset: u64) -> Option<TimelineEntry> {
    document
        .timeline()
        .page()?
        .buckets
        .iter()
        .filter_map(|bucket| bucket.entry)
        .find(|entry| entry.coded_offset == coded_offset)
}

fn describe(
    header: &PictureHeader,
    entry: Option<&TimelineEntry>,
    total: Option<u64>,
) -> (String, String, Vec<Fact>) {
    let number = present::preview::number_of(header.frame, header.frame_count.or(total));
    let title = if matches!(header.origin, PictureOrigin::Canvas(_)) {
        "Composed canvas".to_owned()
    } else {
        format!("Picture {number}")
    };
    let mut detail = Vec::new();
    if let Some(entry) = entry {
        detail.push(present::bytes(entry.bytes));
    }
    if let Some(time) = header.time {
        detail.push(format!("at {}", present::preview::time(time)));
    }
    let facts = header
        .document_info
        .as_deref()
        .map_or_else(Vec::new, |info| facts(header, info, entry));
    (title, detail.join(" · "), facts)
}

fn facts(
    header: &PictureHeader,
    info: &DocumentPictureInfo,
    entry: Option<&TimelineEntry>,
) -> Vec<Fact> {
    let mut size = format!("{} × {}", info.y.width, info.y.height);
    if (info.y.width, info.y.height) != (info.coded_width, info.coded_height) {
        let _ = write!(
            size,
            ", cropped from {} × {}",
            info.coded_width, info.coded_height
        );
    }
    let grain = match (header.options.grain, info.film_grain) {
        (_, false) => "None in the stream",
        (GrainPolicy::Apply, true) => "On",
        (GrainPolicy::Skip, true) => "Hidden in this view",
    };
    let mut rows = vec![
        fact("Size", size),
        fact(
            "Format",
            format!("{}-bit {}", info.bit_depth, present::chroma(info.chroma)),
        ),
        fact("Color", color(header, info.color)),
        fact("Film grain", grain),
    ];
    if let Some(entry) = entry {
        if let Some(quantizer) = quantizer(entry.quantizer) {
            rows.push(fact("Quantizer", quantizer));
        }
        rows.push(fact(
            "Seeking",
            if entry.random_access {
                "Playback can start here"
            } else {
                "Needs earlier pictures"
            },
        ));
    }
    rows
}

fn quantizer(quantizer: TimelineQuantizer) -> Option<String> {
    match quantizer {
        TimelineQuantizer::HeaderBase { value } => Some(value.to_string()),
        TimelineQuantizer::DerivedBase { value } => Some(format!("{value}, derived")),
        TimelineQuantizer::InheritedBase { value } => Some(format!("{value}, inherited")),
        TimelineQuantizer::Unavailable => None,
    }
}

/// Names the H.273 codes that Studio can name, and gives the number of others.
fn color(header: &PictureHeader, color: Option<PictureColor>) -> String {
    let Some(color) = color else {
        return if header.options.surface == PictureSurface::Rgb {
            format!(
                "Not stated, shown as {}",
                present::preview::matrix(header.basis.matrix)
            )
        } else {
            "Not stated".to_owned()
        };
    };
    let primaries = match color.primaries {
        1 => "BT.709".to_owned(),
        2 => "Primaries not stated".to_owned(),
        5 | 6 => "BT.601".to_owned(),
        9 => "BT.2020".to_owned(),
        12 => "Display P3".to_owned(),
        code => format!("Primaries code {code}"),
    };
    let transfer = studio_domain::preview::hdr_transfer_name(color.transfer)
        .map_or_else(String::new, |name| format!(", HDR ({name})"));
    let range = if color.full_range { "full" } else { "limited" };
    format!("{primaries}{transfer}, {range} range")
}

pub(super) fn fact(label: &str, value: impl Into<slint::SharedString>) -> Fact {
    Fact {
        label: label.into(),
        value: value.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_domain::job::ChromaLayout;
    use studio_domain::preview::{
        ColorBasis, ColorMatrix, PictureOptions, PictureView, SampleRect,
    };

    fn header() -> PictureHeader {
        PictureHeader {
            planar: false,
            generation: 0,
            origin: PictureOrigin::Document,
            frame: 0,
            time: None,
            frame_count: Some(130),
            output: None,
            document_info: None,
            options: PictureOptions::default(),
            width: 64,
            height: 32,
            frame_width: 64,
            frame_height: 32,
            view: PictureView::Fit,
            basis: ColorBasis {
                matrix: ColorMatrix::Bt709,
                assumed: true,
            },
        }
    }

    #[test]
    fn colors_are_named_and_unknown_codes_stay_exact() {
        let header = header();
        let named = |primaries, transfer, full_range| {
            color(
                &header,
                Some(PictureColor {
                    primaries,
                    transfer,
                    matrix: 9,
                    full_range,
                }),
            )
        };
        assert_eq!(named(9, 16, false), "BT.2020, HDR (PQ), limited range");
        assert_eq!(named(1, 1, true), "BT.709, full range");
        assert_eq!(named(77, 1, false), "Primaries code 77, limited range");
        assert!(color(&header, None).starts_with("Not stated"));
    }

    #[test]
    fn a_picture_without_a_timeline_entry_claims_no_size_or_seek_fact() {
        let rect = SampleRect {
            x: 0,
            y: 0,
            width: 64,
            height: 32,
        };
        let info = DocumentPictureInfo {
            bit_depth: 10,
            chroma: ChromaLayout::Yuv420,
            coded_width: 64,
            coded_height: 40,
            y: rect,
            u: None,
            v: None,
            color: None,
            chroma_position: None,
            film_grain: false,
        };
        let rows = facts(&header(), &info, None);
        let value = |label: &str| {
            rows.iter()
                .find(|row| row.label == label)
                .map(|row| row.value.to_string())
        };
        assert_eq!(
            value("Size").as_deref(),
            Some("64 × 32, cropped from 64 × 40")
        );
        assert_eq!(value("Format").as_deref(), Some("10-bit 4:2:0"));
        assert_eq!(value("Quantizer"), None);
        assert_eq!(value("Seeking"), None);
    }
}
