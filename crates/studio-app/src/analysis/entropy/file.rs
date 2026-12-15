// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Save or compare one page. Only the active document supplies a media path.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use studio_domain::blocks::{EntropyComparison, EntropyTrace};

use super::{Analysis, Entropy, operation};
use crate::investigation::{file, offline, verify_source};
use crate::journal::Staging;

const MAX_TRACE_BYTES: u64 = 128 * 1024;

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
    trace: EntropyTrace,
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
            .and_then(|state| state.evidence.as_deref())
            .is_some_and(|report| {
                report.frame.is_some()
                    && report
                        .entropy
                        .as_ref()
                        .is_some_and(|page| !page.symbols.is_empty())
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
        let report = self.entropy.evidence.as_deref()?;
        Some(EntropyFile {
            id,
            save: pending.save,
            source: doc.path().to_owned(),
            trace: EntropyTrace {
                version: 1,
                source: doc.digest()?.clone(),
                selection: report.query.selection,
                frame: report.frame?,
                coverage: report.coverage,
                page: report.entropy.clone()?,
            },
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
            self.selected = index;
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
        if !self.trace.is_valid() {
            return Err("Read the symbols again to obtain a valid capture.".into());
        }
        if cancelled() {
            return Err("Studio stopped the trace check.".into());
        }
        let compared = if self.save {
            None
        } else {
            let bytes = file::read_bounded(path, MAX_TRACE_BYTES)
                .map_err(|_| "Select a readable trace of at most 128 KiB.")?;
            Some(self.compare(&bytes)?)
        };
        verify_source(&self.source, &self.trace.source, &cancelled)
            .map_err(|error| error.to_string())?;
        if cancelled() {
            return Err("Studio stopped the trace check.".into());
        }
        if let Some(result) = compared {
            return Ok(Completed::Compared(result));
        }
        let bytes = serde_json::to_vec(&self.trace).map_err(|_| "Cannot encode this trace.")?;
        if bytes.len() as u64 > MAX_TRACE_BYTES {
            return Err("The trace exceeds 128 KiB.".into());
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

    fn compare(&self, bytes: &[u8]) -> Result<Comparison, String> {
        let invalid = "Select a valid entropy trace JSON file.";
        let other: EntropyTrace = serde_json::from_slice(bytes).map_err(|_| invalid)?;
        // Reject unrecognized nested fields, including implementation registers.
        if serde_json::from_slice::<serde_json::Value>(bytes).map_err(|_| invalid)?
            != serde_json::to_value(&other).map_err(|_| invalid)?
        {
            return Err(invalid.into());
        }
        let outcome = self.trace.compare(&other)?;
        let page = &self.trace.page;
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
            self.trace.coverage,
            page.symbols.len(),
            other.coverage,
            other.page.symbols.len(),
            offline::sha256(bytes)
        );
        Ok(Comparison { text, difference })
    }
}
