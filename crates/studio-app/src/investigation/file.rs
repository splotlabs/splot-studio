// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The investigation file: one versioned JSON document with the journal's
//! view record ([`JournalView`]: the documents and their views, the
//! comparison, the notes, the bookmarks and the last quality measurement)
//! and where it was saved. Format 3 adds the measurement. Format 7 adds
//! the experiment. Format 8 adds the published file of an encode job.
//! Format 9 adds structural quality policies and measurements. Format 10
//! adds external reference inputs. Older formats open with the data their
//! versions support.
//!
//! A file to open is untrusted data. [`load`] only reads: it runs nothing,
//! fetches nothing and writes nothing. It refuses a file that is too large,
//! of another version, or over a count or length limit, before any of it is
//! used. A refused file changes nothing.
//!
//! Field rule. A file may hold only the fields that this build writes for
//! its values, at every depth. A file with another field is refused whole.
//! The journal reader is lenient instead: it is the private state of this
//! installation, a newer journal is refused by its version, and an extra
//! field there must not cost the user the saved view.
//!
//! Path policy. The file names media by absolute path. A path is used only
//! when it is a plain local path of this system: absolute, on a disk, with
//! no `..` part and no character that [`clean`] removes. When something is
//! at the path, it must be a regular file. Other references are left out
//! and counted. One relocation
//! is automatic: a file that was under the folder of the investigation file
//! when it was saved is looked for at the same relative place under the
//! folder that holds the investigation file now, and only when that place
//! does not lead out of that folder through a link. A relocated file is
//! only a candidate. The read of the document or the comparison then checks
//! its identity.

