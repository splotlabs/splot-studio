// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Little-endian records after the envelope of a block map, an entropy
//! capture or another long list.
//!
//! A whole frame can hold a million records. They follow the envelope in
//! chunks of whole records: a `u32` length of at most [`MAX_MESSAGE_BYTES`],
//! then the bytes. A zero length ends the list.

use std::io::{Read, Write};

use super::{
    BlockBlend, BlockCoverage, BlockData, BlockFrame, BlockId, BlockMotion, BlockPrediction,
    BlockRecord, BlockRect, BlockReference, BlockRefinement, BlockTransform, BlockTransformDetails,
    BlockTransformId, BlockTree, BlockVector, EntropyCdf, EntropyCoding, EntropyContext,
    EntropyState, EntropySymbol, IntraAngleDelta, IntraPredictor, MAX_CDF_CUTOFFS, MAX_LABEL_BYTES,
};
use crate::compare::metrics::PairRun;
use crate::compare::{ClockRun, Segment};
use crate::identity::DecodeLayers;
use crate::preview::SamplePlane;
use crate::protocol::{MAX_MESSAGE_BYTES, ProtocolError, read_payload};
use crate::statistics::{Cost, Costs, FrameStatistics, SequenceFlags, ToolCounts};
use crate::timeline::{
    ByteDistribution, TimelineBucket, TimelineEntry, TimelineQuantizer, TimelineTime,
};

/// Writes the records, then the end of the list.
pub(crate) fn write_records<T: Wire>(
    writer: &mut impl Write,
    records: &[T],
) -> Result<(), ProtocolError> {
    let mut chunk = Vec::with_capacity(MAX_MESSAGE_BYTES as usize);
    let mut next = Vec::new();
    for record in records {
        next.clear();
        record.put(&mut next);
        if chunk.len() + next.len() > MAX_MESSAGE_BYTES as usize {
            write_chunk(writer, &chunk)?;
            chunk.clear();
        }
        chunk.extend_from_slice(&next);
    }
    if !chunk.is_empty() {
        write_chunk(writer, &chunk)?;
    }
    write_chunk(writer, &[])
}

fn write_chunk(writer: &mut impl Write, chunk: &[u8]) -> Result<(), ProtocolError> {
    let len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
    if len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(chunk)?;
    Ok(())
}

/// Reads at most `limit` records. Each length is checked before its bytes are
/// read, and the list grows only with records that arrived.
pub(crate) fn read_records<T: Wire>(
    reader: &mut impl Read,
    limit: u64,
) -> Result<Vec<T>, ProtocolError> {
    let mut records = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let mut prefix = [0; 4];
        read_payload(reader, &mut prefix)?;
        let len = u32::from_le_bytes(prefix);
        if len == 0 {
            return Ok(records);
        }
        if len > MAX_MESSAGE_BYTES {
            return Err(ProtocolError::InvalidLength { len });
        }
        chunk.resize(len as usize, 0);
        read_payload(reader, &mut chunk)?;
        let mut rest = chunk.as_slice();
        while !rest.is_empty() {
            if records.len() as u64 >= limit {
                return Err(ProtocolError::InvalidBlockRecords);
            }
            records.push(T::take(&mut rest).ok_or(ProtocolError::InvalidBlockRecords)?);
        }
    }
}

/// One value of a record. `take` refuses bytes that `put` cannot write.
pub(crate) trait Wire: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn take(input: &mut &[u8]) -> Option<Self>;
}

macro_rules! integers {
    ($($name:ty),*) => {$(
        impl Wire for $name {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }

            fn take(input: &mut &[u8]) -> Option<Self> {
                let (value, rest) = input.split_first_chunk()?;
                *input = rest;
                Some(Self::from_le_bytes(*value))
            }
        }
    )*};
}

macro_rules! fields {
    ($name:ident { $($field:ident),* }) => {
        impl Wire for $name {
            fn put(&self, out: &mut Vec<u8>) {
                let Self { $($field),* } = self;
                $($field.put(out);)*
            }

            fn take(input: &mut &[u8]) -> Option<Self> {
                Some(Self { $($field: Wire::take(input)?),* })
            }
        }
    };
}

macro_rules! variants {
    ($name:ident { $($tag:literal $variant:ident { $($field:ident),* })* }) => {
        impl Wire for $name {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $(Self::$variant { $($field),* } => {
                        out.push($tag);
                        $($field.put(out);)*
                    })*
                }
            }

            fn take(input: &mut &[u8]) -> Option<Self> {
                Some(match u8::take(input)? {
                    $($tag => Self::$variant { $($field: Wire::take(input)?),* },)*
                    _ => return None,
                })
            }
        }
    };
}

integers!(u8, i8, i16, u16, u32, i32, i64, u64, u128);

fields!(BlockRect {
    x,
    y,
    width,
    height
});
fields!(BlockId { tile, tree, coded });
fields!(BlockTransformId {
    block,
    plane,
    coded
});
fields!(BlockTransformDetails {
    has_coefficients,
    plane_tx_type,
    lossless
});
fields!(BlockTransform {
    id,
    luma_coded,
    details
});
fields!(BlockRecord {
    id,
    parent,
    visible,
    data
});
fields!(BlockVector { col, row });
fields!(EntropySymbol {
    ordinal,
    transform,
    syntax,
    context,
    coding,
    value,
    bypass_bits,
    before,
    after,
    normalization_bits,
    cdf,
    cdf_after,
    estimated_microbits,
    range,
    interval
});
fields!(EntropyContext { names, values });
fields!(EntropyState {
    range,
    value,
    max_bits,
    consumed_bits
});
fields!(EntropyCdf {
    cutoffs_q15,
    adaptation_count,
    rate_index,
    updates
});

