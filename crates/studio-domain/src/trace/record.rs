// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The events of a decision trace and their fixed-size binary records.
//!
//! Each record has [`EVENT_BYTES`] bytes: the fields of one event in the order
//! of its type, little-endian, then zero bytes. An optional value is a flag
//! byte and its value. A named value is the index of its name in the type.
//!
//! Events are in coding order. A frame event is one coding of a frame. The
//! block events of a committed coding follow its frame event: for each
//! superblock its search record, its trials in search order, then the nodes
//! that the output codes. A coding that the encoder replaced has no block
//! event. A trial names the block that the search tried. The output may code
//! another shape there. Only committed nodes are in the output.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::binary::{Get, Put};
use crate::blocks::{BlockId, BlockRect, BlockVector};

mod binary;

/// The size of one event record.
pub const EVENT_BYTES: usize = 128;
/// The size of one [`FrameEntry`].
pub const FRAME_ENTRY_BYTES: usize = 56;
/// The size of one [`SuperblockEntry`].
pub const SUPERBLOCK_ENTRY_BYTES: usize = 32;

/// A record does not hold a value of its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the trace record is not valid")]
pub struct InvalidRecord;

macro_rules! named {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $label:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[doc = concat!("`", $label, "`.")] #[serde(rename = $label)] $variant),+
        }

        impl $name {
            const ALL: &[Self] = &[$(Self::$variant),+];

            /// The native name.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }

            fn put(self, put: &mut Put) {
                put.u8(Self::ALL.iter().position(|value| *value == self).and_then(|at| u8::try_from(at).ok()));
            }

            fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
                Self::ALL.get(usize::from(get.u8()?)).copied().ok_or(InvalidRecord)
            }
        }
    };
}

named!(
    /// A partition shape.
    TracePartition {
        None = "PARTITION_NONE",
        Horz = "PARTITION_HORZ",
        Vert = "PARTITION_VERT",
        Horz3 = "PARTITION_HORZ_3",
        Vert3 = "PARTITION_VERT_3",
        Horz4A = "PARTITION_HORZ_4A",
        Horz4B = "PARTITION_HORZ_4B",
        Vert4A = "PARTITION_VERT_4A",
        Vert4B = "PARTITION_VERT_4B",
        Split = "PARTITION_SPLIT",
    }
);

named!(
    /// A luma transform partition.
    TraceTxPartition {
        None = "TX_PARTITION_NONE",
        Split = "TX_PARTITION_SPLIT",
        Horz = "TX_PARTITION_HORZ",
        Vert = "TX_PARTITION_VERT",
        Horz4 = "TX_PARTITION_HORZ4",
        Vert4 = "TX_PARTITION_VERT4",
        Horz5 = "TX_PARTITION_HORZ5",
        Vert5 = "TX_PARTITION_VERT5",
    }
);

named!(
    /// An intra prediction mode.
    TraceIntraMode {
        Dc = "DC_PRED",
        Vertical = "V_PRED",
        Horizontal = "H_PRED",
        D45 = "D45_PRED",
        D135 = "D135_PRED",
        D113 = "D113_PRED",
        D157 = "D157_PRED",
        D203 = "D203_PRED",
        D67 = "D67_PRED",
        Smooth = "SMOOTH_PRED",
        SmoothVertical = "SMOOTH_V_PRED",
        SmoothHorizontal = "SMOOTH_H_PRED",
        Paeth = "PAETH_PRED",
    }
);

named!(
    /// A single-reference inter mode.
    TraceInterMode {
        Near = "NEARMV",
        Global = "GLOBALMV",
        New = "NEWMV",
    }
);

named!(
    /// A compound inter mode.
    TraceCompoundMode {
        NearNear = "NEAR_NEARMV",
        NearNew = "NEAR_NEWMV",
        NewNear = "NEW_NEARMV",
        GlobalGlobal = "GLOBAL_GLOBALMV",
        JointNew = "JOINT_NEWMV",
        NewNew = "NEW_NEWMV",
    }
);

named!(
    /// An interpolation filter.
    TraceFilter {
        EightTap = "EIGHTTAP",
        EightTapSmooth = "EIGHTTAP_SMOOTH",
        EightTapSharp = "EIGHTTAP_SHARP",
        Bilinear = "BILINEAR",
    }
);

/// The type of a coded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceFrameType {
    /// A key frame.
    Key,
    /// An inter frame.
    Inter,
}