use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf, Prefix};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use studio_domain::analysis::SourceDigest;
use studio_domain::compare::metrics::MetricEnd;
use studio_domain::compare::scan::{ScanOutcome, ScanResult};
use studio_domain::compare::{
    DescribeInput, EncodeProvenance, ExternalReference, Reference, ReferenceFormat, StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::task::MAX_TASK_REPORT_BYTES;

use super::{Bookmark, MAX_BOOKMARK_NOTE, MAX_BOOKMARKS, MAX_LABEL, MAX_NOTES, Target, clean};
use crate::compare::SavedComparison;
use crate::compare::semantic::Selection;
use crate::experiment::{Experiment, Trial, TrialOutcome};
use crate::journal::{JournalOrigin, JournalView};
use crate::metrics::SavedMetrics;
use crate::publish::new_file;
use crate::recovery::{self, RestoredView};

const PRE_REFERENCE_VERSION: u32 = 9;
const EXTERNAL_REFERENCE_VERSION: u32 = 10;
const FIRST_DIFFERENCE_VERSION: u32 = 11;
const VMAF_METRICS_VERSION: u32 = 12;

/// The newest investigation file format this build reads. Format 2 adds the
/// selected position of the comparison. Format 3 adds the last quality
/// measurement. Format 4 adds decision bookmarks. Format 5 adds the details
/// tab, the operating point and the film grain policy of each document, the
/// timeline layout of Analyze, and the decoder block of a stream bookmark.
/// Format 6 adds the surface and the zoom of each document view, and the
/// picture view of the comparison.
/// Format 7 adds the experiment with its trials and results. Format 8 adds
/// the published file of an encode job: its size, modification time,
/// native identity and digest. Format 9 adds structural quality policies
/// and measurements to Compare and experiments. Format 10 adds external
/// reference inputs. Format 11 adds first-difference results and bookmarks.
/// Format 12 adds VMAF quality policies, runtime identities and pooled scores.
/// Format 13 adds a semantic selection with the saved pair.
/// Format 14 adds a sample operation to stream bookmarks.
/// Format 15 adds the BD-rate method and trial selection.
/// Format 16 adds a link to one encoder trace pair.
/// Format 17 adds native canvas comparison bookmarks.
/// Studio writes format 9 unless the data requires a newer format.
pub const VERSION: u32 = 17;

/// The oldest investigation file format this build reads.
pub const OLDEST_VERSION: u32 = 1;

/// The file name the Save dialog suggests.
pub const FILE_NAME: &str = "Investigation.splot-investigation.json";

/// The largest investigation file this build writes or reads.
pub const MAX_FILE_BYTES: u64 = 1 << 20;

pub(super) const READ_CHUNK_BYTES: usize = 16 << 10;

/// The most documents a file can list. The workspace restores four.
const MAX_DOCUMENTS: usize = 16;

/// The most options the encode job of one comparison side can record.
const MAX_OPTIONS: usize = 4096;

/// The most characters of a version or revision text.
const MAX_REVISION: usize = 64;

/// The most characters of the failure message of a saved measurement.
const MAX_MESSAGE: usize = 1024;

/// Why an investigation file was not written or not opened.
#[derive(Debug)]
pub enum FileError {
    /// The file cannot be read or safely created.
    File(io::Error),
    /// The data is larger than [`MAX_FILE_BYTES`].
    Size,
    /// The CLI result exceeds its format's byte limit.
    ResultSize,
    /// The CLI result uses a schema this version of Studio cannot read.
    ResultSchema(u32),
    /// A field of a CLI result is malformed.
    Result(&'static str),
    /// The data is not an investigation file.
    Format(serde_json::Error),
    /// The file has a format version that this build does not read.
    Version(u32),
    /// A count or a length in the file is over its limit, or a value is malformed.
    Limit(&'static str),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                f.write_str("A file already uses this name. Choose a new name.")
            }
            Self::File(error) => write!(f, "Cannot read or create the file. {error}"),
            Self::Size => write!(
                f,
                "Use an investigation file of at most {MAX_FILE_BYTES} bytes."
            ),
            Self::ResultSize => write!(
                f,
                "Use a CLI result of at most {MAX_TASK_REPORT_BYTES} bytes."
            ),
            Self::ResultSchema(version) => {
                write!(f, "Studio cannot open CLI result schema {version}.")
            }
            Self::Result(what) => write!(f, "The CLI result has {what}. Studio cannot open it."),
            // The parser message can repeat text of the file. Only the place is shown.
            Self::Format(error) => write!(
                f,
                "Use a valid investigation file. The problem is at line {}, column {}.",
                error.line(),
                error.column()
            ),
            Self::Version(version) => write!(
                f,
                "This file uses investigation format {version}. This version of Studio reads \
                 formats {OLDEST_VERSION} to {VERSION}."
            ),
            Self::Limit(what) => write!(
                f,
                "This investigation file has {what}. Studio does not open it."
            ),
        }
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Format(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}

impl From<serde_json::Error> for FileError {
    fn from(error: serde_json::Error) -> Self {
        Self::Format(error)
    }
}

/// Only the field that must be readable at every version.
#[derive(Deserialize)]
struct Header {
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvestigationFile {
    version: u32,
    /// The version of Studio that saved the file.
    app_version: String,
    /// The Splot revision of the engine at the save, when it had answered.
    codec_revision: Option<String>,
    /// The folder the file was saved in.
    root: WirePath,
    view: JournalView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_difference: Option<Box<ScanResult>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    semantic: Option<Selection>,
}

/// What a save writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The documents and their views, the comparison, the notes and the bookmarks.
    pub view: JournalView,
    /// The Splot revision of the engine, when it has answered.
    pub codec_revision: Option<String>,
    /// The first-difference result and its comparison policy.
    pub first_difference: Option<Box<ScanResult>>,
    /// A selection to replay only after verification of the saved pair.
    pub semantic: Option<Selection>,
}

/// An opened investigation file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The documents, the comparison, the notes and the bookmarks. Nothing
    /// about a media file is in it.
    pub view: RestoredView,
    /// The Splot revision of the engine that saved the file.
    pub codec_revision: Option<String>,
    /// The first-difference result and its comparison policy.
    pub first_difference: Option<Box<ScanResult>>,
    /// A selection to replay only after verification of the saved pair.
    pub semantic: Option<Selection>,
    /// The documents and comparisons left out by the path policy.
    pub refused: usize,
    /// Whether the refused items include the BD-rate reference.
    pub refused_reference: bool,
    /// The files found under the folder of the investigation file.
    pub relocated: usize,
}

/// Writes the investigation to a new file at `path`. The file holds no
/// media. Every document is recorded as a plain file: a queue item of this
/// system means nothing in a file that another system can open.
///
/// This needs a file system that can publish a new hard link in the folder.
/// With `staging`, the journal records its temporary file first. The result
/// says when that record failed.
///
/// # Errors
/// When the investigation is over a limit or the file cannot be created.
/// An existing file is never replaced.
pub fn save(
    path: &Path,
    snapshot: Snapshot,
    staging: Option<&crate::journal::Staging>,
) -> Result<crate::publish::Saved, FileError> {
    let path = std::path::absolute(path)?;
    let root = path.parent().unwrap_or(Path::new(""));
    let Snapshot {
        mut view,
        codec_revision,
        first_difference,
        semantic,
    } = snapshot;
    let shown = view
        .documents
        .get(view.shown_document)
        .map(|doc| doc.source.clone());
    let mut sources: Vec<WirePath> = Vec::new();
    view.documents.retain_mut(|doc| {
        doc.origin = JournalOrigin::File;
        let first = !sources.contains(&doc.source);
        sources.push(doc.source.clone());
        first
    });
    view.shown_document = shown
        .and_then(|shown| view.documents.iter().position(|doc| doc.source == shown))
        .unwrap_or(0);
    for trial in view.experiment.iter_mut().flat_map(|e| &mut e.trials) {
        trial.item = None;
    }
    let file = InvestigationFile {
        version: if view.investigation.has_canvases() {
            VERSION
        } else if view.investigation.trace_pair.is_some() {
            16
        } else if view.curves.is_some() {
            15
        } else if view.investigation.has_operation() {
            14
        } else if semantic.is_some() {
            13
        } else if view.has_vmaf_metrics() {
            VMAF_METRICS_VERSION
        } else if first_difference.is_some() || view.investigation.has_mismatch_bookmark() {
            FIRST_DIFFERENCE_VERSION
        } else if view.has_external_reference() {
            EXTERNAL_REFERENCE_VERSION
        } else {
            PRE_REFERENCE_VERSION
        },
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        codec_revision,
        root: WirePath::from_path(root),
        view,
        first_difference,
        semantic,
    };
    // The same limits as an open, so a saved file always opens.
    check(&file)?;
    // Indentation alone can push two four-point curves past the file limit.
    let mut bytes = serde_json::to_vec(&file)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FileError::Size);
    }
    Ok(new_file(&path, &bytes, staging)?)
}

/// Reads the investigation file at `path`. Nothing is written and no media
/// file is opened.
///
/// # Errors
/// When the file is not a regular file, is too large, has another format
/// version, is malformed or is over a limit.
pub fn load(path: &Path) -> Result<Loaded, FileError> {
    let bytes = read_bounded(path, MAX_FILE_BYTES)?;
    let path = std::path::absolute(path)?;
    parse(&bytes, path.parent().unwrap_or(Path::new("")))
}