fields!(DecodeLayers {
    extended,
    embedded,
    temporal
});
fields!(BlockFrame {
    coded_offset,
    sequence_offset,
    layers
});
fields!(SequenceFlags {
    cfl,
    bawp,
    adaptive_mvd
});
fields!(ToolCounts {
    blocks,
    with_chroma,
    intra,
    inter,
    intra_copy,
    chroma_predictors,
    cfl,
    bawp,
    adaptive_mvd,
    skip_mode
});
fields!(Cost {
    observed,
    priced,
    microbits,
    bypass_bits
});
fields!(Costs {
    y,
    u,
    v,
    shared_uv,
    block
});
fields!(FrameStatistics {
    ordinal,
    frame,
    enabled,
    coverage,
    shared,
    luma,
    chroma,
    costs,
    blocks,
    complete_costs,
    cost
});

fields!(TimelineTime { num, den });
fields!(ByteDistribution { min, max, sum });
fields!(TimelineBucket {
    first,
    count,
    bytes,
    entry
});
fields!(TimelineEntry {
    ordinal,
    coded_offset,
    showing_offset,
    sequence_offset,
    coded_ordinal,
    output_ordinal,
    bytes,
    time,
    interval,
    random_access,
    quantizer
});

fields!(ClockRun { first, start, step });
fields!(PairRun { a, b, count });

variants!(Segment {
    0 Matched { a, b, count }
    1 OnlyA { first, count }
    2 OnlyB { first, count }
});
variants!(TimelineQuantizer {
    0 Unavailable {}
    1 HeaderBase { value }
    2 DerivedBase { value }
    3 InheritedBase { value }
});
variants!(BlockCoverage {
    0 Complete {}
    1 Truncated {}
    2 Cancelled {}
    3 FrameNotFound {}
    4 Unavailable {}
    5 DecodeFailed {}
    6 AllocationFailed {}
});
variants!(EntropyCoding {
    0 Cdf {}
    1 Bypass {}
    2 Unary {}
});
variants!(BlockTree {
    0 Shared {}
    1 Luma {}
    2 Chroma {}
});
variants!(SamplePlane {
    0 Y {}
    1 U {}
    2 V {}
});
variants!(BlockData {
    0 Partition { split }
    1 Coding { has_chroma, prediction, qindex, segment }
    2 Motion { motion }
    3 Transform { transform }
});
variants!(BlockPrediction {
    0 Intra { luma, chroma }
    1 Inter {
        mode, references, precision_eighths, differences, interpolation,
        inter_intra, bawp, skip_mode, adaptive_mvd
    }
    2 IntraBlockCopy {}
});
variants!(IntraPredictor {
    0 Mode {
        name, angle_delta, angle_degrees, reference_line, above_reference_line,
        secondary_reference_line, dpcm
    }
    1 Palette { colors }
    2 Dip { mode, transpose }
    3 ChromaFromLuma { mode, alpha }
});
variants!(BlockReference {
    0 Frame { list_index, slot, scaled }
    1 Tip {}
});
variants!(BlockMotion {
    0 Inter { vectors, warp, refinement, blend }
    1 IntraBlockCopy { vector, precision_eighths, difference, morph, source }
});
variants!(BlockRefinement {
    0 None {}
    1 Tip {}
    2 Compound { refine_mv, optical_flow }
});
variants!(BlockBlend {
    0 Average { implicit_mask, weight }
    1 DifferenceWeighted { inverse }
    2 Wedge { index, sign }
});

impl Wire for IntraAngleDelta {
    fn put(&self, out: &mut Vec<u8>) {
        let (tag, delta) = match self {
            Self::DecodedLuma(delta) => (0, *delta),
            Self::ChromaFromLuma(delta) => (1, *delta),
            Self::ChromaDerived(delta) => (2, *delta),
            Self::DpcmZero => (3, 0),
        };
        out.push(tag);
        delta.put(out);
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        Some(match (u8::take(input)?, i8::take(input)?) {
            (0, delta) => Self::DecodedLuma(delta),
            (1, delta) => Self::ChromaFromLuma(delta),
            (2, delta) => Self::ChromaDerived(delta),
            (3, 0) => Self::DpcmZero,
            _ => return None,
        })
    }
}

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        match u8::take(input)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(value) = self {
            value.put(out);
        }
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        Some(if bool::take(input)? {
            Some(T::take(input)?)
        } else {
            None
        })
    }
}

impl<T: Wire + Copy + Default, const N: usize> Wire for [T; N] {
    fn put(&self, out: &mut Vec<u8>) {
        for item in self {
            item.put(out);
        }
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        let mut items = [T::default(); N];
        for item in &mut items {
            *item = T::take(input)?;
        }
        Some(items)
    }
}

/// The cutoffs of a CDF. `EntropySymbol::matches` checks the count before a
/// write.
impl Wire for Vec<u16> {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.len()).unwrap_or(u8::MAX));
        for item in self {
            item.put(out);
        }
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        let len = usize::from(u8::take(input)?);
        if len > MAX_CDF_CUTOFFS {
            return None;
        }
        (0..len).map(|_| u16::take(input)).collect()
    }
}

/// A native name. The `matches` check of its record limits the length before
/// a write.
impl Wire for String {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.len()).unwrap_or(u8::MAX));
        out.extend_from_slice(self.as_bytes());
    }

    fn take(input: &mut &[u8]) -> Option<Self> {
        let len = usize::from(u8::take(input)?);
        if len > MAX_LABEL_BYTES {
            return None;
        }
        let (label, rest) = input.split_at_checked(len)?;
        *input = rest;
        std::str::from_utf8(label).ok().map(str::to_owned)
    }
}
