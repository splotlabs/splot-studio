// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Collects the codec's syntax observations for one indexed OBU.

use splot_core::Error;
use splot_core::annexb::ObuEnvelope;
use splot_core::headers::frame::FrameHeaderParseStatus;
use splot_core::obu::{ParsedObu, PayloadStatus, read_obu_header_from_slice_observed};
use splot_core::span::ByteOffset;
use splot_core::syntax::{
    RecordedScope, SyntaxEvent as CodecEvent, SyntaxLimits, SyntaxRecorder, SyntaxTrace,
    SyntaxValue as CodecValue,
};
use splot_parser::{ObuFacts, Parser};
use studio_domain::analysis::ObuFact;
use studio_domain::syntax::{
    BitPosition, SYNTAX_SCHEMA, SyntaxError, SyntaxEvent, SyntaxEvidence, SyntaxSpan, SyntaxStatus,
    SyntaxSummary, SyntaxValue,
};

const MAX_ELEMENTS: usize = SyntaxLimits::DEFAULT_MAX_ELEMENTS;
const MAX_DEPTH: usize = SyntaxLimits::DEFAULT_MAX_DEPTH;

// The recorder limits retained memory. The input budget also bounds parser work.
// A frame header is much shorter, so the budget can cut only the tile data.
pub(super) const MAX_OBU_BYTES: u64 = 256 * 1024;

/// Reads syntax from the indexed OBU bytes, including its header and excluding its length prefix.
/// `bytes` can stop at the byte budget. `parser` has the state of the stream before the OBU.
pub(super) fn observe(parser: &mut Parser, obu: &ObuFact, bytes: &[u8]) -> SyntaxEvidence {
    let cut = (bytes.len() as u64) < obu.obu.len;
    let mut recorder = SyntaxRecorder::new(SyntaxLimits::new(MAX_ELEMENTS, MAX_DEPTH));
    let header = read_obu_header_from_slice_observed(
        bytes,
        ByteOffset::new(obu.header.offset),
        &mut recorder,
    );
    let header_trace = recorder.finish();
    let mut evidence = SyntaxEvidence {
        summary: SyntaxSummary {
            schema_version: SYNTAX_SCHEMA,
            spec_revision: "AV2 v1.0.0".to_owned(),
            status: SyntaxStatus::Malformed,
            error: None,
            retained_events: 0,
            observed_elements: 0,
            elements_truncated: false,
            depth_truncated: false,
        },
        events: Vec::new(),
    };
    let remaining = MAX_ELEMENTS.saturating_sub(header_trace.total_observed);
    append(
        &mut evidence,
        obu,
        obu.header.offset,
        obu.header.len,
        header_trace,
    );
    match header {
        Ok(header) if cut && !header.obu_type.is_frame_bearing() => {
            evidence.summary.status = SyntaxStatus::ResourceLimited;
        }
        Ok(header) => {
            let Some(payload) = bytes.get(usize::from(header.header_size_bytes)..) else {
                return evidence;
            };
            let mut recorder = SyntaxRecorder::new(SyntaxLimits::new(remaining, MAX_DEPTH));
            let facts = parser.observe_syntax(
                &ObuEnvelope {
                    offset: ByteOffset::new(obu.header.offset),
                    size: u32::try_from(obu.obu.len).unwrap_or(u32::MAX),
                    header,
                    payload,
                },
                &mut recorder,
            );
            append(
                &mut evidence,
                obu,
                obu.payload.offset,
                obu.payload.len,
                recorder.finish(),
            );
            evidence.summary.status = match status(&facts) {
                Ok(SyntaxStatus::Malformed) | Err(_) if cut => SyntaxStatus::ResourceLimited,
                Ok(status) => status,
                Err(error) => record_error(&mut evidence, error),
            };
        }
        Err(error) => {
            evidence.summary.status = record_error(&mut evidence, &error);
        }
    }
    evidence
}