/// Open a user-selected regular file without following its final component.
pub(super) fn open_regular(path: &Path) -> Result<fs::File, FileError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(regular_file_required());
    }
    open_regular_handle(path)
}

fn open_regular_handle(path: &Path) -> Result<fs::File, FileError> {
    let file = crate::open::read_options_no_follow().open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(regular_file_required());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(regular_file_required());
        }
    }
    Ok(file)
}

fn regular_file_required() -> FileError {
    FileError::File(io::Error::other("Select a regular file."))
}

pub(crate) fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>, FileError> {
    let file = open_regular(path)?;
    if file.metadata()?.len() > max {
        return Err(FileError::Size);
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(FileError::Size);
    }
    Ok(bytes)
}

pub(super) fn read_open_bytes(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, FileError> {
    check_cancelled(cancelled)?;
    let file = open_regular(path)?;
    if file.metadata()?.len() > MAX_TASK_REPORT_BYTES as u64 {
        return Err(FileError::ResultSize);
    }
    read_open_contents(file, cancelled)
}

fn read_open_contents(
    mut reader: impl Read,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, FileError> {
    let mut bytes = Vec::new();
    let prefix = MAX_FILE_BYTES + 1;
    append_bounded(&mut reader, &mut bytes, prefix, cancelled)?;
    if bytes.len() as u64 <= MAX_FILE_BYTES {
        return Ok(bytes);
    }
    if super::offline::is_report(&bytes) || has_native_prefix(&bytes) {
        return Err(FileError::Size);
    }
    let max = MAX_TASK_REPORT_BYTES as u64;
    append_bounded(reader, &mut bytes, max + 1 - prefix, cancelled)?;
    if bytes.len() as u64 > max {
        return Err(FileError::ResultSize);
    }
    Ok(bytes)
}

fn append_bounded(
    reader: impl Read,
    bytes: &mut Vec<u8>,
    count: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), FileError> {
    let mut reader = reader.take(count);
    let mut chunk = [0; READ_CHUNK_BYTES];
    loop {
        check_cancelled(cancelled)?;
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), FileError> {
    if cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Studio stopped reading the file.",
        )
        .into());
    }
    Ok(())
}

// A CLI report cannot contain these native fields. If the prefix does
// not identify the format, keep the CLI budget for reordered reports.
fn has_native_prefix(bytes: &[u8]) -> bool {
    #[derive(Deserialize)]
    #[serde(field_identifier, rename_all = "snake_case")]
    enum Field {
        Version,
        View,
        Root,
        AppVersion,
        CodecRevision,
        #[serde(other)]
        Other,
    }

    struct Probe<'a>(&'a mut bool);

    impl<'de> Visitor<'de> for Probe<'_> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a file header")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut field = map.next_key()?;
            if matches!(field, Some(Field::CodecRevision)) {
                map.next_value::<IgnoredAny>()?;
                field = map.next_key()?;
            }
            *self.0 = matches!(
                field,
                Some(Field::Version | Field::View | Field::Root | Field::AppVersion)
            );
            Ok(())
        }
    }

    let mut native = false;
    // The visitor stops before the first format-specific value. The full
    // parser checks the complete document after the read.
    let _ = serde_json::Deserializer::from_slice(bytes).deserialize_map(Probe(&mut native));
    native
}

fn clean_record(record: &mut super::Record) {
    record.notes = clean(&record.notes, MAX_NOTES, true);
    for Bookmark { note, target } in &mut record.bookmarks {
        *note = clean(note, MAX_BOOKMARK_NOTE, false);
        let (name, element) = target.labels_mut();
        *name = clean(name, MAX_LABEL, false);
        if let Some(element) = element {
            *element = clean(element, MAX_LABEL, false);
        }
    }
}

/// The investigation in `bytes`, for a file in folder `root`.
pub(super) fn parse(bytes: &[u8], root: &Path) -> Result<Loaded, FileError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FileError::Size);
    }
    let Header { version } = serde_json::from_slice(bytes)?;
    if !(OLDEST_VERSION..=VERSION).contains(&version) {
        return Err(FileError::Version(version));
    }
    let mut file: InvestigationFile = serde_json::from_slice(bytes)?;
    check_format(version, bytes, &file)?;
    check(&file)?;

    clean_record(&mut file.view.investigation);
    let saved_root = file.root.to_path_buf().ok().filter(|p| plain_local(p));
    let mut places = Places {
        saved_root: saved_root.as_deref(),
        root,
        relocated: 0,
    };
    let mut refused = 0;
    let view = &mut file.view;
    let mut shown = 0;
    let mut kept = Vec::with_capacity(view.documents.len());
    for (at, mut doc) in std::mem::take(&mut view.documents).into_iter().enumerate() {
        // An investigation file cannot claim a queue item of this system.
        doc.origin = JournalOrigin::File;
        if places.settle(&mut doc.source) {
            if at == view.shown_document {
                shown = kept.len();
            }
            kept.push(doc);
        } else {
            refused += 1;
        }
    }
    view.documents = kept;
    view.shown_document = shown;
    if let Some(saved) = &mut view.comparison {
        let read = comparison_paths(saved)
            .into_iter()
            .all(|path| places.settle(path));
        // The identity names the files that were counted just now.
        let found = places.relocated;
        let named = identity_paths(saved)
            .into_iter()
            .all(|path| places.settle(path));
        places.relocated = found;
        if !(read && named) {
            view.comparison = None;
            refused += 1;
        }
    }
    if let Some(saved) = &mut view.metrics {
        if let MetricEnd::Failed { message, .. } = &mut saved.end {
            *message = clean(message, MAX_MESSAGE, false);
        }
        // The identity names the same files as the comparison. They are
        // not counted again.
        let found = places.relocated;
        let identity = &mut saved.request.identity;
        let named = [&mut identity.a.input, &mut identity.b.input]
            .into_iter()
            .all(|input| places.settle(input_path(input)));
        places.relocated = found;
        if !named {
            view.metrics = None;
            refused += 1;
        }
    }
    for mark in &mut view.investigation.bookmarks {
        if let Target::Mismatch { result, .. } = &mut mark.target {
            settle_scan(result, &mut places);
        }
    }
    if let Some(result) = &mut file.first_difference
        && (view.comparison.is_none() || !settle_scan(result, &mut places))
    {
        file.first_difference = None;
    }
    if let Some(experiment) = &mut view.experiment
        && !settle_experiment(experiment, &mut places)
    {
        view.experiment = None;
        view.curves = None;
        refused += 1;
    }
    if let Some(pair) = &mut view.investigation.trace_pair
        && !pair.settle(&mut places)
    {
        view.investigation.trace_pair = None;
        refused += 1;
    }
    let refused_reference = refuse_reference(view, &mut places);
    Ok(Loaded {
        refused_reference,
        relocated: places.relocated,
        view: recovery::view(&file.view),
        first_difference: file.first_difference,
        semantic: file.semantic.filter(|_| file.view.comparison.is_some()),
        codec_revision: file
            .codec_revision
            .map(|revision| clean(&revision, MAX_REVISION, false)),
        refused: refused + usize::from(refused_reference),
    })
}

