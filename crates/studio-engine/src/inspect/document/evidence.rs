// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Evidence retained for one generation of an open source.

use std::fs::File;

use serde::Serialize;
use splot_core::annexb::ObuEnvelope;
use splot_core::span::ByteOffset;
use splot_parser::Parser;
use studio_domain::analysis::{
    AnalysisFailure, Element, Framing, MAX_PAGE_ELEMENTS, ObuFact, SourceDigest,
};
use studio_domain::analysis::{LocateTarget, RowFilter};
use studio_domain::identity::{IdentityKind, IdentityPage, IdentitySummary};
use studio_domain::layers::{LayerDecodeSelection, LayerEvidence, LayerRow};
use studio_domain::preview::GrainPolicy;
use studio_domain::statistics::StatisticsQuery;
use studio_domain::syntax::{SyntaxEvent, SyntaxEvidence, SyntaxSummary};
use studio_domain::timeline::{TimelinePage, TimelineSelection, TimelineTarget, TimelineView};
use studio_domain::validation::{
    Finding, ValidationEvidence, ValidationSettings, ValidationSummary,
};

use super::{Document, Index, Item, PAGE_BUDGET, Refusal, Seek, SeekFrom, read_file_range};
use crate::inspect::{
    ValidationResult, buffer, identity::IdentityIndex, layers, syntax, validation,
};
use crate::output::FileId;

#[derive(Debug, Default)]
pub(super) struct Evidence {
    buffer_request: Option<u64>,
    buffer: Option<Box<buffer::Index>>,
    layer_request: u64,
    layer_rows: Option<Vec<LayerRow>>,
    trace: Option<(u64, u64, Vec<SyntaxEvent>)>,
    report: Option<(u64, Vec<Finding>)>,
    identity: Option<(u64, IdentityIndex)>,
    statistics: Option<crate::inspect::statistics::Index>,
}

pub(in crate::inspect) struct EvidencePage<T> {
    pub total: u64,
    pub entries: Vec<T>,
}

pub(in crate::inspect) struct Structure(Index);

impl Structure {
    pub(in crate::inspect) fn obu(&self, offset: u64) -> Result<ObuFact, Refusal> {
        let target = LocateTarget::Offset { offset };
        match self.0.locate(RowFilter::default(), target)?.1.element {
            Element::Obu { obu } => Ok(obu),
            _ => Err(invalid("The structure has no OBU at this offset.")),
        }
    }
}

/// Reads the syntax of one indexed OBU from a file of `len` bytes. `parser` has
/// the state of the stream before the OBU. Only a frame header needs that state.
pub(in crate::inspect) fn observe(
    parser: &mut Parser,
    file: &mut File,
    len: u64,
    obu: &ObuFact,
) -> Result<SyntaxEvidence, Refusal> {
    let bytes = read_obu(file, len, obu.obu.offset, obu.obu.len)?;
    Ok(syntax::observe(parser, obu, &bytes))
}

/// Reads an OBU up to the byte budget of the syntax reader.
fn read_obu(file: &mut File, len: u64, offset: u64, size: u64) -> Result<Vec<u8>, Refusal> {
    let read = u32::try_from(size.min(syntax::MAX_OBU_BYTES))
        .map_err(|_| invalid("The OBU size is out of range."))?;
    read_file_range(file, len, offset, read)
}

impl Document {
    pub(in crate::inspect) fn begin_buffer(&mut self, pass: u64) -> Result<(), Refusal> {
        if self
            .evidence
            .buffer_request
            .is_some_and(|last| pass <= last)
        {
            return Err(invalid("Use a new buffer analysis request ID."));
        }
        self.evidence.buffer_request = Some(pass);
        self.evidence.buffer = None;
        Ok(())
    }

    pub(in crate::inspect) fn keep_buffer(&mut self, index: Box<buffer::Index>) {
        self.evidence.buffer = Some(index);
    }

    pub(in crate::inspect) fn buffer_page(
        &self,
        pass: u64,
        first: u32,
    ) -> Result<studio_domain::protocol::Event, Refusal> {
        self.check()?;
        self.evidence
            .buffer
            .as_ref()
            .filter(|index| index.pass == pass)
            .ok_or_else(|| invalid("The buffer analysis is no longer available."))?
            .answer(self, first)
    }