/// What the encoder did with one coding of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceFrameOutcome {
    /// The coding took more bits than allowed and the encoder coded the frame
    /// again at a coarser quantizer, or it fell below half the allowed room
    /// after an earlier overshoot and the encoder coded it again at a finer
    /// quantizer. This coding is not in the output.
    Recoded,
    /// The coding is in the output.
    Committed {
        /// The frame type that the coder used.
        frame_type: TraceFrameType,
        /// The zero-based index of the encoder packet with the frame's OBUs.
        /// One packet is one temporal unit of the output, in output order.
        packet: u64,
        /// The byte offset of the frame's OBUs in that packet. They take
        /// `bits / 8` bytes.
        offset: u64,
        /// The frame is a `TIP_FRAME_AS_OUTPUT` frame. It codes no block.
        tip_output: bool,
    },
}

/// One coding of a frame at one quantizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFrame {
    /// Zero-based index in coding order.
    pub coding_index: u64,
    /// Zero-based index in input (display) order.
    pub display_index: u64,
    /// The frame type that the encoder planned.
    pub planned_type: TraceFrameType,
    /// Depth in the mini-GOP hierarchy.
    pub layer: u8,
    /// The lookahead estimate of the coding cost of the frame.
    pub complexity: u64,
    /// The complexity of a frame whose blocks all cost the floor.
    pub min_complexity: u64,
    /// The change to the base quantizer index that the lookahead suggested.
    pub qindex_offset: i16,
    /// Sample bit depth.
    pub bit_depth: u8,
    /// Presentation timestamp of the source frame.
    pub pts: u64,
    /// Zero for the first coding of the frame, one more for each after it.
    pub attempt: u32,
    /// The `base_q_idx` of this coding.
    pub qindex: u32,
    /// The measured size of this coding in bits.
    pub bits: u64,
    /// The most bits that rate control allowed for this frame. Absent for a
    /// rate control mode without a limit for one frame.
    pub buffer_room_bits: Option<u64>,
    /// What the encoder did with the coding.
    pub outcome: TraceFrameOutcome,
}

/// The quantizer and multiplier of one superblock search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSuperblock {
    /// The superblock.
    pub block: BlockId,
    /// The quantizer index of the superblock.
    pub qindex: u32,
    /// The Lagrange multiplier of [`TraceCost::cost`]: squared sample error
    /// per bit, in Q16.
    pub lambda_q16: u64,
    /// The segment of the superblock in a frame with segmentation.
    pub segment: Option<u8>,
}

/// The rate and distortion of one trial, as the search compared them. These
/// are estimates of the search, not measured bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCost {
    /// The estimated rate in units of 1/256 bit.
    pub rate: u64,
    /// The sum of squared sample errors, or its estimate for
    /// [`TraceStage::Estimated`].
    pub distortion: u64,
    /// `distortion * 2^24 + lambda_q16 * rate`, with the multiplier of the
    /// superblock.
    #[serde(with = "decimal")]
    pub cost: u128,
}

/// JSON numbers do not hold 128 bits.
pub(super) mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(in crate::trace) fn serialize<S: Serializer>(
        value: &u128,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub(in crate::trace) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<u128, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// What a node search did with a partition shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TracePartitionOutcome {
    /// The node search returned the shape.
    Selected,
    /// The search coded the shape and did not return it.
    Rejected,
    /// The search stopped the shape when its cost reached the bound.
    OverBound,
    /// The search coded again the tree that an earlier search of the node selected.
    Replayed,
    /// Not tried: the cost that gates an extended shape was missing, or
    /// outside the preset's margin of the best cost.
    PrunedExtendedMargin,
    /// Not tried: the unsplit cost did not exceed the best split cost.
    PrunedEarlyExit,
    /// Not tried: the unsplit leaf was under the preset's breakout thresholds.
    PrunedNoneBreakout,
}

impl TracePartitionOutcome {
    const ALL: [Self; 7] = [
        Self::Selected,
        Self::Rejected,
        Self::OverBound,
        Self::Replayed,
        Self::PrunedExtendedMargin,
        Self::PrunedEarlyExit,
        Self::PrunedNoneBreakout,
    ];
}

/// A partition shape that the search of one node considered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TracePartitionTrial {
    /// The node.
    pub block: BlockId,
    /// The shape.
    pub partition: TracePartition,
    /// The cost of the node with the shape. Absent when the search has none.
    pub cost: Option<TraceCost>,
    /// What the node search did with the shape.
    pub outcome: TracePartitionOutcome,
}

/// How a mode trial scored its candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceStage {
    /// A `DCT_DCT` trial with the deadzone quantizer: an approximate cost.
    Deadzone,
    /// A trial with the preset's transform and quantizer search.
    Full,
    /// The estimate of the fast mode search, without a transform or entropy
    /// coding.
    Estimated,
}