/// Refuses a field that this build does not write, and a value that the
/// format `version` of the file does not have.
fn check_format(version: u32, bytes: &[u8], file: &InvestigationFile) -> Result<(), FileError> {
    // The embedded journal and domain types ignore a field that they do not
    // know. A field that this build does not write back is such a field.
    let given: serde_json::Value = serde_json::from_slice(bytes)?;
    let written: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(&file)?)?;
    if !written_back(&given, &written) {
        return Err(FileError::Limit("a field that Studio does not write"));
    }
    let view = &given["view"];
    let format_5 = view.get("layout").is_some()
        || view["documents"].as_array().is_some_and(|docs| {
            docs.iter().any(|doc| {
                ["tab", "layer", "grain"]
                    .iter()
                    .any(|n| doc["read"].get(n).is_some())
            })
        });
    let format_6 = view["comparison"].get("view").is_some()
        || view["documents"].as_array().is_some_and(|docs| {
            docs.iter().any(|doc| {
                ["surface", "zoom"]
                    .iter()
                    .any(|n| doc["read"].get(n).is_some())
            })
        });
    if (version < 5 && format_5) || (version < 6 && format_6) {
        return Err(FileError::Limit("a view value in a format that has none"));
    }
    let marks = &file.view.investigation.bookmarks;
    if version < 4 && marks.iter().any(|mark| mark.target.decision().is_some()) {
        return Err(FileError::Limit(
            "a decision bookmark in a format that has none",
        ));
    }
    let deep = marks
        .iter()
        .any(|mark| matches!(mark.target, Target::Stream { block: Some(_), .. }));
    if version < 5 && deep {
        return Err(FileError::Limit(
            "a block bookmark in a format that has none",
        ));
    }
    if version < 7 && file.view.experiment.is_some() {
        return Err(FileError::Limit("an experiment in a format that has none"));
    }
    if version < 8 && encode_jobs(&file.view).any(|job| job.file.is_some()) {
        return Err(FileError::Limit(
            "a published file in a format that has none",
        ));
    }
    if version < PRE_REFERENCE_VERSION && file.view.has_structural_metrics() {
        return Err(FileError::Limit(
            "a structural quality metric in a format that has none",
        ));
    }
    if version < EXTERNAL_REFERENCE_VERSION && file.view.has_external_reference() {
        return Err(FileError::Limit(
            "an external reference in a format that has none",
        ));
    }
    if version < FIRST_DIFFERENCE_VERSION
        && (file.first_difference.is_some() || file.view.investigation.has_mismatch_bookmark())
    {
        return Err(FileError::Limit(
            "a first-difference result or bookmark in a format that has none",
        ));
    }
    if version < 17 && file.view.investigation.has_canvases() {
        return Err(FileError::Limit(
            "a canvas comparison in a format that has none",
        ));
    }
    if version < 16 && file.view.investigation.trace_pair.is_some() {
        return Err(FileError::Limit("a trace pair in a format that has none"));
    }
    if version < 15 && file.view.curves.is_some() {
        return Err(FileError::Limit(
            "a BD-rate selection in a format that has none",
        ));
    }
    if version < 14 && file.view.investigation.has_operation() {
        return Err(FileError::Limit(
            "a sample operation in a format that has none",
        ));
    }
    if version < 13 && file.semantic.is_some() {
        return Err(FileError::Limit(
            "a semantic selection in a format that has none",
        ));
    }
    if version < VMAF_METRICS_VERSION && file.view.has_vmaf_metrics() {
        return Err(FileError::Limit(
            "a VMAF quality measurement in a format that has none",
        ));
    }
    Ok(())
}

/// The encode jobs of the compared streams and of the experiment trials.
fn encode_jobs(view: &JournalView) -> impl Iterator<Item = &EncodeProvenance> {
    let compared = view.comparison.iter().flat_map(|saved| {
        let a = match &saved.setup.a {
            Reference::Stream(a) => Some(a),
            Reference::EncodeSource | Reference::External(_) => None,
        };
        a.into_iter().chain([&saved.setup.b])
    });
    let trials = view
        .experiments()
        .flat_map(|experiment| &experiment.trials)
        .filter_map(Trial::result);
    compared
        .chain(trials)
        .filter_map(|stream| stream.encode.as_deref())
}

