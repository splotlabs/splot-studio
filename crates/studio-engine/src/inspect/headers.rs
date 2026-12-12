// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compare one output using two existing, independently verified identity scans.

mod fields;

use std::io::Write;

use studio_domain::analysis::{AnalysisFailure, Element, LocateTarget, RowFilter};
use studio_domain::compare::headers::{
    HEADER_SCHEMA, HeaderEvidence, HeaderMatch, HeaderQuery, HeaderReport, HeaderRole, HeaderSource,
};
use studio_domain::compare::{
    AlignmentBasis, AlignmentRefusal, Clock, ComparisonSession, DescribeInput, Side, SideFacts,
};
use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion};
use studio_domain::protocol::Event;
use studio_domain::syntax::{SYNTAX_SCHEMA, SyntaxEvent};
use studio_domain::timeline::TimelineView;

use super::{Document, Pending, Refusal, Scheduler, unknown_document};
use crate::source;

fn invalid(message: &str) -> Refusal {
    Refusal::new(AnalysisFailure::InvalidRequest, message)
}

pub(super) fn cancelled() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "The header comparison stopped.")
}

impl<W: Write + Send> Scheduler<'_, '_, W> {
    pub(super) fn compare_headers(&mut self, id: u64, query: &HeaderQuery) {
        let operation = Pending::Headers(id);
        let shared = self.shared;
        let result = self.headers(query, &|| shared.cancelled(operation));
        let mut ledger = shared.ledger();
        let result = if ledger.is_cancelled(operation) {
            Err(cancelled())
        } else {
            result
        };
        ledger.settle(operation);
        if !shared.stopped() {
            shared.send(
                id,
                match result {
                    Ok(report) => Event::HeadersCompared {
                        report: Box::new(report),
                    },
                    Err(Refusal { code, message, .. }) => {
                        Event::HeaderComparisonFailed { code, message }
                    }
                },
            );
        }
    }

    fn header_document(&mut self, source: &HeaderSource) -> Result<&mut Document, Refusal> {
        let at = self
            .document_index(source.document)
            .ok_or_else(|| unknown_document(source.document))?;
        Ok(self.documents[at].1.document_mut())
    }

    fn headers(
        &mut self,
        q: &HeaderQuery,
        stop: &dyn Fn() -> bool,
    ) -> Result<HeaderReport, Refusal> {
        if q.schema != HEADER_SCHEMA
            || q.syntax_schema != SYNTAX_SCHEMA
            || q.identity_schema != IDENTITY_SCHEMA
            || q.codec_revision != env!("SPLOT_CODEC_REVISION")
        {
            return Err(invalid(
                "Read both streams with the current codec and evidence schemas.",
            ));
        }
        let a = facts(self.header_document(&q.a)?, q, Side::A, &q.a, stop)?;
        let b = facts(self.header_document(&q.b)?, q, Side::B, &q.b, stop)?;
        let session =
            ComparisonSession::resolve(q.setup.clone(), q.codec_revision.clone(), a, b)
                .map_err(|error| Refusal::new(AnalysisFailure::Unsupported, error.to_string()))?;
        if q.output >= session.outputs(q.anchor) {
            return Err(invalid("Select an output in the indexed range."));
        }
        let (partner, ambiguous) = match session.alignment() {
            Ok(mapping) => (mapping.partner(q.anchor, q.output), None),
            Err(AlignmentRefusal::Disjoint) => (None, None),
            Err(why) => (None, Some(why.to_string())),
        };
        let (left, right) = match q.anchor {
            Side::A => (Some(q.output), partner),
            Side::B => (partner, Some(q.output)),
        };
        let a = left
            .map(|output| read(self.header_document(&q.a)?, &q.a, output, q.role, stop))
            .transpose()?;
        let b = right
            .map(|output| read(self.header_document(&q.b)?, &q.b, output, q.role, stop))
            .transpose()?;
        let result = match (&a, &b) {
            (Some(a), Some(b)) => fields::compare(a, b, q.first, stop)?,
            _ if q.first != 0 => return Err(invalid("An unpaired output has no field pages.")),
            _ => ambiguous.map_or(HeaderMatch::Unmatched, HeaderMatch::Ambiguous),
        };
        // Recheck both held handles and the original path aliases after the last read.
        for (src, side) in [(&q.a, Side::A), (&q.b, Side::B)] {
            let input = session
                .setup
                .describe(side)
                .map_err(|_| invalid("Select two AV2 streams."))?;
            let file = self.header_document(src)?.verified_path()?;
            source::still_names(input.path(), Some(&file))
                .map_err(|_| Refusal::new(AnalysisFailure::SourceChanged, source::RETARGETED))?;
        }
        Ok(HeaderReport {
            schema: HEADER_SCHEMA,
            codec_revision: q.codec_revision.clone(),
            sources: [q.a.clone(), q.b.clone()],
            grain: q.setup.grain,
            basis: q.setup.basis,
            role: q.role,
            a: a.map(|h| h.0),
            b: b.map(|h| h.0),
            first: q.first,
            result,
        })
    }
}

