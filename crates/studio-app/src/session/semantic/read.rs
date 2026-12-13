// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One inspect process per selection, shared by its header pages.
//! Non-progressive opens and queued evidence requests use the inspect
//! scheduler's FIFO order. Scan and document IDs are local to this process.

use studio_domain::analysis::{AnalysisFailure, ExpectedFile};
use studio_domain::compare::headers::{
    HEADER_SCHEMA, HeaderMatch, HeaderQuery, HeaderReport, HeaderSource,
};
use studio_domain::compare::regions::{RegionKind, RegionRequest};
use studio_domain::compare::{ComparisonSession, Reference, Side};
use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Envelope, Event, PROTOCOL_VERSION};
use studio_domain::syntax::SYNTAX_SCHEMA;

use super::{Evidence, Selection};
use crate::engine::Worker;

pub(super) enum Failure {
    Changed(Option<Side>, Option<WirePath>),
    Failed(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

const INVALID: &str = "The reply does not match the selected evidence. Inspect the pair again.";

pub(super) struct Reader {
    pub selection: Selection,
    query: HeaderQuery,
    next: u64,
    evidence: Option<Evidence>,
    regions: Option<RegionRequest>,
    left: Option<Envelope<Event>>,
}

fn send(worker: &mut Worker, id: u64, command: Command) -> Result<(), String> {
    worker
        .send(id, command)
        .map_err(|why| format!("Cannot send the inspection request. {why}"))
}

impl Reader {
    pub fn start(
        worker: &mut Worker,
        pair: &ComparisonSession,
        selection: Selection,
    ) -> Result<Self, String> {
        let Reference::Stream(a) = &pair.setup.a else {
            return Err("Choose two AV2 streams.".into());
        };
        let source = |side: Side, document| -> Result<_, String> {
            let digest = pair
                .facts(side)
                .digest
                .clone()
                .ok_or("Read both streams again.")?;
            Ok(HeaderSource {
                document,
                scan: document + 2,
                digest,
            })
        };
        let (anchor, output) = if let Some(index) = selection.position.a {
            (Side::A, index)
        } else {
            (Side::B, selection.position.b.ok_or("Select an output.")?)
        };
        let query = HeaderQuery {
            schema: HEADER_SCHEMA,
            identity_schema: IDENTITY_SCHEMA,
            syntax_schema: SYNTAX_SCHEMA,
            codec_revision: pair.codec_revision.clone(),
            setup: pair.setup.clone(),
            a: source(Side::A, 1)?,
            b: source(Side::B, 2)?,
            anchor,
            output,
            role: selection.role,
            first: selection.first,
        };
        for (src, input) in [(&query.a, a), (&query.b, &pair.setup.b)] {
            send(
                worker,
                src.document,
                Command::AnalysisOpen {
                    document: src.document,
                    source: input.path.clone(),
                    expected: Some(ExpectedFile::Size {
                        len: src.digest.bytes,
                    }),
                },
            )?;
        }
        Ok(Self {
            selection,
            query,
            next: 1,
            evidence: None,
            regions: None,
            left: None,
        })
    }

    fn request_headers(&self, worker: &mut Worker) -> Result<(), String> {
        send(
            worker,
            self.next,
            Command::CompareHeaders {
                query: Box::new(self.query.clone()),
            },
        )
    }

    pub fn page(&mut self, worker: &mut Worker, selection: Selection) -> Result<(), String> {
        self.selection = selection;
        self.query.first = selection.first;
        self.request_headers(worker)
    }

    fn header(&self, report: &HeaderReport) -> bool {
        let q = &self.query;
        let pos = self.selection.position;
        let Reference::Stream(a) = &q.setup.a else {
            return false;
        };
        report.schema == q.schema
            && report.codec_revision == q.codec_revision
            && report.grain == q.setup.grain
            && report.basis == q.setup.basis
            && report.role == q.role
            && report.first == q.first
            && report.sources[0] == q.a
            && report.sources[1] == q.b
            && [
                (&report.a, pos.a, &q.a, a.selection),
                (&report.b, pos.b, &q.b, q.setup.b.selection),
            ]
            .into_iter()
            .all(|(item, index, source, selection)| match (item, index) {
                (None, None) => true,
                (Some(h), Some(i)) => {
                    h.selection == selection
                        && h.entry.output_ordinal == Some(i)
                        && h.syntax.schema_version == q.syntax_schema
                        && report.role.offset(&h.entry) == Some(h.obu.header.offset)
                        && h.obu.header.offset < source.digest.bytes
                }
                _ => false,
            })
            && matches!(
                (&report.result, pos.is_matched()),
                (HeaderMatch::Matched { .. }, true)
                    | (HeaderMatch::Unmatched | HeaderMatch::Ambiguous(_), false)
            )
    }

    pub fn accept(
        &mut self,
        worker: &mut Worker,
        pair: &ComparisonSession,
        event: Envelope<Event>,
    ) -> Result<Option<Evidence>, Failure> {
        let id = self.next;
        if event.request_id != id || event.protocol_version != PROTOCOL_VERSION {
            return Err(INVALID.to_owned().into());
        }
        self.next += 1;
        let q = &self.query;
        let (src, side) = if matches!(id, 1 | 3 | 6 | 8) {
            (&q.a, Side::A)
        } else {
            (&q.b, Side::B)
        };
        let Reference::Stream(a) = &pair.setup.a else {
            return Err(INVALID.to_owned().into());
        };
        let stream = if side == Side::A { a } else { &pair.setup.b };
        match event.body {
            Event::AnalysisChanged { file, .. }
            | Event::AnalysisFailed {
                code: AnalysisFailure::SourceChanged | AnalysisFailure::Missing,
                file,
                ..
            } => {
                return Err(Failure::Changed(Some(side), file));
            }
            Event::HeaderComparisonFailed {
                code: AnalysisFailure::SourceChanged,
                ..
            } => return Err(Failure::Changed(None, None)),
            Event::AnalysisFailed { message, .. }
            | Event::HeaderComparisonFailed { message, .. }
            | Event::Error { message, .. } => return Err(message.into()),
            Event::AnalysisOpened {
                document,
                summary,
                file,
            } if id <= 2 && document == src.document => {
                if summary.digest.as_deref() != Some(&src.digest) {
                    return Err(Failure::Changed(Some(side), file));
                }
                send(
                    worker,
                    src.scan,
                    Command::AnalysisIdentityScan {
                        document,
                        selection: stream.selection,
                        grain: q.setup.grain,
                    },
                )?;
            }
            Event::AnalysisIdentityScanned { document, summary }
                if id == src.scan && document == src.document =>
            {
                if summary.completion != IdentityCompletion::Complete || !summary.matches_structure
                {
                    return Err(
                        "The identity scan is incomplete. Studio cannot match the outputs."
                            .to_owned()
                            .into(),
                    );
                }
                if summary.digest.as_ref() != Some(&src.digest) {
                    return Err(Failure::Changed(Some(side), None));
                }
                if id == 4 {
                    self.request_headers(worker)?;
                }
            }
            Event::HeadersCompared { report }
                if (id == 5
                    || (id > 5 && self.selection.area.is_none())
                    || id == if self.selection.cells { 10 } else { 8 })
                    && self.header(&report) =>
            {
                if let Some(result) = self.evidence.take() {
                    if result.headers != *report || result.regions.is_none() {
                        return Err(INVALID.to_owned().into());
                    }
                    return Ok(Some(result));
                }
                return self.read_regions(worker, pair, *report);
            }
            Event::AnalysisBlocksReady { .. }
                if self.selection.area.is_some() && matches!(id, 6 | 8) =>
            {
                self.left = Some(event);
            }
            Event::AnalysisBlocksReady { .. } if matches!(id, 7 | 9) => {
                self.finish(worker, event)?;
            }
            _ => return Err(INVALID.to_owned().into()),
        }
        Ok(None)
    }

    fn read_regions(
        &mut self,
        worker: &mut Worker,
        pair: &ComparisonSession,
        report: HeaderReport,
    ) -> Result<Option<Evidence>, Failure> {
        let evidence = Evidence {
            headers: report,
            regions: None,
            cells: None,
        };
        let Some(area) = self.selection.area else {
            return Ok(Some(evidence));
        };
        let kind = if area.transforms {
            RegionKind::Transforms
        } else {
            RegionKind::Blocks
        };
        let request = RegionRequest::new(
            pair,
            &evidence.headers,
            self.selection.position,
            area.rect,
            area.plane,
            kind,
        )
        .map_err(|e| e.to_string())?;
        let [left, right] = request.commands();
        send(worker, 6, left)?;
        send(worker, 7, right)?;
        self.regions = Some(request);
        self.evidence = Some(evidence);
        Ok(None)
    }

    fn finish(&mut self, worker: &mut Worker, event: Envelope<Event>) -> Result<(), String> {
        let mut result = self.evidence.take().ok_or(INVALID)?;
        let events = [self.left.take().ok_or(INVALID)?, event];
        let sources = &result.headers.sources;
        let row = self.selection.row as usize;
        if let Some(regions) = &result.regions {
            let request = regions.coefficients(row).map_err(|e| e.to_string())?;
            result.cells = Some(
                request
                    .compare(sources, [8, 9], events, || false)
                    .map_err(|e| e.to_string())?,
            );
        } else {
            let request = self.regions.take().ok_or(INVALID)?;
            let map = request
                .compare(sources, [6, 7], events, || false)
                .map_err(|e| e.to_string())?;
            if self.selection.cells {
                let [a, b] = map.coefficients(row).map_err(|e| e.to_string())?.commands();
                send(worker, 8, a)?;
                send(worker, 9, b)?;
                result.regions = Some(map);
                self.evidence = Some(result);
                return Ok(());
            }
            result.regions = Some(map);
        }
        // The block requests check the held documents. Repeat the bounded
        // header query to also verify both original paths after the last read.
        self.evidence = Some(result);
        self.request_headers(worker)
    }
}
