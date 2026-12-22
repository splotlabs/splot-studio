// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Save or compare one page. Only the active document supplies a media path.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use serde_json::value::RawValue;
use studio_domain::analysis::SourceDigest;
use studio_domain::blocks::{EntropyComparison, EntropyTrace, MAX_ENTROPY_TRACE_BYTES};

use super::{Analysis, Entropy, EntropyCapture, operation};
use crate::investigation::{file, offline, verify_source};
use crate::journal::Staging;

const LIMIT_MIB: u64 = MAX_ENTROPY_TRACE_BYTES >> 20;

#[derive(Debug)]
pub(super) struct Pending {
    id: u64,
    save: bool,
    dialog: bool,
    cancel: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Snapshot for a background file task. A later selection revokes the request.
pub struct EntropyFile {
    id: u64,
    save: bool,
    source: PathBuf,
    digest: SourceDigest,
    capture: Arc<EntropyCapture>,
    cancel: Arc<AtomicBool>,
}

/// A file reply carries no imported objects into the session.
pub struct EntropyReply {
    id: u64,
    result: Result<Completed, String>,
}

enum Completed {
    Publication(String),
    Compared(Comparison),
}

struct Comparison {
    text: String,
    difference: Option<usize>,
}

impl EntropyReply {
    pub(crate) fn publication(&self) -> Option<&str> {
        match &self.result {
            Ok(Completed::Publication(message)) => Some(message),
            _ => None,
        }
    }

    pub(crate) fn failed(id: u64, message: &str) -> Self {
        Self {
            id,
            result: Err(message.to_owned()),
        }
    }
}

impl Analysis {
    pub(crate) fn stop_trace_check(&mut self) {
        self.entropy.file = None;
    }

    pub(crate) fn trace_available(&self) -> bool {
        self.shown().is_some_and(|doc| {
            !doc.source_changed() && !doc.changed_on_disk() && doc.digest().is_some()
        }) && self
            .entropy_selection()
            .and_then(|selection| self.entropy_for(selection))
            .and_then(|state| state.capture.as_deref())
            .is_some_and(|capture| {
                capture.evidence().frame.is_some() && !capture.symbols().is_empty()
            })
    }

    pub(super) fn begin_trace(&mut self, save: bool) {
        if self.entropy.file.is_some() || !self.trace_available() {
            return;
        }
        self.next_request += 1;
        let state = &mut self.entropy;
        state.file = Some(Pending {
            id: self.next_request,
            save,
            dialog: true,
            cancel: Arc::default(),
        });
        if !save {
            state.comparison.clear();
            state.difference = None;
        }
        state.file_notice = if save {
            "Checking the source to save this page…"
        } else {
            "Checking the source and comparing this page…"
        }
        .into();
    }

    pub(crate) fn take_entropy_dialog(&mut self) -> Option<(u64, bool)> {
        let pending = self.entropy.file.as_mut()?;
        std::mem::take(&mut pending.dialog).then_some((pending.id, pending.save))
    }

    /// Take a bounded snapshot after the dialog closes. A stale dialog cannot
    /// start work for another selection.
    #[must_use]
    pub fn entropy_file(&self, id: u64) -> Option<EntropyFile> {
        let pending = self.entropy.file.as_ref()?;
        if pending.id != id || !self.trace_available() {
            return None;
        }
        let doc = self.shown()?;
        Some(EntropyFile {
            id,
            save: pending.save,
            source: doc.path().to_owned(),
            digest: doc.digest()?.clone(),
            capture: self.entropy.capture.clone()?,
            cancel: pending.cancel.clone(),
        })
    }

    pub(crate) fn finish_trace(&mut self, reply: EntropyReply) -> bool {
        let current = self
            .entropy
            .file
            .take_if(|pending| pending.id == reply.id)
            .is_some();
        let available = current && self.trace_available();
        let state = &mut self.entropy;
        match reply.result {
            // Once publication starts, selection changes cannot withdraw the
            // write. Keep its outcome and any journal warning off the new page.
            Ok(Completed::Publication(message)) if !available => {
                if current {
                    state.file_notice.clear();
                }
                self.notice = Some(format!("Earlier entropy capture. {message}"));
            }
            _ if !current => return false,
            _ if !available => {
                state.file_notice = "The source changed. Read the symbols again.".into();
            }
            Err(message) | Ok(Completed::Publication(message)) => state.file_notice = message,
            Ok(Completed::Compared(result)) => {
                state.file_notice.clear();
                state.comparison = result.text;
                state.difference = result.difference;
                state.show_difference();
            }
        }
        true
    }
}

impl Entropy {
    pub(crate) fn file_busy(&self) -> bool {
        self.file.is_some()
    }

    pub(super) fn cancel_trace(&mut self) {
        // Once the writer claims the file, wait for its actual result.
        if self
            .file
            .take_if(|pending| !pending.cancel.swap(true, Ordering::Relaxed))
            .is_some()
        {
            self.file_notice = "Studio stopped the trace check.".into();
        } else if self.file.is_some() {
            self.file_notice = "Studio has started to save the trace. Wait for the result.".into();
        }
    }