fn status<'a>(facts: &'a ObuFacts<'_>) -> Result<SyntaxStatus, &'a Error> {
    let payload = facts.payload.as_ref()?;
    if let Some(Err(error)) = &payload.tail {
        return Err(error);
    }
    let unsupported = |feature: &str| SyntaxStatus::Unsupported {
        feature: feature.to_owned(),
    };
    Ok(match &payload.syntax {
        PayloadStatus::Parsed(ParsedObu::SequenceHeader(sequence)) => sequence
            .unimplemented_at
            .map_or(SyntaxStatus::Parsed, unsupported),
        PayloadStatus::Parsed(_) => SyntaxStatus::Parsed,
        PayloadStatus::Opaque(_) => SyntaxStatus::Opaque,
        PayloadStatus::Unimplemented { feature, .. } => unsupported(feature),
        // A later tile group of a frame has no frame header.
        PayloadStatus::PrefixParsed { prefix, .. } if prefix.frame_header().is_none() => {
            SyntaxStatus::Parsed
        }
        PayloadStatus::PrefixParsed {
            blocked_on,
            feature,
            ..
        } => {
            let header = facts.frame.as_ref().and_then(|frame| frame.header.as_ref());
            let prefix = |blocked_on: &str, feature: &str| SyntaxStatus::Prefix {
                blocked_on: blocked_on.to_owned(),
                feature: feature.to_owned(),
            };
            match header
                .map(Result::as_ref)
                .transpose()?
                .map(|core| core.status)
            {
                None | Some(FrameHeaderParseStatus::ActivationFieldsOnly) => {
                    prefix(blocked_on, feature)
                }
                Some(FrameHeaderParseStatus::UnsupportedUntilFeature { feature_id }) => {
                    prefix("syntax or state that is not available", feature_id)
                }
                Some(status) if status.is_truncated_in_modeled_region() => SyntaxStatus::Malformed,
                Some(_) => SyntaxStatus::Parsed,
            }
        }
    })
}

fn record_error(evidence: &mut SyntaxEvidence, error: &Error) -> SyntaxStatus {
    let status = match error {
        Error::InvalidObuExtension { .. } => SyntaxStatus::UnknownExtension,
        Error::Unimplemented { feature, .. } => SyntaxStatus::Unsupported {
            feature: (*feature).to_owned(),
        },
        _ => SyntaxStatus::Malformed,
    };
    evidence.summary.error.get_or_insert_with(|| SyntaxError {
        message: error.to_string(),
        field: None,
        position: None,
    });
    status
}

fn append(evidence: &mut SyntaxEvidence, obu: &ObuFact, base: u64, len: u64, trace: SyntaxTrace) {
    let position = |relative: u64| -> Option<BitPosition> {
        if relative > len.checked_mul(8)? {
            return None;
        }
        let stream_base = obu
            .stream
            .offset
            .checked_add(base.checked_sub(obu.length_prefix.offset)?)?;
        Some(BitPosition {
            file_bit: base.checked_mul(8)?.checked_add(relative)?,
            stream_bit: stream_base.checked_mul(8)?.checked_add(relative)?,
        })
    };

    evidence
        .events
        .extend(trace.events.into_iter().map(|event| match event {
            CodecEvent::EnterScope(scope) => match scope {
                RecordedScope::Structure { name, spec_section } => SyntaxEvent::Structure {
                    name: name.into_owned(),
                    spec_section: spec_section.map(std::borrow::Cow::into_owned),
                },
                RecordedScope::LoopItem { name, index } => SyntaxEvent::LoopItem {
                    name: name.into_owned(),
                    index: index as u64,
                },
                RecordedScope::Condition { condition, taken } => SyntaxEvent::Condition {
                    condition: condition.into_owned(),
                    taken,
                },
                _ => SyntaxEvent::UnknownScope,
            },
            CodecEvent::ExitScope => SyntaxEvent::ExitScope,
            CodecEvent::FieldRead(field) => {
                let span = field
                    .span
                    .start_bit
                    .checked_add(field.span.bit_len)
                    .and_then(position)
                    .and_then(|_| position(field.span.start_bit))
                    .map(|start| SyntaxSpan {
                        start,
                        bit_len: field.span.bit_len,
                    });
                SyntaxEvent::Signaled {
                    name: field.name.into_owned(),
                    descriptor: field.descriptor.to_string(),
                    value: value(field.value),
                    span,
                }
            }
            CodecEvent::FieldAbsent(field) => SyntaxEvent::Absent {
                name: field.name.into_owned(),
                condition: field.condition.into_owned(),
                inferred: field.inferred.map(value),
            },
            _ => SyntaxEvent::UnknownEvent,
        }));
    if let Some(error) = trace.error {
        evidence.summary.error = Some(SyntaxError {
            message: error.message,
            field: error.field.map(std::borrow::Cow::into_owned),
            position: position(error.bit_offset),
        });
    }
    evidence.summary.retained_events = evidence.events.len() as u64;
    evidence.summary.observed_elements += trace.total_observed as u64;
    evidence.summary.elements_truncated |= trace.elements_truncated;
    evidence.summary.depth_truncated |= trace.depth_truncated;
}