fn facts(
    doc: &Document,
    q: &HeaderQuery,
    side: Side,
    src: &HeaderSource,
    stop: &dyn Fn() -> bool,
) -> Result<SideFacts, Refusal> {
    if stop() {
        return Err(cancelled());
    }
    let Ok(DescribeInput::Stream { path, selection }) = q.setup.describe(side) else {
        return Err(invalid("Select two AV2 streams."));
    };
    let file = doc.verified_path()?;
    source::still_names(&path, Some(&file))
        .map_err(|_| Refusal::new(AnalysisFailure::SourceChanged, source::RETARGETED))?;
    let summary = doc.identity_summary(src.scan)?;
    if summary.schema != q.identity_schema
        || summary.codec_revision != q.codec_revision
        || summary.selection != selection
        || summary.grain != q.setup.grain
    {
        return Err(invalid(
            "Select identity scans with the same codec, layers and grain policy as the comparison.",
        ));
    }
    if !matches!(summary.completion, IdentityCompletion::Complete) || !summary.matches_structure {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "Complete both source and identity scans before comparing headers.",
        ));
    }
    if summary.digest.as_ref() != Some(&src.digest)
        || doc.summary().digest.as_deref() != Some(&src.digest)
        || summary.fingerprint.len != src.digest.bytes
    {
        return Err(Refusal::new(
            AnalysisFailure::SourceChanged,
            "The scan does not match the selected source.",
        ));
    }
    let clock = if q.setup.basis == AlignmentBasis::Timestamps {
        doc.identity_index(src.scan)?
            .comparison_clock(doc.summary().ivf_header, stop)?
    } else {
        Clock::Absent
    };
    Ok(SideFacts {
        fingerprint: summary.fingerprint,
        digest: summary.digest,
        outputs: Some(summary.outputs),
        clock,
        file: Some(file),
        domain: None,
        operating_points: Vec::new(),
        y4m_header_proof: None,
    })
}

type Observed = (HeaderEvidence, Vec<SyntaxEvent>);

fn read(
    doc: &mut Document,
    src: &HeaderSource,
    output: u64,
    role: HeaderRole,
    stop: &dyn Fn() -> bool,
) -> Result<Observed, Refusal> {
    if stop() {
        return Err(cancelled());
    }
    let timeline = doc.timeline(src.scan, TimelineView::Output, output, 1, 1)?;
    let entry = timeline
        .buckets
        .first()
        .and_then(|b| b.entry)
        .filter(|e| timeline.verified && e.output_ordinal == Some(output))
        .ok_or_else(|| invalid("The output has no verified coded frame."))?;
    let offset = role
        .offset(&entry)
        .ok_or_else(|| invalid("The selected header is unavailable."))?;
    let (_, row) = doc.locate(RowFilter::default(), LocateTarget::Offset { offset })?;
    let Element::Obu { obu } = row.element else {
        return Err(invalid("The frame location has no indexed OBU."));
    };
    if obu.header.offset != offset {
        return Err(invalid("The decoder location is outside the OBU header."));
    }
    let trace = doc.observe_syntax(row.index)?;
    Ok((
        HeaderEvidence {
            selection: timeline.decode_selection,
            entry,
            element: row.index,
            obu,
            syntax: trace.summary,
        },
        trace.events,
    ))
}

#[cfg(test)]
mod tests;