pub(super) fn valid_digest(digest: &SourceDigest) -> bool {
    digest.sha256.len() == 64
        && digest
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check(file: &InvestigationFile) -> Result<(), FileError> {
    let long = |text: &str, max: usize| text.chars().nth(max).is_some();
    let digest = valid_digest;
    let malformed =
        || FileError::Limit("a SHA-256 value that is not 64 lowercase hexadecimal digits");
    if long(&file.app_version, MAX_REVISION)
        || file
            .codec_revision
            .as_ref()
            .is_some_and(|revision| long(revision, MAX_REVISION))
    {
        return Err(FileError::Limit("a version text that is too long"));
    }
    let view = &file.view;
    if view.documents.len() > MAX_DOCUMENTS {
        return Err(FileError::Limit("too many streams"));
    }
    let tabs = 0..=crate::analysis::DETAILS_TABS;
    if !view
        .documents
        .iter()
        .filter_map(|doc| doc.read.as_ref())
        .all(|read| tabs.contains(&read.tab))
    {
        return Err(FileError::Limit("a details tab that Studio does not have"));
    }
    check_picture_views(view)?;
    if !view
        .documents
        .iter()
        .filter_map(|doc| doc.read.as_ref()?.digest.as_ref())
        .chain(encode_jobs(view).filter_map(|job| Some(&job.file.as_ref()?.digest)))
        .all(digest)
    {
        return Err(malformed());
    }
    let record = &view.investigation;
    if let Some(pair) = &record.trace_pair {
        pair.validate().map_err(FileError::Limit)?;
    }
    if long(&record.notes, MAX_NOTES) {
        return Err(FileError::Limit("notes that are too long"));
    }
    if record.bookmarks.len() > MAX_BOOKMARKS {
        return Err(FileError::Limit("too many bookmarks"));
    }
    for Bookmark { note, target } in &record.bookmarks {
        let (name, element) = target.labels();
        if long(note, MAX_BOOKMARK_NOTE)
            || long(name, MAX_LABEL)
            || element.is_some_and(|text| long(text, MAX_LABEL))
        {
            return Err(FileError::Limit("a bookmark text that is too long"));
        }
        if target.digest().is_some_and(|value| !digest(value)) {
            return Err(malformed());
        }
        check_target(target)?;
        if let Target::Mismatch { result, .. } = target {
            check_scan(result)?;
        }
    }
    // The same limit as a layout that the user enters to import a reference.
    let layout_fits = |reference: &ExternalReference| match &reference.format {
        ReferenceFormat::Raw(layout) => serde_json::to_vec(layout)
            .is_ok_and(|json| json.len() <= crate::compare::MAX_LAYOUT_BYTES),
        ReferenceFormat::Y4m => true,
    };
    if !view.external_references().all(layout_fits) {
        return Err(FileError::Limit("a raw reference layout that is too long"));
    }
    check_selections(file)?;
    if let Some(saved) = &view.comparison {
        check_comparison(saved, &long)?;
    }
    if let Some(saved) = &view.metrics {
        check_metrics(saved, &long, &digest, &malformed)?;
    }
    if let Some(curves) = &view.curves {
        curves
            .validate(view.experiment.as_ref())
            .map_err(FileError::Limit)?;
    }
    for experiment in view.experiments() {
        check_experiment(experiment, &long, &digest, &malformed)?;
    }
    Ok(())
}

fn check_selections(file: &InvestigationFile) -> Result<(), FileError> {
    let view = &file.view;
    if let Some(selection) = file.semantic
        && (!selection.valid()
            || !view.comparison.as_ref().is_some_and(|pair| {
                pair.position == Some(selection.position)
                    && matches!(pair.setup.a, Reference::Stream(_))
                    && pair
                        .identity
                        .as_ref()
                        .is_some_and(|id| id.a.digest.is_some() && id.b.digest.is_some())
            }))
    {
        return Err(FileError::Limit("an invalid semantic selection"));
    }
    if let Some(result) = &file.first_difference {
        if view.comparison.is_none() {
            return Err(FileError::Limit(
                "a first-difference result without a comparison",
            ));
        }
        check_scan(result)?;
    }
    Ok(())
}

impl super::SavedPair {
    fn settle(&mut self, places: &mut Places<'_>) -> bool {
        self.streams.iter_mut().all(|stream| {
            places.settle(&mut stream.path)
                && stream
                    .encode
                    .as_mut()
                    .is_some_and(|job| places.settle(&mut job.source.path))
        })
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.id.a == self.id.b || !self.cursor.valid() {
            return Err("an invalid trace pair or selection");
        }
        for stream in &self.streams {
            let job = stream
                .encode
                .as_ref()
                .ok_or("a trace without an encode job")?;
            let file = job
                .file
                .as_ref()
                .ok_or("a trace without an output digest")?;
            if stream.selection != studio_domain::layers::LayerDecodeSelection::Default
                || job.codec.is_none()
                || !job.effective.is_empty()
                || job.frames == 0
                || job.bytes == 0
                || file.digest.bytes != job.bytes
                || file.fingerprint.len != job.bytes
                || !valid_digest(&file.digest)
                || job.requested.values.len() > MAX_OPTIONS
                || !serde_json::to_value((&job.codec, &job.requested.values))
                    .is_ok_and(|v| plain_text(&v))
            {
                return Err("an invalid trace job");
            }
        }
        Ok(())
    }
}

fn check_comparison(
    saved: &crate::compare::SavedComparison,
    long: &dyn Fn(&str, usize) -> bool,
) -> Result<(), FileError> {
    let streams = match &saved.setup.a {
        Reference::Stream(a) => vec![a, &saved.setup.b],
        Reference::EncodeSource | Reference::External(_) => vec![&saved.setup.b],
    };
    for job in streams.iter().filter_map(|s| s.encode.as_deref()) {
        if job.requested.values.len() > MAX_OPTIONS || job.effective.len() > MAX_OPTIONS {
            return Err(FileError::Limit("too many encoder options"));
        }
        // The Compare workspace shows these texts before it reads a file.
        let shown = (&job.codec, &job.requested.values, &job.effective);
        if !serde_json::to_value(shown).is_ok_and(|value| plain_text(&value)) {
            return Err(FileError::Limit(
                "an encoder setting text that Studio cannot show",
            ));
        }
    }
    if saved
        .position
        .is_some_and(|position| position.a.is_none() && position.b.is_none())
    {
        return Err(FileError::Limit(
            "a comparison position that names no picture",
        ));
    }
    let revision = saved.identity.as_ref().map(|i| i.codec_revision.as_str());
    if revision.is_some_and(|text| long(text, MAX_REVISION)) {
        return Err(FileError::Limit("a version text that is too long"));
    }
    Ok(())
}

/// The limits of an experiment, with the text and digest rules of [`check`].
fn check_experiment(
    experiment: &Experiment,
    long: &dyn Fn(&str, usize) -> bool,
    digest: &dyn Fn(&SourceDigest) -> bool,
    malformed: &dyn Fn() -> FileError,
) -> Result<(), FileError> {
    experiment.validate().map_err(FileError::Limit)?;
    if long(&experiment.codec.codec_revision, MAX_REVISION) {
        return Err(FileError::Limit("a version text that is too long"));
    }
    for trial in &experiment.trials {
        let job = trial.result().and_then(|result| result.encode.as_deref());
        let shown = (
            &trial.job.settings.values,
            job.map(|job| (&job.codec, &job.requested.values, &job.effective)),
        );
        if !serde_json::to_value(shown).is_ok_and(|value| plain_text(&value)) {
            return Err(FileError::Limit(
                "an encoder setting text that Studio cannot show",
            ));
        }
        if let Some(saved) = &trial.metrics {
            check_metrics(saved, long, digest, malformed)?;
        }
    }
    Ok(())
}

/// The limits of the picture views: a zoom that the viewer offers, and a
/// comparison view whose zoom, wipe and gain are values of the area.
fn check_picture_views(view: &JournalView) -> Result<(), FileError> {
    if !view
        .documents
        .iter()
        .filter_map(|doc| doc.read.as_ref())
        .all(|read| crate::preview::ZOOMS.contains(&read.zoom))
    {
        return Err(FileError::Limit("a picture zoom that Studio does not have"));
    }
    if view
        .comparison
        .as_ref()
        .is_some_and(|saved| !saved.view.is_valid())
    {
        return Err(FileError::Limit(
            "a comparison view with a value outside its limits",
        ));
    }
    Ok(())
}

// A rejected reference must not hide valid trials of the current experiment.
// Keep a selection that used only the current presets.
fn refuse_reference(view: &mut JournalView, places: &mut Places<'_>) -> bool {
    let Some(selection) = &mut view.curves else {
        return false;
    };
    if let Some(reference) = selection.saved_reference_mut()
        && !settle_experiment(reference, places)
    {
        selection.reference = None;
        if selection.validate(view.experiment.as_ref()).is_err() {
            view.curves = None;
        }
        return true;
    }
    false
}

/// Cleans the text of an experiment from a file and applies the path
/// policy to its files. `false` refuses the experiment.
fn settle_experiment(experiment: &mut Experiment, places: &mut Places<'_>) -> bool {
    experiment.codec.codec_revision = clean(&experiment.codec.codec_revision, MAX_REVISION, false);
    // A queue item of the system that saved the file means nothing here.
    for trial in &mut experiment.trials {
        trial.item = None;
        if let Some(MetricEnd::Failed { message, .. }) = trial.metrics.as_mut().map(|m| &mut m.end)
        {
            *message = clean(message, MAX_MESSAGE, false);
        }
        if let Some(
            TrialOutcome::Failed { message }
            | TrialOutcome::Lost { message }
            | TrialOutcome::NotRun { message },
        ) = &mut trial.outcome
        {
            *message = clean(message, MAX_MESSAGE, false);
        }
        if let Some(text) = &mut trial.unmeasured {
            *text = clean(text, MAX_MESSAGE, false);
        }
    }
    // The trials name the files of the experiment again. They are not counted again.
    let found = places.relocated;
    let named = experiment_paths(experiment)
        .into_iter()
        .all(|path| places.settle(path));
    places.relocated = found;
    named && experiment.validate().is_ok()
}

/// Every path that an experiment names.
fn experiment_paths(experiment: &mut Experiment) -> Vec<&mut WirePath> {
    let mut paths = vec![&mut experiment.source.path];
    for trial in &mut experiment.trials {
        paths.push(&mut trial.job.source);
        paths.push(&mut trial.job.destination);
        if let Some(TrialOutcome::Completed { result, .. }) = &mut trial.outcome {
            paths.push(&mut result.path);
            if let Some(job) = &mut result.encode {
                paths.push(&mut job.source.path);
            }
        }
        if let Some(saved) = &mut trial.metrics {
            let identity = &mut saved.request.identity;
            paths.push(input_path(&mut identity.a.input));
            paths.push(input_path(&mut identity.b.input));
        }
    }
    paths
}

/// The limits of the evidence identity of a bookmark.
fn check_target(target: &Target) -> Result<(), FileError> {
    match target {
        Target::Canvases { pair, .. } if !pair.valid() => {
            Err(FileError::Limit("an invalid canvas bookmark"))
        }
        Target::Decision { block, request, .. }
            if block.is_some_and(|block| !block.coded.is_valid()) || !request.is_valid() =>
        {
            Err(FileError::Limit(
                "a decision bookmark with a value outside its limits",
            ))
        }
        Target::Stream {
            operation: Some(op),
            block,
            offset,
            digest,
            ..
        } if block.is_some()
            || *offset >= digest.bytes
            || !op.valid(*offset)
            || !super::task_result::valid_revision(&op.codec) =>
        {
            Err(FileError::Limit("an invalid sample operation bookmark"))
        }
        Target::Stream {
            block: Some(block), ..
        } if !block.is_valid()
            || clean(&block.codec_revision, MAX_REVISION, false) != block.codec_revision =>
        {
            Err(FileError::Limit(
                "a block bookmark with a value outside its limits",
            ))
        }
        Target::Mismatch { result, .. }
            if !matches!(result.outcome, ScanOutcome::FirstMismatch { .. }) =>
        {
            Err(FileError::Limit(
                "a first-difference bookmark without a mismatch",
            ))
        }
        _ => Ok(()),
    }
}

fn check_scan(result: &ScanResult) -> Result<(), FileError> {
    let revision = &result.identity.codec_revision;
    if !result.is_valid() || clean(revision, MAX_REVISION, false) != *revision {
        return Err(FileError::Limit(
            "a first-difference result that is not valid",
        ));
    }
    Ok(())
}

/// The comparison controls which files Studio reads. These paths only
/// identify evidence, so a relocation does not count them again.
fn settle_scan(result: &mut ScanResult, places: &mut Places<'_>) -> bool {
    let found = places.relocated;
    let identity = &mut result.identity;
    let named = [&mut identity.a.input, &mut identity.b.input]
        .into_iter()
        .all(|input| places.settle(input_path(input)));
    places.relocated = found;
    named
}

/// The limits of a saved measurement, with the text and digest rules of [`check`].
fn check_metrics(
    saved: &SavedMetrics,
    long: &dyn Fn(&str, usize) -> bool,
    digest: &dyn Fn(&SourceDigest) -> bool,
    malformed: &dyn Fn() -> FileError,
) -> Result<(), FileError> {
    let identity = &saved.request.identity;
    if !identity
        .a
        .digest
        .iter()
        .chain(&identity.b.digest)
        .all(digest)
    {
        return Err(malformed());
    }
    if long(&identity.codec_revision, MAX_REVISION) {
        return Err(FileError::Limit("a version text that is too long"));
    }
    if let MetricEnd::Failed { message, .. } = &saved.end
        && long(message, MAX_MESSAGE)
    {
        return Err(FileError::Limit("a measurement message that is too long"));
    }
    if let Some(runtime) = &saved.vmaf_runtime {
        let hex64 = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if long(&runtime.build.source_tag, MAX_REVISION)
            || long(&runtime.build.library_version, MAX_REVISION)
            || !hex64(&runtime.build.source_archive_sha256)
            || !hex64(&runtime.build.library_sha256)
            || !hex64(&runtime.model_sha256)
        {
            return Err(FileError::Limit(
                "a VMAF runtime identity outside its limits",
            ));
        }
    }
    saved
        .validate()
        .map_err(|_| FileError::Limit("a quality measurement that is not valid"))
}

/// Whether each field name of `given`, at each depth, is also a field of
/// `written`: the same file as this build writes it.
fn written_back(given: &serde_json::Value, written: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (given, written) {
        (Value::Object(given), Value::Object(written)) => given.iter().all(|(name, value)| {
            written
                .get(name)
                .is_some_and(|written| written_back(value, written))
        }),
        (Value::Array(given), Value::Array(written)) => {
            given.len() == written.len()
                && given.iter().zip(written).all(|(g, w)| written_back(g, w))
        }
        (Value::Object(_) | Value::Array(_), _) => false,
        _ => true,
    }
}

/// Whether each name and text in `value` is short and has nothing that
/// [`clean`] removes.
fn plain_text(value: &serde_json::Value) -> bool {
    let plain = |text: &str| clean(text, MAX_LABEL, false) == text;
    match value {
        serde_json::Value::String(text) => plain(text),
        serde_json::Value::Array(values) => values.iter().all(plain_text),
        serde_json::Value::Object(fields) => fields
            .iter()
            .all(|(name, value)| plain(name) && plain_text(value)),
        _ => true,
    }
}

/// Every path a saved comparison can make the engine read.
fn comparison_paths(saved: &mut SavedComparison) -> Vec<&mut WirePath> {
    fn stream<'a>(input: &'a mut StreamInput, paths: &mut Vec<&'a mut WirePath>) {
        paths.push(&mut input.path);
        if let Some(job) = &mut input.encode {
            paths.push(&mut job.source.path);
        }
    }
    let mut paths = Vec::new();
    stream(&mut saved.setup.b, &mut paths);
    match &mut saved.setup.a {
        Reference::Stream(a) => stream(a, &mut paths),
        Reference::External(reference) => paths.push(&mut reference.path),
        Reference::EncodeSource => {}
    }
    paths
}