    pub(super) fn show_difference(&mut self) {
        if let Some(index) = self.difference {
            self.search.clear();
            self.kind = 0;
            self.filter();
            self.select(index);
        }
    }
}

impl EntropyFile {
    /// Run off the UI thread. The trace never supplies an input path.
    #[must_use]
    pub fn run(self, path: &Path, staging: Option<&Staging>) -> EntropyReply {
        EntropyReply {
            id: self.id,
            result: self.execute(path, staging),
        }
    }

    fn execute(&self, path: &Path, staging: Option<&Staging>) -> Result<Completed, String> {
        let cancelled = || self.cancel.load(Ordering::Relaxed);
        if !file::plain_local(path) {
            return Err("Select a local trace file.".into());
        }
        let trace = self
            .trace()
            .filter(EntropyTrace::is_valid)
            .ok_or("Read the symbols again to obtain a valid capture.")?;
        if cancelled() {
            return Err("Studio stopped the trace check.".into());
        }
        let compared = if self.save {
            None
        } else {
            let bytes = file::read_bounded(path, MAX_ENTROPY_TRACE_BYTES)
                .map_err(|_| format!("Select a readable trace of at most {LIMIT_MIB} MiB."))?;
            Some(compare(&trace, &bytes)?)
        };
        verify_source(&self.source, &trace.source, &cancelled)
            .map_err(|error| error.to_string())?;
        if cancelled() {
            return Err("Studio stopped the trace check.".into());
        }
        if let Some(result) = compared {
            return Ok(Completed::Compared(result));
        }
        let bytes = serde_json::to_vec(&trace).map_err(|_| "Cannot encode this trace.")?;
        if bytes.len() as u64 > MAX_ENTROPY_TRACE_BYTES {
            return Err(format!("The trace exceeds {LIMIT_MIB} MiB."));
        }
        if self.cancel.swap(true, Ordering::Relaxed) {
            return Err("Studio stopped the trace check.".into());
        }
        let message = crate::publish::new_file(path, &bytes, staging).map_or_else(
            |error| format!("Cannot save the trace. Select a new file. {error}"),
            |saved| saved.say("Studio saved the entropy trace."),
        );
        Ok(Completed::Publication(message))
    }

    fn trace(&self) -> Option<EntropyTrace> {
        let evidence = self.capture.evidence();
        Some(EntropyTrace {
            version: 1,
            source: self.digest.clone(),
            selection: evidence.query.selection,
            frame: evidence.frame?,
            coverage: evidence.coverage,
            page: evidence.entropy.clone()?,
        })
    }
}

/// The parts of a trace file that are always short. A file can put any amount
/// of JSON there, so their length is checked before a parser copies them.
#[derive(Deserialize)]
struct Short<'a> {
    #[serde(borrow)]
    source: &'a RawValue,
    #[serde(borrow)]
    selection: &'a RawValue,
    #[serde(borrow)]
    page: ShortPage<'a>,
}

#[derive(Deserialize)]
struct ShortPage<'a> {
    #[serde(borrow)]
    scope: &'a RawValue,
}

const MAX_SHORT_BYTES: usize = 4096;

fn compare(trace: &EntropyTrace, bytes: &[u8]) -> Result<Comparison, String> {
    let invalid = "Select a valid entropy trace JSON file.";
    let short: Short<'_> = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if [short.source, short.selection, short.page.scope]
        .iter()
        .any(|part| part.get().len() > MAX_SHORT_BYTES)
    {
        return Err(invalid.into());
    }
    let other: EntropyTrace = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    // The decoder types refuse unrecognized fields, including implementation
    // registers. Saved work shares these two types, which ignore them.
    let written = |part: &RawValue| serde_json::from_str::<serde_json::Value>(part.get());
    if written(short.source).ok() != serde_json::to_value(&other.source).ok()
        || written(short.selection).ok() != serde_json::to_value(other.selection).ok()
    {
        return Err(invalid.into());
    }
    let outcome = trace.compare(&other)?;
    let page = &trace.page;
    let (message, difference) = match outcome {
        EntropyComparison::Equal {
            matched,
            complete: true,
        } => (
            format!("All {matched} operations match in this scope."),
            None,
        ),
        EntropyComparison::Equal {
            matched,
            complete: false,
        } => (
            format!(
                "Partial comparison. {matched} operations match in the common part. Other operations remain unverified."
            ),
            None,
        ),
        EntropyComparison::Unaligned { matched } => (
            format!(
                "Alignment uncertain after {matched} matching operations. The paths or lengths differ. Studio stopped the comparison."
            ),
            None,
        ),
        EntropyComparison::Different {
            matched,
            difference,
        } => {
            let read = page.symbols.get(matched).ok_or(invalid)?;
            let text = format!(
                "First observed difference on this page at ordinal {} ({}). {matched} preceding operations match.\n{}. Current {}. Imported {}.\nThe cause is unknown.",
                read.ordinal,
                operation(read),
                difference.field,
                difference.current,
                difference.imported,
            );
            (text, Some(matched))
        }
    };
    let text = format!(
        "{message}\nStart ordinal {}. Current {:?} ({} operations). Imported {:?} ({} operations).\nTrace SHA-256 {}",
        page.start,
        trace.coverage,
        page.symbols.len(),
        other.coverage,
        other.page.symbols.len(),
        offline::sha256(bytes)
    );
    Ok(Comparison { text, difference })
}
