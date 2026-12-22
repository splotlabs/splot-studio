// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Scoped decoder entropy observations for the inspection protocol.

use serde::{Deserialize, Serialize};

use super::{BlockId, BlockTransformId, MAX_LABEL_BYTES};

mod trace;
pub use trace::{EntropyComparison, EntropyTrace, MAX_ENTROPY_TRACE_BYTES, TraceDifference};

/// Supported Splot operation boundaries and syntax keys.
pub const ENTROPY_SCHEMA: u16 = 2;

/// Maximum number of entropy events in one replay and protocol reply.
/// A 128 × 128 block of 10-bit 4:4:4 noise at the finest quantizer has 65,403.
pub const MAX_ENTROPY_EVENTS: u32 = 64 * 1024;
/// Upper bound of the native size of one entropy event.
pub const MAX_ENTROPY_EVENT_BYTES: u32 = 192;
/// Maximum native capture bytes in one replay.
pub const MAX_ENTROPY_BYTES: u32 = MAX_ENTROPY_EVENTS * MAX_ENTROPY_EVENT_BYTES;
/// A CDF of eight symbols, the largest in AV2, has seven cutoffs.
pub(super) const MAX_CDF_CUTOFFS: usize = 7;
/// Number of units in one estimated bit.
pub const MICROBITS_PER_BIT: u32 = 1_000_000;

/// Exact owner of entropy observations in the coded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntropyScope {
    /// Observations in this coding block, including its transforms.
    Block(BlockId),
    /// Coefficient reads in this exact plane transform.
    Transform(BlockTransformId),
}

impl EntropyScope {
    /// Returns the coding block that owns this scope.
    #[must_use]
    pub const fn block(self) -> BlockId {
        match self {
            Self::Block(block) => block,
            Self::Transform(transform) => transform.block,
        }
    }

    pub(super) const fn is_valid(self) -> bool {
        self.block().coded.is_valid()
            && match self {
                Self::Block(_) => true,
                Self::Transform(id) => id.coded.is_valid(),
            }
    }
}

/// Coding operation observed in the tile entropy decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntropyCoding {
    /// A symbol read with a probability model.
    Cdf,
    /// One or more equiprobable binary reads.
    Bypass,
    /// A truncated unary value read with equiprobable bits.
    Unary,
}

/// Probability state at an operation boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropyCdf {
    /// Ascending cumulative cutoffs in Q15 units.
    #[serde(rename = "q15")]
    pub cutoffs_q15: Vec<u16>,
    /// Adaptation count at this boundary.
    #[serde(rename = "count")]
    pub adaptation_count: u8,
    /// Index in the AV2 adaptation rate table.
    #[serde(rename = "rate")]
    pub rate_index: u8,
    /// The read updates the row.
    pub updates: bool,
}

/// Logical decoder state. The cursor excludes implementation lookahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropyState {
    /// Normalized range.
    pub range: u16,
    /// Value in the active window.
    pub value: u16,
    /// Signed `SymbolMaxBits`. Padding makes this negative.
    #[serde(rename = "left")]
    pub max_bits: i64,
    /// Tile input position. Arithmetic reads do not own separate byte spans.
    #[serde(rename = "pos")]
    pub consumed_bits: u64,
}

impl EntropyState {
    fn valid(self, tile_bits: u64) -> bool {
        self.range >= 32768
            && self.value < self.range
            && self.consumed_bits <= tile_bits
            && u64::try_from(self.max_bits.max(0)) == Ok(tile_bits - self.consumed_bits)
    }
}

/// One ordered entropy observation from the selected owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropySymbol {
    /// Zero-based ordinal in the scope. A bypass read advances by its bit count.
    pub ordinal: u64,
    /// Transform whose coefficient parse owns this operation, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transform: Option<BlockTransformId>,
    /// Stable syntax name, when the decoder tags this read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syntax: Option<String>,
    /// Names and values for the decoder's CDF selector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<EntropyContext>,
    /// Coding operation.
    pub coding: EntropyCoding,
    /// Value produced by the decoder.
    pub value: u32,
    /// Width of a bypass or unary read. Adaptive symbols have no bypass width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bypass_bits: Option<u8>,
    /// Registers before the operation.
    pub before: EntropyState,
    /// Registers after the operation.
    pub after: EntropyState,
    /// Normalization shift. Zero for bypass and unary reads.
    #[serde(rename = "shift")]
    pub normalization_bits: u8,
    /// Probability row before a CDF read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cdf: Option<EntropyCdf>,
    /// Same row after the decoder's update decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cdf_after: Option<EntropyCdf>,
    /// Estimated cost rounded once to one millionth of a bit, when available.
    #[serde(rename = "ubits")]
    pub estimated_microbits: Option<u32>,
    /// Range width before an adaptive read.
    pub range: u16,
    /// Chosen interval width before renormalization.
    pub interval: u16,
}