/// The same files as the saved identity names them. They follow the same
/// policy, so a relocated pair is not reported as changed for its path alone.
fn identity_paths(saved: &mut SavedComparison) -> Vec<&mut WirePath> {
    let Some(identity) = &mut saved.identity else {
        return Vec::new();
    };
    [&mut identity.a.input, &mut identity.b.input]
        .into_iter()
        .map(input_path)
        .collect()
}

const fn input_path(input: &mut DescribeInput) -> &mut WirePath {
    match input {
        DescribeInput::Source { source } => &mut source.path,
        DescribeInput::Stream { path, .. } => path,
        DescribeInput::Reference { reference } => &mut reference.path,
    }
}

/// Whether `path` is an absolute path on a local disk with no `..` part.
/// A network share path would make an open reach another machine.
pub(crate) fn plain_local(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|part| match part {
            Component::Normal(_) | Component::RootDir => true,
            Component::Prefix(prefix) => {
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            Component::CurDir | Component::ParentDir => false,
        })
}

/// Where the investigation file was saved and where it is now.
struct Places<'a> {
    saved_root: Option<&'a Path>,
    root: &'a Path,
    relocated: usize,
}

impl Places<'_> {
    /// Applies the path policy to one reference. `false` refuses it.
    fn settle(&mut self, wire: &mut WirePath) -> bool {
        let Some(path) = wire.to_path_buf().ok().filter(|p| plain_local(p)) else {
            return false;
        };
        // The workspaces show the path. It must have nothing that `clean` removes.
        let shown = path.to_string_lossy();
        if clean(&shown, usize::MAX, false) != shown {
            return false;
        }
        if let Some(found) = self.relocate(&path) {
            *wire = WirePath::from_path(&found);
            self.relocated += 1;
            return true;
        }
        // A folder, a device or a pipe is never media: a read of it would
        // not end or would wait. A missing file stays, so the user can
        // locate it.
        fs::metadata(&path).map_or(true, |found| found.is_file())
    }

    /// The place of `path` under the folder of the investigation file now,
    /// when the file moved, `path` was under its folder and a regular file
    /// is at that place.
    fn relocate(&self, path: &Path) -> Option<PathBuf> {
        let saved_root = self.saved_root.filter(|saved| *saved != self.root)?;
        let candidate = self.root.join(path.strip_prefix(saved_root).ok()?);
        // A link must not lead out of the folder.
        let real = fs::canonicalize(&candidate).ok()?;
        (real.starts_with(fs::canonicalize(self.root).ok()?) && real.is_file()).then_some(candidate)
    }
}