fn value(value: CodecValue) -> SyntaxValue {
    match value {
        CodecValue::Bool(value) => SyntaxValue::Bool(value),
        CodecValue::Unsigned(value) => SyntaxValue::Unsigned(value),
        CodecValue::Signed(value) => SyntaxValue::Signed(value),
        CodecValue::Bytes { len } => SyntaxValue::Bytes(len as u64),
        _ => SyntaxValue::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use studio_domain::analysis::{Element, LocateTarget, RowFilter};
    use studio_domain::job::WirePath;

    use super::*;
    use crate::inspect::document::Document;

    fn observed(file: &[u8], offset: u64, obu: &[u8]) -> Result<SyntaxEvidence, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fixture");
        std::fs::write(&path, file)?;
        let document = Document::open(&WirePath::from_path(&path), &|| false)
            .map_err(|error| error.message)?;
        let (_, row) = document
            .locate(RowFilter::default(), LocateTarget::Offset { offset })
            .map_err(|error| error.message)?;
        let Element::Obu { obu: fact } = row.element else {
            return Err("expected an OBU".into());
        };
        Ok(observe(&mut Parser::new(), &fact, obu))
    }

    #[test]
    fn a_frame_header_is_read_with_the_state_of_the_stream() -> Result<(), Box<dyn Error>> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/inspect/fixtures/syn-2frame-subpel-inter-64x64.ivf");
        let file = std::fs::read(&path)?;
        let mut document = Document::open(&WirePath::from_path(&path), &|| false)
            .map_err(|error| error.message)?;
        let (_, rows) = document
            .page(RowFilter::default(), 0, 64)
            .map_err(|error| error.message)?;
        let frames: Vec<_> = rows
            .into_iter()
            .filter_map(|row| match row.element {
                Element::Obu { obu } if obu.type_name.ends_with("TILE_GROUP") => {
                    Some((row.index, obu))
                }
                _ => None,
            })
            .collect();
        let (last, fact) = frames.last().ok_or("expected a tile group")?;
        let evidence = document
            .observe_syntax(*last)
            .map_err(|error| error.message)?;
        assert_eq!(evidence.summary.status, SyntaxStatus::Parsed);
        let named = |name: &str| {
            evidence.events.iter().any(
                |event| matches!(event, SyntaxEvent::Signaled { name: found, .. } if found == name),
            )
        };
        assert!(named("order_hint") && named("base_q_idx"));
        // The header fields follow each other from the first bit of the OBU without a gap.
        let mut bit = fact.header.offset * 8;
        for event in &evidence.events {
            if let SyntaxEvent::Signaled { span, .. } = event {
                let span = span.ok_or("expected a span")?;
                assert_eq!(span.start.file_bit, bit);
                bit += span.bit_len;
            }
        }

        // The OBU alone gives only the fields before the sequence header is active.
        let at = usize::try_from(fact.obu.offset)?;
        let obu = &file[at..at + usize::try_from(fact.obu.len)?];
        let alone = observe(&mut Parser::new(), fact, obu);
        assert!(matches!(alone.summary.status, SyntaxStatus::Prefix { .. }));

        // The byte budget can cut the tile data, but not the header.
        for (len, status) in [
            (usize::try_from(bit.div_ceil(8))? - at, SyntaxStatus::Parsed),
            (4, SyntaxStatus::ResourceLimited),
        ] {
            let mut parser = document
                .replay(usize::try_from(*last)?)
                .map_err(|error| error.message)?;
            let cut = observe(&mut parser, fact, &obu[..len]);
            assert_eq!(cut.summary.status, status);
        }
        Ok(())
    }

    #[test]
    fn nested_metadata_fields_map_to_annex_b_and_ivf() -> Result<(), Box<dyn Error>> {
        // Metadata short with the HDR content-light payload. max_cll follows
        // the two metadata bytes and holds the 16-bit value 1000.
        let metadata = [0x20, 0x01, 0x01, 0x03, 0xE8, 0x01, 0x90, 0x80];
        let mut annex = vec![0x01, 0x08, u8::try_from(metadata.len())?];
        annex.extend_from_slice(&metadata);
        let mut ivf = b"DKIF\x00\x00\x20\x00AV02\x10\x00\x10\x00".to_vec();
        ivf.extend(30_u32.to_le_bytes());
        ivf.extend(1_u32.to_le_bytes());
        ivf.extend(1_u64.to_le_bytes());
        ivf.extend(u32::try_from(annex.len())?.to_le_bytes());
        ivf.extend(0_u64.to_le_bytes());
        ivf.extend_from_slice(&annex);

        for (file, wrapper) in [(&annex, 0), (&ivf, 44)] {
            let evidence = observed(file, wrapper + 3, &metadata)?;
            assert_eq!(evidence.summary.status, SyntaxStatus::Parsed);
            assert!(evidence.events.iter().any(|event| matches!(
                event,
                SyntaxEvent::Absent { name, inferred: Some(SyntaxValue::Unsigned(0)), .. }
                    if name == "obu_mlayer_id"
            )));
            assert!(evidence.events.iter().any(|event| matches!(
                event,
                SyntaxEvent::Signaled { name, value: SyntaxValue::Unsigned(1000), span: Some(span), .. }
                    if name == "max_cll" && *span == SyntaxSpan {
                        start: BitPosition { file_bit: (wrapper + 6) * 8, stream_bit: 6 * 8 },
                        bit_len: 16,
                    }
            )));
        }
        Ok(())
    }

    #[test]
    fn recorder_limits_preserve_scopes_and_report_later_errors() -> Result<(), Box<dyn Error>> {
        // A temporal delimiter with a long tail. Its final non-zero bit
        // violates trailing_bits after the recorder exhausts its budget.
        let mut annex = vec![0x01, 0x08, 0x81, 0x20, 0x08, 0x80];
        annex.resize(4 + 4096, 0);
        annex.push(1);
        let evidence = observed(&annex, 4, &annex[4..])?;
        assert_eq!(evidence.summary.status, SyntaxStatus::Malformed);
        assert!(evidence.summary.elements_truncated);
        assert!(evidence.summary.observed_elements > MAX_ELEMENTS as u64);
        let error = evidence
            .summary
            .error
            .ok_or("expected a trailing bits error")?;
        assert_eq!(error.field.as_deref(), Some("trailing_zero_bit"));
        let bit = (annex.len() as u64) * 8 - 1;
        assert_eq!(
            error.position,
            Some(BitPosition {
                file_bit: bit,
                stream_bit: bit
            })
        );
        let mut depth = 0;
        for event in evidence.events {
            match event {
                SyntaxEvent::Structure { .. } => depth += 1,
                SyntaxEvent::ExitScope => {
                    assert!(depth > 0);
                    depth -= 1;
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0);
        Ok(())
    }
}