impl EntropySymbol {
    /// Returns the exclusive end ordinal for this observation.
    #[must_use]
    pub fn end_ordinal(&self) -> Option<u64> {
        self.ordinal
            .checked_add(u64::from(self.bypass_bits.unwrap_or(1).max(1)))
    }

    /// Reports a joint U/V transform-type read.
    #[must_use]
    pub fn is_shared_between_transforms(&self) -> bool {
        self.transform.is_none() && self.syntax.as_deref() == Some("cctx_type")
    }

    fn matches(&self, scope: EntropyScope, tile_bits: u64) -> bool {
        self.before.valid(tile_bits)
            && self.after.valid(tile_bits)
            && self.before.max_bits.checked_sub(self.after.max_bits)
                == Some(i64::from(
                    self.bypass_bits.unwrap_or(self.normalization_bits),
                ))
            && self
                .transform
                .is_none_or(|id| id.block == scope.block() && id.coded.is_valid())
            && match scope {
                EntropyScope::Transform(id) => {
                    self.transform == Some(id)
                        || (id.plane == crate::preview::SamplePlane::U
                            && self.is_shared_between_transforms())
                }
                EntropyScope::Block(_) => true,
            }
            && self.syntax.as_deref().is_none_or(valid_identifier)
            && self.context.as_ref().is_none_or(|context| {
                self.syntax.is_some()
                    && context.names.len() <= MAX_LABEL_BYTES
                    && context.names.split(',').count() <= 3
                    && context.names.split(',').all(valid_identifier)
            })
            && match self.coding {
                EntropyCoding::Cdf => self.valid_cdf(),
                EntropyCoding::Bypass | EntropyCoding::Unary => {
                    self.cdf.is_none()
                        && self.cdf_after.is_none()
                        && self.normalization_bits == 0
                        && self.range == 0
                        && self.interval == 0
                        && self.before.range == self.after.range
                        && self.bypass_bits.is_some_and(|bits| {
                            (1..=32).contains(&bits)
                                && if self.coding == EntropyCoding::Unary {
                                    (u32::from(bits - 1)..=u32::from(bits)).contains(&self.value)
                                } else {
                                    bits == 32 || self.value < (1 << bits)
                                }
                                && self.estimated_microbits
                                    == Some(u32::from(bits) * MICROBITS_PER_BIT)
                        })
                }
            }
    }

    fn valid_cdf(&self) -> bool {
        let (Some(before), Some(after)) = (&self.cdf, &self.cdf_after) else {
            return false;
        };
        self.bypass_bits.is_none()
            && self.before.range == self.range
            && self.normalization_bits <= 15
            && u32::from(self.interval) << self.normalization_bits == u32::from(self.after.range)
            && before.updates == after.updates
            && before.rate_index == after.rate_index
            && before.cutoffs_q15.len() == after.cutoffs_q15.len()
            && (if before.updates {
                after.adaptation_count == before.adaptation_count.saturating_add(1).min(32)
            } else {
                before == after
            })
            && [before, after].iter().all(|cdf| {
                (1..=MAX_CDF_CUTOFFS).contains(&cdf.cutoffs_q15.len())
                    && cdf.cutoffs_q15.iter().all(|&cutoff| cutoff <= 32768)
                    && cdf.cutoffs_q15.windows(2).all(|pair| pair[0] <= pair[1])
                    && cdf.adaptation_count <= 32
                    && self.value as usize <= cdf.cutoffs_q15.len()
            })
            && match self.estimated_microbits {
                Some(cost) => {
                    cost <= 16 * MICROBITS_PER_BIT
                        && self.interval > 0
                        && self.interval <= self.range
                }
                None => self.interval == 0 || self.interval > self.range,
            }
    }
}