#[cfg(test)]
mod io_tests {
    use std::cell::Cell;
    use std::io::Cursor;

    use super::*;
    use crate::testing::Scratch;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn oversized_native_open_stops_at_its_bound_with_reordered_fields() -> TestResult {
        for start in [
            br#"{ "version": 8, "#.as_slice(),
            br#"{ "view": {}, "#,
            br#"{ "root": {}, "#,
            br#"{ "app_version": "0.2.0", "#,
            br#"{ "codec_revision": null, "view": {}, "#,
        ] {
            let mut bytes = start.to_vec();
            bytes.resize(2 * usize::try_from(MAX_FILE_BYTES)?, b' ');
            bytes.extend_from_slice(br#""field": null }"#);
            let mut reader = Cursor::new(bytes);
            assert!(matches!(
                read_open_contents(&mut reader, &|| false),
                Err(FileError::Size)
            ));
            assert_eq!(reader.position(), MAX_FILE_BYTES + 1);
        }
        Ok(())
    }

    #[test]
    fn the_cli_budget_accepts_a_later_schema_field() -> TestResult {
        let mut bytes =
            br#"{"codec_revision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","#.to_vec();
        bytes.resize(usize::try_from(MAX_FILE_BYTES)? + 32, b' ');
        bytes.extend_from_slice(
            br#""engine_version":"0.2.0","command":"analyze",
                "status":"unsupported","result":{
                    "source":"work.ivf","analysis":null,
                    "failure":{"code":"unsupported","reason":"Unsupported input."}
                },"schema":1}"#,
        );
        let dir = Scratch::new("investigation-open-cli");
        let path = dir.path("report.json");
        fs::write(&path, bytes)?;
        assert!(matches!(
            crate::investigation::read_open(&path)?,
            crate::investigation::OpenFile::Result(_)
        ));
        Ok(())
    }