impl TraceStage {
    // The records hold the index. Add a stage at the end.
    const ALL: [Self; 3] = [Self::Deadzone, Self::Full, Self::Estimated];
}

/// What a comparison of mode trials did with one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceModeOutcome {
    /// The trial had the least cost of its comparison. A later comparison of
    /// the leaf can replace its candidate.
    Selected,
    /// Another trial of the comparison cost less.
    Rejected,
    /// The candidate advanced to a finer stage.
    Advanced,
    /// The candidate did not advance to the next stage.
    Pruned,
}

impl TraceModeOutcome {
    const ALL: [Self; 4] = [Self::Selected, Self::Rejected, Self::Advanced, Self::Pruned];
}

/// A rate-distortion trial of one candidate of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceModeTrial {
    /// The leaf.
    pub block: BlockId,
    /// The candidate. The trial decides only its fields for `planes`.
    pub candidate: TraceCandidate,
    /// Whether the trial coded the Y, U and V planes.
    pub planes: [bool; 3],
    /// How the trial quantized.
    pub stage: TraceStage,
    /// The cost over `planes`. Compare costs of one stage and plane set only.
    pub cost: TraceCost,
    /// What the search did with the trial. Absent when the encoder did not
    /// record that.
    pub outcome: Option<TraceModeOutcome>,
}

/// What a committed node codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TraceCommittedData {
    /// A partition other than `PARTITION_NONE`.
    Partition(TracePartition),
    /// A coding block with its choice.
    Block(TraceCandidate),
}

/// A node of a partition tree that the output codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCommitted {
    /// The node. Decoder block evidence gives the same node the same identity.
    pub block: BlockId,
    /// What the node codes.
    pub data: TraceCommittedData,
}

/// The prediction and transform choices of one leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCandidate {
    /// The prediction.
    pub prediction: TracePrediction,
    /// The luma transform partition.
    pub tx_partition: TraceTxPartition,
    /// `lossless_tx_size` of a leaf of a lossless frame.
    pub lossless_tx_size: bool,
}

/// The prediction of one leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TracePrediction {
    /// An intra leaf.
    Intra(TraceIntra),
    /// An intra block copy leaf.
    IntraBlockCopy {
        /// The block vector in eighths of a sample.
        vector: BlockVector,
        /// `RefMvIdx`.
        drl: u8,
        /// `morph_pred`.
        morph: bool,
    },
    /// An inter leaf with one reference.
    Single(TraceSingle),
    /// An inter leaf with two references.
    Compound(TraceCompound),
    /// A warped inter leaf.
    Warp(TraceWarp),
    /// A skip mode leaf.
    SkipMode {
        /// `RefMvIdx`.
        drl: u8,
    },
}

/// The chroma prediction of an intra leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceChroma {
    /// An intra mode.
    Mode {
        /// The mode.
        mode: TraceIntraMode,
    },
    /// `UV_CFL_PRED` with explicit alphas.
    Cfl {
        /// The U alpha.
        alpha_u: i8,
        /// The V alpha.
        alpha_v: i8,
    },
    /// `UV_CFL_PRED` with derived alphas.
    CflDerived,
    /// `UV_CFL_PRED` with MHCCP.
    Mhccp {
        /// `cfl_mh_dir`.
        direction: u8,
    },
}

/// A DIP luma prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceDip {
    /// `dip_mode`.
    pub mode: u8,
    /// `dip_transpose`.
    pub transpose: bool,
}

/// The modes of an intra leaf. Each flag is one syntax element.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceIntra {
    /// `YMode`.
    pub y_mode: TraceIntraMode,
    /// `AngleDeltaY`.
    pub angle_delta: i8,
    /// The chroma prediction. A leaf without chroma ignores it.
    pub chroma: TraceChroma,
    /// `mrl_index`.
    pub mrl_index: u8,
    /// `mrl_sec_index`.
    pub mrl_secondary: bool,
    /// `fsc_mode`.
    pub fsc: bool,
    /// `use_dip` with its mode.
    pub dip: Option<TraceDip>,
    /// The number of luma palette colors. The trace does not hold the colors:
    /// they are sample values.
    pub palette_colors: Option<u8>,
    /// `use_dpcm_y`.
    pub dpcm_y: bool,
    /// `use_dpcm_uv`.
    pub dpcm_uv: bool,
}

/// An inter-intra prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceInterIntra {
    /// `interintra_mode`.
    pub mode: u8,
    /// `WedgeIndex` of a block with `wedge_interintra`.
    pub wedge: Option<u8>,
}