fn valid_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_LABEL_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Context for a named syntax observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropyContext {
    /// Selector argument names in schema order.
    pub names: String,
    /// Selector argument values in schema order.
    pub values: [u16; 3],
}

/// Bounded entropy observations from one scope within a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropyEvidence {
    /// Entropy schema supplied by the codec.
    pub schema: u16,
    /// AV2 version to which the syntax labels refer.
    pub spec: String,
    /// Exact codec revision from Studio's dependency lock.
    pub codec_revision: String,
    /// Exact scope requested.
    pub scope: EntropyScope,
    /// Exact start ordinal requested.
    pub start: u64,
    /// Exact byte length of the enclosing tile payload.
    pub tile_payload_bytes: u64,
    /// Exclusive ordinal of the observed parse, including units before the start
    /// and past the capture limit.
    pub end_ordinal: u64,
    /// Observed operations in decoder order, from the start ordinal.
    pub symbols: Vec<EntropySymbol>,
}

/// The boundary between adjacent pages in one coded frame. The caller
/// checks the source, frame and layer selection before joining pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntropyBoundary {
    scope: EntropyScope,
    codec_revision: String,
    tile_payload_bytes: u64,
    end_ordinal: u64,
    next: u64,
    state: EntropyState,
}

impl EntropyBoundary {
    /// Checks an already validated page against the previous page's last read.
    #[must_use]
    pub fn accepts(&self, page: &EntropyEvidence) -> bool {
        page.scope == self.scope
            && page.codec_revision == self.codec_revision
            && page.tile_payload_bytes == self.tile_payload_bytes
            && page.end_ordinal == self.end_ordinal
            && page.start == self.next
            && page
                .symbols
                .first()
                .is_some_and(|first| first.ordinal == self.next && first.before == self.state)
    }
}

impl EntropyEvidence {
    /// The envelope part of a capture. Its symbols follow in binary.
    pub(crate) fn without_symbols(&self) -> Self {
        Self {
            schema: self.schema,
            spec: self.spec.clone(),
            codec_revision: self.codec_revision.clone(),
            scope: self.scope,
            start: self.start,
            tile_payload_bytes: self.tile_payload_bytes,
            end_ordinal: self.end_ordinal,
            symbols: Vec::new(),
        }
    }

    /// Retains only the last operation's boundary for a continuation request.
    #[must_use]
    pub fn boundary(&self) -> Option<EntropyBoundary> {
        let last = self.symbols.last()?;
        Some(EntropyBoundary {
            scope: self.scope,
            codec_revision: self.codec_revision.clone(),
            tile_payload_bytes: self.tile_payload_bytes,
            end_ordinal: self.end_ordinal,
            next: last.end_ordinal()?,
            state: last.after,
        })
    }

    /// Checks that the first read at or after the start can begin at `ordinal`.
    /// A scope's first read begins at 0. An earlier read can cover at most 32
    /// units, so it ends fewer than 32 units after a later start.
    fn begins_at_start(&self, ordinal: u64) -> bool {
        ordinal == self.start
            || (self.start > 0 && ordinal > self.start && ordinal - self.start < 32)
    }