    pub(in crate::inspect) fn prepare_layers(
        &mut self,
        request: u64,
        element: u64,
        selection: LayerDecodeSelection,
    ) -> Result<(File, layers::Query), Refusal> {
        if request <= self.evidence.layer_request {
            return Err(invalid("Use a new layer inspection request ID."));
        }
        let (_, row) = self.locate(
            RowFilter::default(),
            LocateTarget::Element { index: element },
        )?;
        let Element::Obu { obu } = row.element else {
            return Err(invalid("Select an indexed OBU for layer inspection."));
        };
        let file = self.open_evidence_source()?;
        self.evidence.layer_request = request;
        self.evidence.layer_rows = None;
        Ok((
            file,
            layers::Query {
                element,
                offset: obu.header.offset,
                source_len: self.summary.fingerprint.len,
                selection,
            },
        ))
    }

    pub(in crate::inspect) fn complete_layers(
        &mut self,
        request: u64,
        result: Result<layers::Report, Refusal>,
    ) -> Result<(LayerEvidence, u64), Refusal> {
        self.check()?;
        if request != self.evidence.layer_request {
            return Err(invalid("The layer inspection was superseded."));
        }
        let (summary, rows) = result?;
        let total = rows.len() as u64;
        self.evidence.layer_rows = Some(rows);
        Ok((summary, total))
    }

    pub(in crate::inspect) fn layer_page(
        &self,
        inspection: u64,
        first: u64,
        count: u32,
    ) -> Result<EvidencePage<LayerRow>, Refusal> {
        self.check()?;
        let rows = self
            .evidence
            .layer_rows
            .as_deref()
            .filter(|_| inspection == self.evidence.layer_request)
            .ok_or_else(|| invalid("The requested layer inspection is unavailable."))?;
        page(rows, first, count)
    }

    pub(in crate::inspect) fn syntax(
        &mut self,
        request: u64,
        element: u64,
    ) -> Result<(SyntaxSummary, u64), Refusal> {
        self.check()?;
        if self
            .evidence
            .trace
            .as_ref()
            .is_some_and(|(id, ..)| request <= *id)
        {
            return Err(invalid(
                "Use a request ID greater than the last syntax request ID.",
            ));
        }
        let trace = self.observe_syntax(element)?;
        let total = trace.events.len() as u64;
        self.evidence.trace = Some((request, element, trace.events));
        Ok((trace.summary, total))
    }

    // Comparison must leave the current inspector's trace and page IDs intact.
    pub(in crate::inspect) fn observe_syntax(
        &mut self,
        element: u64,
    ) -> Result<SyntaxEvidence, Refusal> {
        self.check()?;
        let index = usize::try_from(element).unwrap_or(usize::MAX);
        let entry = self.index.item(index)?;
        let Some(Element::Obu { obu }) = entry.as_ref().map(Item::element) else {
            return Err(invalid("Select an indexed OBU for syntax observation."));
        };
        let mut parser = match entry {
            Some(Item::Obu { header, .. }) if header.obu_type.is_frame_bearing() => {
                self.replay(index)?
            }
            _ => Parser::new(),
        };
        let len = self.summary.fingerprint.len;
        let trace = observe(&mut parser, &mut self.file, len, &obu);
        self.check()?;
        trace
    }

    /// The stream state before the indexed element, which a frame header needs.
    // shortcut: this reads from the start of the file, about 0.3 s for 2 GB. Start at the
    // last closed-loop key frame if longer streams need it.
    pub(in crate::inspect) fn replay(&mut self, element: usize) -> Result<Parser, Refusal> {
        let mut parser = Parser::new();
        parser.accept_invalid_payload_ends();
        for at in 0..element {
            match self.index.item(at)? {
                // An IVF record ends its last temporal unit, also without a delimiter.
                Some(Item::Packet { .. }) => {
                    parser.end_temporal_unit();
                }
                Some(Item::Obu {
                    offset,
                    size,
                    header,
                    ..
                }) => {
                    let len = self.summary.fingerprint.len;
                    let bytes = read_obu(&mut self.file, len, offset, u64::from(size))?;
                    let Some(payload) = bytes.get(usize::from(header.header_size_bytes)..) else {
                        continue;
                    };
                    parser.observe(&ObuEnvelope {
                        offset: ByteOffset::new(offset),
                        size,
                        header,
                        payload,
                    });
                }
                _ => {}
            }
        }
        Ok(parser)
    }

