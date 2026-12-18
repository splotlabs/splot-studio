// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Read, hash and decode the same bytes in the inspect process.

use std::io::Read;

use splot_decode::DecodeLimits;
use splot_decode::extraction::{ExtractionError, MAX_SOURCE_BYTES, OutputEvidence, inspect_output};
use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::extraction::{DisplayTiming, ExtractionPlan, MAX_RETAINED, RetainedUnit};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::references::ReferenceQuery;

use super::document::{Checked, HashReader, Refusal};
use crate::stream::preview_decoder_settings;

pub(super) fn preview(
    file: impl Read,
    query: ReferenceQuery,
    source: SourceDigest,
    cancelled: &dyn Fn() -> bool,
) -> Result<Box<ExtractionPlan>, Refusal> {
    if query.selection != LayerDecodeSelection::Default {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "Select the default operating point. Preview supports only direct outputs on layer 0.",
        ));
    }
    let input = read(file, &source, cancelled)?;
    let evidence = inspect_output(&input, query.coded_offset, limits(), cancelled)
        .map_err(|error| refusal(&error))?;
    plan(&evidence, query, source)
}

pub(crate) fn read(
    file: impl Read,
    source: &SourceDigest,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Refusal> {
    if source.bytes > MAX_SOURCE_BYTES as u64 {
        return Err(Refusal::new(
            AnalysisFailure::LimitReached,
            "Select a source of 64 MiB or less.",
        ));
    }
    let mut reader = HashReader::new(Checked::new(file.take(source.bytes + 1), cancelled));
    let mut input = Vec::new();
    reader.read_to_end(&mut input).map_err(|error| {
        if cancelled() {
            refusal(&ExtractionError::Cancelled)
        } else {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Studio cannot read the source. {error}"),
            )
        }
    })?;
    if &reader.finish() != source {
        return Err(Refusal::new(
            AnalysisFailure::SourceChanged,
            "The source changed. Open it again.",
        ));
    }
    Ok(input)
}

pub(crate) fn limits() -> DecodeLimits {
    preview_decoder_settings(1, DecodeLimits::DEFAULT, GrainPolicy::Skip).limits
}

pub(crate) fn plan(
    evidence: &OutputEvidence,
    query: ReferenceQuery,
    source: SourceDigest,
) -> Result<Box<ExtractionPlan>, Refusal> {
    let retained = &evidence.units[evidence.verified_start..];
    if retained.len() > MAX_RETAINED {
        return Err(Refusal::new(
            AnalysisFailure::LimitReached,
            format!(
                "The range contains {} units. Preview supports up to {MAX_RETAINED} units.",
                retained.len()
            ),
        ));
    }
    let timing = evidence
        .target
        .content_interpretation()
        .and_then(|ci| ci.timing_info)
        .map(|t| DisplayTiming {
            tick: (t.num_units_in_display_tick, t.time_scale),
            ticks_per_picture: t
                .num_ticks_per_picture_minus_1
                .map(|ticks| u64::from(ticks) + 1),
        });
    let plan = ExtractionPlan {
        query,
        source,
        codec_revision: env!("SPLOT_CODEC_REVISION").to_owned(),
        samples: crate::export::sample_format(&evidence.target),
        first: retained[0].index as u64,
        sequence: retained[0].sequence,
        interpretation: retained[0].content_interpretation,
        ivf_tick: evidence
            .ivf
            .map(|h| (h.timebase_numerator, h.timebase_denominator)),
        timing,
        units: retained.iter().map(retained_unit).collect(),
    };
    if !plan.matches(query, &plan.source) {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "The range has incomplete output or reference information.",
        ));
    }
    Ok(Box::new(plan))
}

pub(crate) fn retained_unit(u: &splot_decode::extraction::OutputUnit) -> RetainedUnit {
    RetainedUnit {
        payload: u.payload.clone(),
        pts: u.pts,
        coded: u.coded,
        display: u.display,
        candidates: u.candidates.clone(),
    }
}

fn refusal(error: &ExtractionError) -> Refusal {
    let code = match error {
        ExtractionError::Cancelled => AnalysisFailure::Cancelled,
        ExtractionError::Limit => AnalysisFailure::LimitReached,
        _ => AnalysisFailure::Unsupported,
    };
    Refusal::new(code, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_checks_the_bytes_it_reads_and_honours_stop_before_decoding() {
        let query = ReferenceQuery {
            coded_offset: 0,
            selection: LayerDecodeSelection::Default,
            generation: 1,
        };
        let source = SourceDigest {
            sha256: "0".repeat(64),
            bytes: 4,
        };
        for (stop, bytes, expected) in [
            (false, 4, AnalysisFailure::SourceChanged),
            (true, 4, AnalysisFailure::Cancelled),
            (false, u64::MAX, AnalysisFailure::LimitReached),
        ] {
            let digest = SourceDigest {
                bytes,
                ..source.clone()
            };
            let answer = preview(&b"DKIF"[..], query, digest, &|| stop);
            assert_eq!(answer.err().map(|e| e.code), Some(expected));
        }
    }
}