    pub(super) fn matches(
        &self,
        scope: EntropyScope,
        start: u64,
        limit: u32,
        complete: bool,
    ) -> bool {
        let Some(tile_bits) = self.tile_payload_bytes.checked_mul(8) else {
            return false;
        };
        self.scope == scope
            && self.start == start
            && self.schema == ENTROPY_SCHEMA
            && self.spec == "1.0.0"
            && self.codec_revision.len() == 40
            && self
                .codec_revision
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            && self.tile_payload_bytes > 0
            && self.symbols.len() <= limit as usize
            && self
                .symbols
                .first()
                .is_none_or(|symbol| self.begins_at_start(symbol.ordinal))
            && self.symbols.last().is_none_or(|symbol| {
                symbol
                    .end_ordinal()
                    .is_some_and(|end| end <= self.end_ordinal)
            })
            && self.symbols.windows(2).all(|pair| {
                pair[0].end_ordinal() == Some(pair[1].ordinal) && pair[0].after == pair[1].before
            })
            && (!complete
                || match self.symbols.last() {
                    Some(symbol) => symbol.end_ordinal() == Some(self.end_ordinal),
                    None => self.end_ordinal < self.start || self.begins_at_start(self.end_ordinal),
                })
            && self
                .symbols
                .iter()
                .all(|symbol| symbol.matches(scope, tile_bits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::{
        BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery, BlockRect,
        BlockTree,
    };
    use crate::identity::DecodeLayers;
    use crate::layers::LayerDecodeSelection;
    use crate::preview::SamplePlane;
    use crate::protocol::{
        Envelope, Event, MAX_MESSAGE_BYTES, ProtocolError, read_event, write_inspect_event,
        write_message,
    };

    // The longest ordinals that leave room for a full capture before `u64::MAX`.
    const START: u64 = u64::MAX - 2 * MAX_ENTROPY_EVENTS as u64;
    const TILE_BYTES: u64 = 2 + MAX_ENTROPY_EVENTS as u64 / 4;

    /// A capture of `count` symbols, each with the longest names and numbers.
    fn capture(count: u32) -> (BlockQuery, EntropyScope, BlockEvidence) {
        let coded = BlockRect {
            x: u32::MAX - 1,
            y: u32::MAX - 1,
            width: 1,
            height: 1,
        };
        let scope = EntropyScope::Transform(BlockTransformId {
            block: BlockId {
                tile: u32::MAX,
                tree: BlockTree::Chroma,
                coded,
            },
            plane: SamplePlane::U,
            coded,
        });
        let query = BlockQuery {
            coded_offset: u64::MAX - 1,
            selection: LayerDecodeSelection::Default,
            kind: BlockEvidenceKind::Entropy {
                scope,
                start: START,
            },
            region: None,
            detail: None,
            max_events: MAX_ENTROPY_EVENTS,
            max_bytes: MAX_ENTROPY_BYTES,
        };
        let row = EntropyCdf {
            cutoffs_q15: vec![11111, 12222, 13333, 14444, 15555, 16666, 17777],
            adaptation_count: 32,
            rate_index: 7,
            updates: true,
        };
        let state = |index: u32| EntropyState {
            range: 32768,
            value: 32767,
            max_bits: 8 * TILE_BYTES.cast_signed() - 15 - 2 * i64::from(index),
            consumed_bits: 15 + 2 * u64::from(index),
        };
        let evidence = BlockEvidence {
            query,
            frame: Some(BlockFrame {
                coded_offset: query.coded_offset,
                sequence_offset: u64::MAX - 2,
                layers: DecodeLayers {
                    extended: 31,
                    embedded: 31,
                    temporal: 7,
                },
            }),
            coverage: BlockCoverage::Truncated,
            replayed_through: u64::MAX,
            records: Vec::new(),
            coefficients: None,
            stages: Vec::new(),
            operation: None,
            entropy: Some(EntropyEvidence {
                schema: ENTROPY_SCHEMA,
                spec: "1.0.0".to_owned(),
                codec_revision: "f".repeat(40),
                scope,
                start: START,
                tile_payload_bytes: TILE_BYTES,
                end_ordinal: u64::MAX,
                symbols: (0..count)
                    .map(|index| EntropySymbol {
                        ordinal: START + u64::from(index),
                        transform: match scope {
                            EntropyScope::Transform(id) => Some(id),
                            EntropyScope::Block(_) => None,
                        },
                        syntax: Some("s".repeat(48)),
                        context: Some(EntropyContext {
                            names: ["a".repeat(15), "b".repeat(15), "c".repeat(16)].join(","),
                            values: [u16::MAX; 3],
                        }),
                        coding: EntropyCoding::Cdf,
                        value: 7,
                        bypass_bits: None,
                        before: state(index),
                        after: state(index + 1),
                        normalization_bits: 2,
                        cdf: Some(row.clone()),
                        cdf_after: Some(row.clone()),
                        estimated_microbits: Some(2 * MICROBITS_PER_BIT),
                        range: 32768,
                        interval: 8192,
                    })
                    .collect(),
            }),
        };
        (query, scope, evidence)
    }

    fn wire(evidence: &BlockEvidence) -> Result<Vec<u8>, ProtocolError> {
        let mut bytes = Vec::new();
        write_inspect_event(&mut bytes, &ready(evidence))?;
        Ok(bytes)
    }

    fn ready(evidence: &BlockEvidence) -> Envelope<Event> {
        Envelope::new(
            u64::MAX,
            Event::AnalysisBlocksReady {
                document: u64::MAX,
                evidence: Box::new(evidence.clone()),
            },
        )
    }

    #[test]
    fn the_largest_capture_travels_whole_and_fits_a_trace_file() -> Result<(), ProtocolError> {
        let (_, _, evidence) = capture(MAX_ENTROPY_EVENTS);
        let bytes = wire(&evidence)?;
        assert_eq!(
            read_event(&mut bytes.as_slice())?,
            Some((ready(&evidence), None))
        );
        let page = serde_json::to_vec(&evidence.entropy)?;
        // The digest, frame and operating point need far less than 4 KiB.
        assert!(page.len() as u64 + 4096 < MAX_ENTROPY_TRACE_BYTES);
        Ok(())
    }

    #[test]
    fn a_capture_must_agree_with_its_scope_and_order() {
        let (query, scope, mut evidence) = capture(3);
        assert!(evidence.matches(query));
        let mut wrong_owner = evidence.clone();
        if let Some(payload) = &mut wrong_owner.entropy {
            payload.symbols[0].transform = None;
        }
        assert!(!wrong_owner.matches(query));
        assert!(matches!(
            wire(&wrong_owner),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        if let Some(payload) = &mut wrong_owner.entropy {
            payload.symbols[0].syntax = Some("cctx_type".to_owned());
        }
        assert!(wrong_owner.matches(query));
        evidence.coverage = BlockCoverage::Complete;
        assert!(!evidence.matches(query));
        if let Some(page) = &mut evidence.entropy {
            page.end_ordinal = START + 3;
        }
        assert!(evidence.matches(query));
        let short = BlockQuery {
            max_events: 2,
            ..query
        };
        evidence.query = short;
        assert!(!evidence.matches(short));
        evidence.query = query;
        if let Some(kept) = &mut evidence.entropy {
            kept.scope = EntropyScope::Block(scope.block());
        }
        assert!(!evidence.matches(query));
        if let Some(kept) = &mut evidence.entropy {
            kept.scope = scope;
            kept.symbols[1].ordinal = START;
        }
        assert!(!evidence.matches(query));
    }

    /// Fails the test when the reader asks for more bytes than one message.
    struct Bounded<'a>(&'a [u8]);

    impl std::io::Read for Bounded<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert!(buffer.len() <= MAX_MESSAGE_BYTES as usize);
            self.0.read(buffer)
        }
    }

    #[test]
    fn corrupt_symbol_lengths_and_values_are_refused() -> Result<(), ProtocolError> {
        let (_, _, evidence) = capture(200);
        let bytes = wire(&evidence)?;
        let header = 4 + u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let read = |bytes: &[u8]| read_event(&mut Bounded(bytes));
        let refused = |bytes: &[u8]| matches!(read(bytes), Err(ProtocolError::InvalidBlockRecords));
        assert_eq!(read(&bytes)?, Some((ready(&evidence), None)));

        for len in [MAX_MESSAGE_BYTES + 1, u32::MAX] {
            let mut oversized = bytes.clone();
            oversized[header..header + 4].copy_from_slice(&len.to_le_bytes());
            assert!(matches!(
                read(&oversized),
                Err(ProtocolError::InvalidLength { len: found }) if found == len
            ));
        }
        for end in [header, header + 4, bytes.len() - 5, bytes.len() - 1] {
            assert!(matches!(read(&bytes[..end]), Err(ProtocolError::Truncated)));
        }
        // The first symbol: the ordinal, the transform with its flag, the flag
        // of the syntax name, then the length of the name.
        let name = header + 4 + 8 + 1 + (4 + 1 + 16 + 1 + 16) + 1;
        assert_eq!(bytes[name], 48);
        // The name, the context with its flag, the coding, the value, the flag
        // of the bypass width, two states, the shift, then the flag of the CDF.
        let cutoffs = name + 1 + 48 + (1 + 1 + 48 + 6) + 1 + 4 + 1 + 2 * 20 + 1 + 1;
        assert_eq!(bytes[cutoffs], 7);
        for (at, value) in [(name, 49), (name - 1, 2), (cutoffs, 8), (cutoffs, u8::MAX)] {
            let mut corrupt = bytes.clone();
            corrupt[at] = value;
            assert!(refused(&corrupt), "byte {at} = {value}");
        }
        // More symbols than the budget of the query.
        let text = String::from_utf8_lossy(&bytes[4..header]).replace(
            &format!("\"max_events\":{MAX_ENTROPY_EVENTS}"),
            "\"max_events\":199",
        );
        let mut flood = u32::try_from(text.len())
            .unwrap_or_default()
            .to_le_bytes()
            .to_vec();
        flood.extend(text.as_bytes());
        flood.extend(&bytes[header..]);
        assert!(refused(&flood));
        // Symbols never travel in the envelope.
        let mut inline = Vec::new();
        write_message(&mut inline, &ready(&capture(3).2))?;
        assert!(refused(&inline));
        Ok(())
    }

    #[test]
    fn invalid_operation_states_and_replay_boundaries_are_rejected() {
        let (query, _, evidence) = capture(3);
        let rejected = |change: fn(&mut EntropyEvidence)| {
            let mut bad = evidence.clone();
            if let Some(page) = &mut bad.entropy {
                change(page);
            }
            assert!(!bad.matches(query));
        };
        rejected(|page| page.schema += 1);
        rejected(|page| page.spec = "0.9".to_owned());
        rejected(|page| page.tile_payload_bytes = u64::MAX);
        rejected(|page| page.symbols[1].before.value -= 1);
        rejected(|page| page.symbols[0].before.max_bits = i64::MIN);
        rejected(|page| page.symbols[0].after.consumed_bits += 1);
        rejected(|page| page.symbols[0].normalization_bits = 32);
        rejected(|page| page.symbols[0].cdf_after = None);
        rejected(|page| {
            if let Some(after) = &mut page.symbols[0].cdf_after {
                after.adaptation_count = 0;
            }
        });
        let Some(mut page) = evidence.entropy else {
            unreachable!()
        };
        let mut next = page.clone();
        next.symbols.remove(0);
        next.start += 1;
        page.symbols.truncate(1);
        let Some(boundary) = page.boundary() else {
            unreachable!()
        };
        assert!(boundary.accepts(&next));
        next.end_ordinal -= 1;
        assert!(!boundary.accepts(&next));
        next.end_ordinal += 1;
        next.codec_revision = "a".repeat(40);
        assert!(!boundary.accepts(&next));
        next.codec_revision = page.codec_revision;
        next.symbols[0].before.value -= 1;
        assert!(!boundary.accepts(&next));
    }

    #[test]
    fn entropy_reply_must_echo_the_start_and_begin_at_or_after_it() {
        let (query, scope, evidence) = capture(3);
        let with = |start: u64, first: u64, end: u64, count: u64| {
            let mut reply = evidence.clone();
            reply.query.kind = BlockEvidenceKind::Entropy { scope, start };
            reply.coverage = BlockCoverage::Complete;
            if let Some(kept) = &mut reply.entropy {
                kept.start = start;
                kept.end_ordinal = end;
                kept.symbols
                    .truncate(usize::try_from(count).unwrap_or_default());
                for (offset, symbol) in (0..).zip(&mut kept.symbols) {
                    symbol.ordinal = first + offset;
                }
            }
            reply
        };
        let matches = |reply: &BlockEvidence| reply.matches(reply.query);
        assert!(matches(&with(0, 0, 3, 3)));
        assert!(matches(&with(100, 100, 103, 3)));
        // A bypass read that began before the start can end up to 31 units after it.
        assert!(matches(&with(100, 131, 134, 3)));
        assert!(!matches(&with(100, 132, 135, 3)));
        assert!(!matches(&with(100, 99, 102, 3)), "a read before the start");
        assert!(
            !matches(&with(0, 1, 4, 3)),
            "the first read of a scope is at 0"
        );
        // A complete reply with no reads after the start.
        assert!(matches(&with(100, 0, 100, 0)));
        assert!(matches(&with(100, 0, 90, 0)));
        assert!(matches(&with(100, 0, 131, 0)));
        assert!(!matches(&with(100, 0, 132, 0)));
        assert!(!matches(&with(0, 0, 1, 0)));

        let mut other_start = with(100, 100, 103, 3);
        assert!(!other_start.matches(BlockQuery {
            kind: BlockEvidenceKind::Entropy { scope, start: 0 },
            ..query
        }));
        if let Some(kept) = &mut other_start.entropy {
            kept.start = 0;
        }
        assert!(!matches(&other_start), "the payload must echo the start");
    }
}