    /// The framing of a complete scan, for a thread that reads the file itself.
    pub(in crate::inspect) fn structure(&self) -> Structure {
        Structure(self.index.clone())
    }

    pub(in crate::inspect) fn syntax_page(
        &self,
        request: u64,
        first: u64,
        count: u32,
    ) -> Result<(u64, EvidencePage<SyntaxEvent>), Refusal> {
        self.check()?;
        let Some((id, element, events)) = &self.evidence.trace else {
            return Err(invalid(
                "Collect a syntax trace before requesting its events.",
            ));
        };
        if request != *id {
            return Err(invalid(
                "The requested syntax trace is no longer available.",
            ));
        }
        Ok((*element, page(events, first, count)?))
    }

    pub(in crate::inspect) fn prepare_replay(
        &self,
        coded_offset: u64,
    ) -> Result<(File, u64), Refusal> {
        self.check()?;
        let Some(limit) = self.summary.digest.as_deref().map(|digest| digest.bytes) else {
            return Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "Decoder replay needs an indexed source prefix.",
            ));
        };
        if coded_offset >= limit {
            return Err(invalid(
                "The coded offset is outside the indexed source prefix.",
            ));
        }
        Ok((self.open_evidence_source()?, limit))
    }

    /// An offset in the last temporal unit from which a decoder can decode the
    /// coded frame, or 0 for the start of the stream.
    pub(in crate::inspect) fn start_before(&self, coded_offset: u64) -> u64 {
        self.evidence
            .identity
            .as_ref()
            .map_or(0, |(_, index)| index.start_before(coded_offset))
    }

    pub(in crate::inspect) fn verify_replay(&self) -> Result<(), Refusal> {
        self.check()
    }

    pub(in crate::inspect) fn prepare_validation(&self, request: u64) -> Result<File, Refusal> {
        self.check()?;
        if self
            .evidence
            .report
            .as_ref()
            .is_some_and(|(id, _)| request <= *id)
        {
            return Err(invalid(
                "Use a request ID greater than the last validation request ID.",
            ));
        }
        self.open_evidence_source()
    }

    pub(in crate::inspect) fn open_evidence_source(&self) -> Result<File, Refusal> {
        self.check()?;
        self.require_av2()?;
        let opened = crate::source::open_verified(&self.path);
        self.check()?;
        let file = opened.map_err(|error| {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot open the source. {error}"),
            )
        })?;
        let id = FileId::of_file(&file, &self.path).map_err(|error| {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot identify the source. {error}"),
            )
        })?;
        if id != self.id {
            return Err(Refusal::new(
                AnalysisFailure::SourceChanged,
                "The source changed before the evidence pass started.",
            ));
        }
        Ok(file)
    }

    pub(in crate::inspect) fn begin_identity(
        &mut self,
        request: u64,
        grain: GrainPolicy,
        selection: LayerDecodeSelection,
    ) -> Result<IdentityIndex, Refusal> {
        if self
            .evidence
            .identity
            .as_ref()
            .is_some_and(|(id, _)| request <= *id)
        {
            return Err(invalid(
                "Use a request ID greater than the last identity scan request ID.",
            ));
        }
        let index = IdentityIndex::new(grain, self.summary.fingerprint, selection)?;
        self.evidence.statistics = None;
        self.evidence.identity = Some((request, index.clone()));
        Ok(index)
    }

    pub(in crate::inspect) fn drop_identity(&mut self, request: u64) {
        if self
            .evidence
            .identity
            .as_ref()
            .is_some_and(|(id, _)| request == *id)
        {
            self.evidence.identity = None;
        }
    }

    pub(in crate::inspect) fn keep_statistics(&mut self, index: crate::inspect::statistics::Index) {
        self.evidence.statistics = Some(index);
    }

    pub(in crate::inspect) fn take_statistics(
        &mut self,
    ) -> Option<crate::inspect::statistics::Index> {
        self.evidence.statistics.take()
    }

    /// Frees the results whose size depends on the stream.
    pub(in crate::inspect) fn release_results(&mut self) {
        self.evidence.statistics = None;
        self.evidence.report = None;
    }

    /// The last statistics job, if it has this ID and query.
    pub(in crate::inspect) fn statistics(
        &self,
        job: u64,
        query: Option<&StatisticsQuery>,
    ) -> Result<&crate::inspect::statistics::Index, Refusal> {
        self.evidence
            .statistics
            .as_ref()
            .filter(|index| index.job == job && query.is_none_or(|query| *index.query == *query))
            .ok_or_else(|| invalid("The statistics results are no longer available."))
    }

    pub(in crate::inspect) fn identity_index(
        &self,
        request: u64,
    ) -> Result<&IdentityIndex, Refusal> {
        self.check()?;
        match &self.evidence.identity {
            Some((id, index)) if *id == request => Ok(index),
            _ => Err(invalid("The requested identity scan is unavailable.")),
        }
    }

    pub(in crate::inspect) fn complete_identity(
        &mut self,
        request: u64,
        result: Result<(), Refusal>,
    ) -> Result<IdentitySummary, Refusal> {
        self.check()?;
        if let Err(error) = result {
            self.drop_identity(request);
            return Err(error);
        }
        self.identity_summary(request)
    }

    pub(in crate::inspect) fn identity_summary(
        &self,
        request: u64,
    ) -> Result<IdentitySummary, Refusal> {
        let mut summary = self.identity_index(request)?.summary();
        self.verify_identity(&mut summary)?;
        Ok(summary)
    }

    pub(in crate::inspect) fn identity_page(
        &self,
        request: u64,
        kind: IdentityKind,
        first: u64,
        count: u32,
    ) -> Result<IdentityPage, Refusal> {
        let mut page = self.identity_index(request)?.page(kind, first, count)?;
        self.check()?;
        self.verify_identity(&mut page.summary)?;
        Ok(page)
    }

    pub(in crate::inspect) fn timeline(
        &self,
        request: u64,
        view: TimelineView,
        first: u64,
        limit: u64,
        buckets: u32,
    ) -> Result<TimelinePage, Refusal> {
        let index = self.identity_index(request)?;
        let page = index.timeline(self.summary.ivf_header, view, first, limit, buckets);
        self.check()?;
        let mut summary = index.summary();
        self.verify_identity(&mut summary)?;
        let mut page = page?;
        page.verified = summary.matches_structure && page.complete;
        Ok(page)
    }

    pub(in crate::inspect) fn timeline_locate(
        &self,
        request: u64,
        target: TimelineTarget,
    ) -> Result<TimelineSelection, Refusal> {
        let index = self.identity_index(request)?;
        let selection = index.timeline_locate(self.summary.ivf_header, target);
        self.check()?;
        self.verify_identity(&mut index.summary())?;
        selection
    }

    fn verify_identity(&self, summary: &mut IdentitySummary) -> Result<(), Refusal> {
        let Some((structure, decoded)) =
            self.summary.digest.as_deref().zip(summary.digest.as_ref())
        else {
            return Ok(());
        };
        if structure.bytes == decoded.bytes {
            if structure != decoded {
                return Err(Refusal::new(
                    AnalysisFailure::SourceChanged,
                    "The source bytes changed between structure and identity scans.",
                ));
            }
            summary.matches_structure = decoded.bytes == self.summary.fingerprint.len;
        }
        Ok(())
    }

    pub(in crate::inspect) fn complete_validation(
        &mut self,
        request: u64,
        result: ValidationResult,
    ) -> Result<(ValidationSummary, u64), Refusal> {
        self.check()?;
        let (report, _) = self.enrich_validation(result?)?;
        let total = report.findings.len() as u64;
        self.evidence.report = Some((request, report.findings));
        Ok((report.summary, total))
    }

    pub(in crate::inspect) fn collect_validation(
        &mut self,
        settings: &ValidationSettings,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(ValidationEvidence, SourceDigest), Refusal> {
        self.check()?;
        self.validate_source(settings, cancelled)
    }

    fn require_av2(&self) -> Result<(), Refusal> {
        if self
            .summary
            .ivf_header
            .as_ref()
            .is_some_and(|header| header.fourcc != *b"AV02")
        {
            return Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "Validation requires an AV2 source.",
            ));
        }
        Ok(())
    }

    fn validate_source(
        &mut self,
        settings: &ValidationSettings,
        cancelled: &dyn Fn() -> bool,
    ) -> ValidationResult {
        self.require_av2()?;
        let result = self
            .file
            .seek(SeekFrom::Start(0))
            .map_err(|error| {
                Refusal::new(
                    AnalysisFailure::Io,
                    format!("Cannot read the file from the start. {error}"),
                )
            })
            .and_then(|_| validation::validate(&mut self.file, settings, cancelled));
        self.check()?;
        self.enrich_validation(result?)
    }

    fn enrich_validation(
        &self,
        (mut report, digest): (ValidationEvidence, SourceDigest),
    ) -> ValidationResult {
        let Some(indexed) = self
            .summary
            .digest
            .as_deref()
            .filter(|indexed| indexed.bytes == digest.bytes)
        else {
            report.summary.scope.push_str(
                " Inspection and validation read different byte ranges. Derived stream offsets and layer IDs are unavailable.",
            );
            return Ok((report, digest));
        };
        if indexed != &digest {
            return Err(Refusal::new(
                AnalysisFailure::SourceChanged,
                "The source bytes changed between inspection and validation.",
            ));
        }
        for finding in &mut report.findings {
            if let Some(byte) = finding.file_offset {
                let index = &self.index;
                let item = match index.preceding(byte)? {
                    Some(at) => index.item(at)?,
                    None => None,
                };
                let (stream, layer) = item_location(item.as_ref(), byte);
                finding.stream_offset = if self.summary.framing == Framing::AnnexB {
                    (byte < self.summary.fingerprint.len).then_some(byte)
                } else {
                    stream
                };
                finding.extended_layer_id = layer;
            }
        }
        Ok((report, digest))
    }

    pub(in crate::inspect) fn findings(
        &self,
        request: u64,
        first: u64,
        count: u32,
    ) -> Result<EvidencePage<Finding>, Refusal> {
        self.check()?;
        let Some((id, findings)) = &self.evidence.report else {
            return Err(invalid("Run a validation before requesting its findings."));
        };
        if request != *id {
            return Err(invalid(
                "The requested validation report is no longer available.",
            ));
        }
        page(findings, first, count)
    }
}

