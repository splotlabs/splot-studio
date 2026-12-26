// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Keep the checked files open for the lifetime of a pair. Verification
//! checks the path and the original handle before and after each query.

use std::fs::File;
use std::path::PathBuf;

use studio_domain::blocks::BlockRect;
use studio_domain::job::{SourceFingerprint, SourceReader, WirePath};
use studio_domain::options::OptionValue;
use studio_domain::trace::pair::{
    Binding, COST_SCHEMA, PairFiles, PairId, PairRequest, PairSummary, Side,
};
use studio_domain::trace::{TraceAssociation, TraceManifest, TraceRefusal, TraceStatus};

use super::{Decisions, Sidecar, digest, stopped, unreadable};
use crate::output::FileId;
use crate::source::{self, FileChangeStamp};

struct Held {
    asked: WirePath,
    key: WirePath,
    path: PathBuf,
    file: File,
    id: FileId,
    stamp: FileChangeStamp,
    fingerprint: SourceFingerprint,
}

impl Held {
    fn open(asked: &WirePath, what: &str) -> Result<Self, TraceRefusal> {
        let mut key = asked.clone();
        source::resolve(&mut key).ok_or_else(|| unreadable(what, &"Cannot resolve the path."))?;
        let path = key
            .to_path_buf()
            .map_err(|error| unreadable(what, &error))?;
        let read = |error| unreadable(what, &error);
        if !path.metadata().map_err(read)?.is_file() {
            return Err(unreadable(what, &"Select a regular file."));
        }
        let file = source::open_verified(&path).map_err(read)?;
        let metadata = file.metadata().map_err(read)?;
        if !metadata.is_file() {
            return Err(unreadable(what, &"Select a regular file."));
        }
        Ok(Self {
            asked: asked.clone(),
            key,
            id: FileId::of_file(&file, &path).map_err(read)?,
            stamp: FileChangeStamp::of(&metadata),
            fingerprint: SourceFingerprint::of(&metadata),
            path,
            file,
        })
    }

    fn unchanged(&self) -> bool {
        source::still_names(&self.asked, Some(&self.key)).is_ok()
            && source::verified_file(
                &self.path,
                &self.id,
                self.fingerprint,
                &self.file,
                self.stamp,
            )
            .is_ok()
    }
}

fn incompatible(message: &str) -> TraceRefusal {
    TraceRefusal::Incompatible {
        message: message.into(),
    }
}

fn verified_source(
    job: &TraceAssociation,
    binding: &Binding,
    cancelled: &dyn Fn() -> bool,
) -> Result<Held, TraceRefusal> {
    // FFmpeg opens a pathname independently. Its decoded input cannot
    // be bound to the file descriptor used to compute the source digest.
    if binding.reader != SourceReader::Y4m {
        return Err(incompatible(
            "Verified pairing requires native Y4M captures.",
        ));
    }
    let source = Held::open(&job.source, "the source")?;
    if source.fingerprint != job.fingerprint {
        return Err(TraceRefusal::WrongSource);
    }
    let native = source::open_held(
        &source.path,
        job.fingerprint,
        job.video_stream,
        &source.file,
        source.stamp,
    )
    .map_err(|_| TraceRefusal::WrongSource)?;
    let actual = digest(&source.file, cancelled).map_err(|e| unreadable("the source", &e))?;
    if crate::trace::binding(&native.facts, actual) != *binding {
        return Err(TraceRefusal::WrongSource);
    }
    Ok(source)
}

struct Run {
    source: Held,
    output: Held,
    trace: Held,
    decisions: Decisions,
}

impl Run {
    fn open(
        job: &TraceAssociation,
        expected: [u8; 32],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Self, TraceManifest), TraceRefusal> {
        let trace = Held::open(&job.sidecar, "the trace file")?;
        let sidecar = Sidecar::read(&trace.file, cancelled)?;
        let manifest = sidecar.manifest();
        let binding = manifest
            .pairing
            .as_ref()
            .ok_or_else(|| incompatible("Pairing needs two new captures with source digests."))?;
        if sidecar.digest != expected {
            return Err(TraceRefusal::corrupt(
                "The trace differs from the job record.",
            ));
        }
        if manifest.engine != crate::build_identity() || binding.cost_schema != COST_SCHEMA {
            return Err(incompatible(
                "The engine build or cost schema is incompatible.",
            ));
        }
        if manifest.status != TraceStatus::Complete || manifest.dropped_events != 0 {
            return Err(incompatible("Pairing needs two complete captures."));
        }
        let source = verified_source(job, binding, cancelled)?;
        let output = Held::open(&job.output, "the output")?;
        let (decisions, manifest) = sidecar.check(
            job,
            &crate::job::options_identity(),
            &output.file,
            source.fingerprint,
            cancelled,
        )?;
        Ok((
            Self {
                source,
                output,
                trace,
                decisions,
            },
            manifest,
        ))
    }