/// A block adaptive weighted prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceBawp {
    /// `explicit_bawp_scale` of a block with `explicit_bawp`.
    pub explicit_scale: Option<bool>,
    /// `use_bawp_chroma`.
    pub chroma: bool,
}

/// The single-reference prediction of one leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSingle {
    /// The reference list index.
    pub reference: u8,
    /// `YMode`.
    pub mode: TraceInterMode,
    /// `RefMvIdx`. `GLOBALMV` ignores it.
    pub drl: u8,
    /// The vector of `NEWMV`, in eighths of a sample. The other modes ignore it.
    pub vector: BlockVector,
    /// `interp_filter`.
    pub filter: TraceFilter,
    /// The block `MvPrecision` below the frame precision.
    pub precision: Option<u8>,
    /// `use_amvd`.
    pub amvd: bool,
    /// The inter-intra prediction.
    pub interintra: Option<TraceInterIntra>,
    /// The block adaptive weighted prediction.
    pub bawp: Option<TraceBawp>,
}

/// The blend of a compound prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceBlend {
    /// A weighted average.
    Average {
        /// The index of the compound weight.
        cwp: u8,
    },
    /// A wedge mask.
    Wedge {
        /// The wedge index.
        index: u8,
        /// The wedge sign.
        sign: bool,
    },
    /// A difference-weighted mask.
    DiffWeighted {
        /// The mask is inverted.
        inverse: bool,
    },
}

/// The compound prediction of one leaf. Each flag is one syntax element.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCompound {
    /// The reference list indices.
    pub references: [u8; 2],
    /// `YMode`.
    pub mode: TraceCompoundMode,
    /// `RefMvIdx` of each list.
    pub drl: [u8; 2],
    /// The vectors in eighths of a sample.
    pub vectors: [BlockVector; 2],
    /// `jmvd_scale_mode`.
    pub jmvd_scale_mode: u8,
    /// `use_amvd`.
    pub amvd: bool,
    /// `interp_filter`.
    pub filter: TraceFilter,
    /// The block uses optical flow refinement.
    pub optflow: bool,
    /// The block uses refine-MV.
    pub refinemv: bool,
    /// The block uses a local warp.
    pub local_warp: bool,
    /// The blend.
    pub blend: TraceBlend,
}

/// The warp model of a warped leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceWarpModel {
    /// `WARPMV`.
    Candidate,
    /// `WARP_NEWMV` with `LOCALWARP`.
    Local,
    /// `WARP_NEWMV` with `EXTENDWARP`.
    Extend,
    /// `WARP_NEWMV` with `DELTAWARP`.
    Delta {
        /// `warp_delta_precision`.
        high_precision: bool,
        /// The signed coded `warp_delta_param` values.
        values: [i32; 4],
    },
}

/// The warped prediction of one leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceWarp {
    /// The reference list index.
    pub reference: u8,
    /// The model.
    pub model: TraceWarpModel,
    /// `RefWarpIdx`.
    pub warp_idx: u8,
    /// `RefMvIdx`.
    pub drl: u8,
    /// The vector of `WARP_NEWMV`, in eighths of a sample.
    pub vector: Option<BlockVector>,
    /// The block `MvPrecision` below the frame precision.
    pub precision: Option<u8>,
    /// The inter-intra prediction.
    pub interintra: Option<TraceInterIntra>,
}

/// One recorded decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TraceEvent {
    /// One coding of a frame.
    Frame(TraceFrame),
    /// The start of a superblock search.
    Superblock(TraceSuperblock),
    /// A partition shape that a node search considered.
    Partition(TracePartitionTrial),
    /// A rate-distortion trial of a leaf candidate.
    Mode(TraceModeTrial),
    /// A node that the output codes.
    Committed(TraceCommitted),
}

/// Where the events of one coding of a frame are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameEntry {
    /// Zero-based index in input (display) order.
    pub display_index: u64,
    /// Zero-based index in coding order.
    pub coding_index: u64,
    /// The index of the frame event of the coding.
    pub first_event: u64,
    /// The events of the coding, with its frame event.
    pub events: u64,
    /// The index of the first [`SuperblockEntry`] of the coding.
    pub first_superblock: u64,
    /// The number of traced superblocks of the coding.
    pub superblocks: u32,
    /// Zero for the first coding of the frame.
    pub attempt: u32,
    /// The coding is in the output.
    pub committed: bool,
}

/// Where the events of one superblock search are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuperblockEntry {
    /// The index of the superblock event.
    pub first_event: u64,
    /// The events of the superblock, with its superblock event.
    pub events: u32,
    /// The tile of the superblock.
    pub tile: u32,
    /// The superblock in coded luma samples.
    pub coded: BlockRect,
}