#[cfg(test)]
fn indexed_location(items: &[Item], byte: u64) -> (Option<u64>, Option<u8>) {
    let end = items.partition_point(|item| item.start() <= byte);
    item_location(items[..end].last(), byte)
}

fn item_location(item: Option<&Item>, byte: u64) -> (Option<u64>, Option<u8>) {
    let Some(item) = item.filter(|item| byte < item.end()) else {
        return (None, None);
    };
    match item {
        Item::Obu {
            prefix,
            offset,
            header,
            stream_offset,
            ..
        } => (
            stream_offset.checked_add(byte - prefix),
            (byte >= *offset).then(|| header.extended_layer_id.get()),
        ),
        Item::Unparsed {
            offset,
            stream_offset: Some(stream),
            ..
        } => (stream.checked_add(byte - offset), None),
        _ => (None, None),
    }
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::new(AnalysisFailure::InvalidRequest, message)
}

pub(in crate::inspect) fn page<T: Clone + Serialize>(
    entries: &[T],
    first: u64,
    count: u32,
) -> Result<EvidencePage<T>, Refusal> {
    page_with_budget(entries, first, count, PAGE_BUDGET)
}

pub(in crate::inspect) fn page_with_budget<T: Clone + Serialize>(
    entries: &[T],
    first: u64,
    count: u32,
    budget: usize,
) -> Result<EvidencePage<T>, Refusal> {
    let total = entries.len() as u64;
    if count == 0 || count > MAX_PAGE_ELEMENTS {
        return Err(invalid(format!(
            "Request 1 to {MAX_PAGE_ELEMENTS} entries per page."
        )));
    }
    let index = usize::try_from(first)
        .ok()
        .filter(|&index| index < entries.len() || (index == 0 && entries.is_empty()))
        .ok_or_else(|| {
            invalid(format!(
                "Entry {first} is outside the report of {total} entries."
            ))
        })?;
    let mut items = Vec::new();
    let mut remaining = budget;
    for item in entries[index..].iter().take(count as usize) {
        let encoded = serde_json::to_vec(item).map_err(|error| {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot encode report evidence. {error}"),
            )
        })?;
        // Reserve one byte for the comma between entries.
        let size = encoded.len() + 1;
        if size > remaining {
            if items.is_empty() {
                return Err(Refusal::new(
                    AnalysisFailure::LimitReached,
                    "The evidence entry exceeds the protocol message limit.",
                ));
            }
            break;
        }
        remaining -= size;
        items.push(item.clone());
    }
    Ok(EvidencePage {
        total,
        entries: items,
    })
}

