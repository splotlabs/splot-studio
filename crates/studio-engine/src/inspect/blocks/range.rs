// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Drain one native bounded capture as temporal units complete.

use std::num::NonZeroUsize;

use studio_domain::statistics::StatisticsKey;

use super::{
    BlockCoverage, BlockEvidenceRecord, BlockEvidenceRequest, BlockFrame, BlockRecord,
    Cancellation, DecodeLimits, Decoder, GrainPolicy, NativeKind, Read, Refusal, ReplayProgress,
    absolute, decode_failed, feed, metadata, operating_point_selection, preview_decoder_settings,
    record,
};

pub(in crate::inspect) fn walk(
    input: impl Read,
    key: &StatisticsKey,
    targets: Vec<u64>,
    cancel: &Cancellation,
    mut visit: impl FnMut(
        BlockFrame,
        BlockCoverage,
        &mut dyn Iterator<Item = Result<BlockRecord, Refusal>>,
    ) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let Some(count) = NonZeroUsize::new(targets.len()) else {
        return Ok(());
    };
    let mut progress = ReplayProgress {
        target: targets.iter().max().copied().unwrap_or_default(),
        limit: key.digest.bytes,
        partial: false,
        replayed_through: 0,
        chroma_sequence: None,
        subsampling: None,
        presentation: None,
        capture_presentation: false,
    };
    let selection = operating_point_selection(key.selection).map_err(|e| decode_failed(&e))?;
    let settings = preview_decoder_settings(1, DecodeLimits::DEFAULT, GrainPolicy::Skip)
        .with_operating_point_selection(selection);
    let stopped = cancel.clone();
    let records = key.policy.records as usize;
    let request = BlockEvidenceRequest::new(
        move |location| absolute(location).is_some_and(|offset| targets.contains(&offset)),
        None,
        records,
        records * size_of::<BlockEvidenceRecord>(),
    )
    .with_frame_limit(count)
    .with_kind(NativeKind::Blocks)
    .with_cancellation(move || stopped.is_set());
    let (mut decoder, capture) =
        Decoder::new_with_block_evidence(settings, request).map_err(|e| decode_failed(&e))?;
    feed(&mut decoder, &capture, input, cancel, &mut progress, || {
        while let Some(report) = capture.take() {
            if cancel.is_set() {
                break;
            }
            let (frame, coverage) = metadata(&report)?;
            if let Some(frame) = frame {
                visit(frame, coverage, &mut report.records.iter().map(record))?;
            }
        }
        Ok(())
    })
}