    #[test]
    fn open_observes_cancellation_between_reads() {
        let mut reader = Cursor::new(vec![b' '; 2 * READ_CHUNK_BYTES]);
        let started = Cell::new(false);
        let result = read_open_contents(&mut reader, &|| started.replace(true));
        assert!(matches!(
            result,
            Err(FileError::File(error)) if error.kind() == io::ErrorKind::Interrupted
        ));
        assert_eq!(reader.position(), READ_CHUNK_BYTES as u64);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn the_file_handle_open_refuses_a_final_symlink() -> TestResult {
        let dir = Scratch::new("investigation-open-link");
        let source = dir.path("work.json");
        let link = dir.path("alias.json");
        fs::write(&source, b"{}")?;
        assert!(open_regular_handle(&source)?.metadata()?.is_file());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, &link)?;
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

            let result = std::os::windows::fs::symlink_file(&source, &link);
            if result.as_ref().is_err_and(|err| {
                err.raw_os_error().and_then(|code| u32::try_from(code).ok())
                    == Some(ERROR_PRIVILEGE_NOT_HELD)
            }) {
                // A Windows account without symlink privileges cannot create this fixture.
                return Ok(());
            }
            result?;
        }
        assert!(open_regular_handle(&link).is_err());
        assert!(open_regular(&link).is_err());
        Ok(())
    }
}