#[cfg(test)]
mod tests {
    use super::{PAGE_BUDGET, indexed_location, page};
    use crate::inspect::document::Refusal;
    use splot_core::types::GLOBAL_XLAYER_ID;
    use studio_domain::analysis::{AnalysisFailure, MAX_PAGE_ELEMENTS};

    #[test]
    fn finding_coordinates_require_a_known_payload_byte() -> Result<(), Refusal> {
        let mut stream = b"DKIF\x00\x00\x20\x00AV02".to_vec();
        stream.resize(32, 0);
        // One IVF record: an extended OBU on layer 5, then unparsed bytes.
        stream.extend_from_slice(&5_u32.to_le_bytes());
        stream.extend_from_slice(&0_u64.to_le_bytes());
        stream.extend_from_slice(&[3, 0x9D, 0x45, 0x11, 0x80]);
        stream.extend_from_slice(&2_u32.to_le_bytes());
        stream.extend_from_slice(&1_u64.to_le_bytes());
        stream.extend_from_slice(&[1, 0x08]);
        // The next IVF record header ends early. These bytes are unclassified.
        stream.extend_from_slice(&[4, 0]);
        let scanned = super::super::scan(stream.as_slice(), stream.len() as u64, &|| false)?;

        assert_eq!(indexed_location(&scanned.items, 44), (Some(0), None));
        for byte in [45, 46, 47] {
            assert_eq!(
                indexed_location(&scanned.items, byte),
                (Some(byte - 44), Some(5))
            );
        }
        assert_eq!(indexed_location(&scanned.items, 48), (Some(4), None));
        assert_eq!(indexed_location(&scanned.items, 61), (Some(5), None));
        assert_eq!(
            indexed_location(&scanned.items, 62),
            (Some(6), Some(GLOBAL_XLAYER_ID.get()))
        );
        for byte in [0, 32, 49, 60, 63, 64, 65] {
            assert_eq!(indexed_location(&scanned.items, byte), (None, None));
        }
        Ok(())
    }

    #[test]
    fn pages_limit_bytes_after_json_escaping() -> Result<(), Refusal> {
        let quote_heavy = "\"".repeat(PAGE_BUDGET / 3);
        let entries = vec![quote_heavy; 3];
        let first = page(&entries, 0, MAX_PAGE_ELEMENTS)?;
        assert_eq!(first.total, 3);
        assert_eq!(first.entries.len(), 1);
        let second = page(&entries, 1, MAX_PAGE_ELEMENTS)?;
        assert_eq!(second.total, 3);
        assert_eq!(second.entries.len(), 1);
        let error = page(&["\"".repeat(PAGE_BUDGET)], 0, 1).err();
        assert!(error.is_some_and(|error| error.code == AnalysisFailure::LimitReached));
        Ok(())
    }
}