    fn verify(&self) -> Result<(), TraceRefusal> {
        if !self.source.unchanged() {
            return Err(TraceRefusal::WrongSource);
        }
        if !self.output.unchanged() {
            return Err(TraceRefusal::WrongOutput);
        }
        if !self.trace.unchanged() {
            return Err(TraceRefusal::corrupt("The attached trace changed."));
        }
        Ok(())
    }
}

pub(crate) struct Pair {
    pub(crate) summary: PairSummary,
    a: Run,
    b: Run,
}

impl Pair {
    pub(crate) fn attach(
        request: &PairRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, TraceRefusal> {
        let (a, left) = Run::open(&request.a, request.id.a, cancelled)?;
        let (b, right) = Run::open(&request.b, request.id.b, cancelled)?;
        let files = [&a, &b].map(|run| PairFiles {
            source: run.source.key.clone(),
            output: run.output.key.clone(),
        });
        let summary = compatible(request.id, &left, &right, files)?;
        for (run, manifest) in [(&a, &left), (&b, &right)] {
            run.decisions.validate_scope(manifest, cancelled)?;
        }
        let pair = Self { summary, a, b };
        pair.verify(cancelled)?;
        Ok(pair)
    }

    pub(crate) fn verify(&self, cancelled: &dyn Fn() -> bool) -> Result<(), TraceRefusal> {
        if cancelled() {
            return Err(unreadable("the trace pair", &stopped()));
        }
        self.a.verify()?;
        self.b.verify()
    }

    pub(crate) fn sides(&self, selected: Side) -> (&Decisions, &Decisions) {
        match selected {
            Side::A => (&self.a.decisions, &self.b.decisions),
            Side::B => (&self.b.decisions, &self.a.decisions),
        }
    }
}

fn compatible(
    id: PairId,
    a: &TraceManifest,
    b: &TraceManifest,
    files: [PairFiles; 2],
) -> Result<PairSummary, TraceRefusal> {
    let Some(Binding {
        source,
        format,
        frame_rate,
        ..
    }) = &a.pairing
    else {
        return Err(TraceRefusal::WrongSource);
    };
    if a.pairing != b.pairing
        || a.identity.video_stream != b.identity.video_stream
        || a.identity.output_frames != b.identity.output_frames
        || !matches!(format.bit_depth, 8 | 10)
        || frame_rate.num == 0
        || frame_rate.den == 0
    {
        return Err(TraceRefusal::WrongSource);
    }
    // With resize, a coded sample has no direct source coordinate.
    if a.preprocessing.len() != studio_domain::trace::PREPROCESSING_KEYS.len()
        || a.preprocessing != b.preprocessing
        || [a, b]
            .iter()
            .any(|m| m.preprocessing != crate::trace::preprocessing(&m.effective))
        || !matches!(
            a.preprocessing.get("resize_denominator"),
            Some(OptionValue::None)
        )
        || [a, b].iter().any(|m| {
            m.effective.iter().any(|option| {
                option.key == "resize_schedule" && option.value != OptionValue::List(Vec::new())
            })
        })
    {
        return Err(TraceRefusal::WrongConfiguration);
    }
    let picture = BlockRect {
        x: 0,
        y: 0,
        width: format.width,
        height: format.height,
    };
    let end = |m: &TraceManifest| {
        (m.request.first_frame + m.request.frame_count).min(m.identity.output_frames)
    };
    if a.request.first_frame.max(b.request.first_frame) >= end(a).min(end(b))
        || a.request
            .region
            .unwrap_or(picture)
            .intersection(b.request.region.unwrap_or(picture))
            .and_then(|rect| rect.intersection(picture))
            .is_none()
    {
        return Err(incompatible("The captures have no common source region."));
    }
    Ok(PairSummary {
        id,
        files,
        source: source.clone(),
        video_stream: a.identity.video_stream,
        output_frames: a.identity.output_frames,
        picture,
        outputs: [a.identity.output.clone(), b.identity.output.clone()],
        requests: [a.request, b.request],
        codec_revision: a.identity.options.codec_revision.clone(),
    })
}
