// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The queue journal: one versioned JSON file, `queue.json`, in the app's
//! data folder, replaced atomically on every state change.
//!
//! The format is the DTOs below, not the app's types. They embed the
//! domain's transport values (`WirePath`, `JobSpec`, `SourceFacts`,
//! `JobReport`, `Failure`, settings, `SourceFingerprint`, and `RowFilter`
//! with its `KindFilter` and `LayerFilter`) as their serde forms; a change
//! to any of those forms needs a new [`VERSION`] and a migration.
//!
//! Version 2 adds the workspace and Analyze view. Version 3 adds typed
//! settings, frozen submissions and effective attempt policies. Version 4 adds
//! the job purpose and verified pass digest. Version 5 adds export jobs and
//! their publication receipts. Version 6 adds the Compare workspace and its
//! saved comparison. Version 7 adds the notes and bookmarks of the
//! investigation, and the digest of the file a document view was made on.
//! Version 8 adds the decision trace request of a job and the trace outcome
//! of its report. Version 9 adds the selected position of the comparison.
//! Version 10 adds the last quality measurement of the comparison, without
//! its rows. Version 11 adds decision bookmarks to the investigation.
//! Version 12 adds the trace temporary file of a job. Version 13 adds the
//! details tab, the operating point and the film grain policy of a document
//! view, the timeline layout of Analyze, and the decoder block of a stream
//! bookmark.
//! Version 14 adds the ended measurements of earlier pairs, outside the
//! view, so an investigation file does not hold them. Version 15 adds the
//! surface and the zoom of a document view, and the picture view of the
//! comparison.
//! Version 16 adds the experiment and the engine timing of a job report.
//! Version 17 adds the published file of a job report: its size,
//! modification time, native identity and digest. The encode job of a
//! compared or experiment stream and a converted result in Analyze keep
//! it. A report without it identifies its file by the size only.
//! Version 18 adds the temporary files of report and export writers that
//! were not removed yet. Version 19 stores the size of a video track that
//! the reader does not report as null, not as 0. Version 20 adds optional
//! top-level Analyze workbench layout preferences (`workbench`), outside
//! [`JournalView`], so an investigation file does not change form.
//! Version 21 removes retired third-party decode checks from completed job
//! reports.
//! An investigation file embeds [`JournalView`]: a change to its form also
//! needs a new [`crate::investigation::VERSION`].
//! Older journals keep their items and reports. Legacy settings become Simple
//! requests, and unavailable policy and view data use their defaults. Waiting
//! items with incomplete source facts need a new probe before preflight.
//!
//! Load rules: a field that this build does not know is ignored. An
//! investigation file refuses it. The journal is the private state of this
//! installation, and a newer journal is refused by its version.
//! A missing file is an empty queue; a newer [`VERSION`] (or a
//! file that cannot be read at all) is left untouched and this session does
//! not save. When only the view does not parse, the file is copied aside as
//! `queue.json.corrupt-<n>` and the queue and settings are restored with
//! the default view, so the next save loses nothing that is not in the
//! copy. Anything else that does not parse is moved aside the same way
//! and the queue starts empty.
//!
//! Writes go through [`Writer`], a thread that writes the latest submitted
//! journal (older unwritten ones are skipped), so a slow disk never holds up
//! the window. Report writers on other threads record their temporary files
//! through [`Staging`]; the writer adds them to every journal it writes.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use studio_domain::analysis::{RowFilter, SourceDigest};
use studio_domain::job::{
    Failure, FailureCode, JobReport, JobSpec, Omissions, PublishedFile, SourceFacts,
    SourceFingerprint, WirePath,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::options::{EffectiveOption, OptionRequest};
use studio_domain::preview::{GrainPolicy, PictureSurface};
use studio_domain::settings::EncoderSettings;

use crate::analysis::{
    AnalyzeTask, InspectDetail, Layout, Origin, Restore, ResultOf, Saved, WorkbenchLayout,
};
use crate::compare::SavedComparison;
use crate::investigation::Record;
use crate::metrics::SavedMetrics;
use crate::queue::{
    Acknowledgement, Cause, Ending, Interruption, Item, ItemId, ItemState, PartialFate, Submission,
};
use crate::workspace::Workspace;

/// The journal format this build writes.
pub const VERSION: u32 = 21;

/// The oldest journal format this build reads and migrates.
pub const OLDEST_VERSION: u32 = 1;

/// The journal's file name in the data folder.
pub const FILE_NAME: &str = "queue.json";

/// The whole journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    /// [`VERSION`] when written by this build.
    pub version: u32,
    /// The next item id; ids are never reused.
    pub next_id: ItemId,
    /// The current settings for editing jobs before submission.
    pub settings: OptionRequest,
    /// The items, in list order.
    pub items: Vec<JournalItem>,
    /// The workspace and the Analyze documents; absent before version 2.
    #[serde(default)]
    pub view: JournalView,
    /// Queued and completed exports, absent before version 5.
    #[serde(
        default,
        skip_serializing_if = "crate::export_jobs::ExportJobs::is_new"
    )]
    pub exports: crate::export_jobs::ExportJobs,
    /// The ended measurements of other pairs than the shown one, oldest
    /// first, at most [`crate::metrics::EARLIER_MEASUREMENTS`]. Absent
    /// before version 14.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_metrics: Vec<SavedMetrics>,
    /// The temporary files of report and export writers that are not
    /// removed yet. Absent before version 18.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub staged: Vec<StagedFile>,
    /// Analyze workbench pane visibility, sizes, and active task. Absent before
    /// version 20 or when matching defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench: Option<WorkbenchPrefs>,
}

/// Persisted Analyze workbench layout preferences (top-level journal only,
/// never embedded in [`JournalView`] or investigation files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct WorkbenchPrefs {
    /// Active Analyze task index (`0..=3`).
    pub task: i32,
    /// Active contextual detail view inside Inspect (`0`, `3..=7`).
    pub inspect_detail: i32,
    /// Left structural navigator open in Inspect.
    pub navigator_open: bool,
    /// Right contextual inspector open in Inspect.
    pub inspector_open: bool,
    /// Bottom navigation dock open in Inspect.
    pub dock_open: bool,
    /// Optional hex byte drawer open inside Inspect.
    pub inspect_bytes_open: bool,
    /// Left navigator logical width.
    pub navigator_width: u16,
    /// Right inspector logical width.
    pub inspector_width: u16,
    /// Bottom dock logical height.
    pub dock_height: u16,
}

impl Default for WorkbenchPrefs {
    fn default() -> Self {
        let d = WorkbenchLayout::default();
        Self {
            task: d.task.as_index(),
            inspect_detail: d.inspect_detail.as_index(),
            navigator_open: d.navigator_open,
            inspector_open: d.inspector_open,
            dock_open: d.dock_open,
            inspect_bytes_open: d.inspect_bytes_open,
            navigator_width: d.navigator_width,
            inspector_width: d.inspector_width,
            dock_height: d.dock_height,
        }
    }
}

impl WorkbenchPrefs {
    /// Converts a live [`WorkbenchLayout`] into a journal DTO, returning `None`
    /// when all persisted fields match defaults (`focus_viewer` is transient).
    #[must_use]
    pub fn from_layout(layout: WorkbenchLayout) -> Option<Self> {
        let normalized = WorkbenchLayout {
            focus_viewer: false,
            ..layout.clamped()
        };
        if normalized == WorkbenchLayout::default() {
            return None;
        }
        Some(Self {
            task: normalized.task.as_index(),
            inspect_detail: normalized.inspect_detail.as_index(),
            navigator_open: normalized.navigator_open,
            inspector_open: normalized.inspector_open,
            dock_open: normalized.dock_open,
            inspect_bytes_open: normalized.inspect_bytes_open,
            navigator_width: normalized.navigator_width,
            inspector_width: normalized.inspector_width,
            dock_height: normalized.dock_height,
        })
    }

    /// Converts journalled preferences into a clamped [`WorkbenchLayout`] with
    /// transient Focus Viewer off.
    #[must_use]
    pub fn into_layout(self) -> WorkbenchLayout {
        WorkbenchLayout {
            task: AnalyzeTask::from_index(self.task),
            inspect_detail: InspectDetail::from_index(self.inspect_detail),
            navigator_open: self.navigator_open,
            inspector_open: self.inspector_open,
            dock_open: self.dock_open,
            inspect_bytes_open: self.inspect_bytes_open,
            navigator_width: self.navigator_width,
            inspector_width: self.inspector_width,
            dock_height: self.dock_height,
            focus_viewer: false,
        }
        .clamped()
    }
}

/// A temporary file that a report or export writer created beside its
/// destination, before it wrote to it. Recovery removes it only when it is
/// still a regular file with the temporary name of `destination`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedFile {
    /// The temporary file.
    pub partial: WirePath,
    /// The file it becomes.
    pub destination: WirePath,
}

/// What the window showed: the workspace and the Analyze documents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalView {
    /// The workspace shown.
    pub workspace: JournalWorkspace,
    /// The index of the document shown in Analyze.
    pub shown_document: usize,
    /// The Analyze documents, in the order they were opened.
    pub documents: Vec<JournalDocument>,
    /// The inputs and policy of the comparison in Compare, absent before
    /// version 6. The engine reads its files again; no fact about them is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<SavedComparison>,
    /// The notes and bookmarks of the investigation, absent before version 7.
    #[serde(default, skip_serializing_if = "Record::is_empty")]
    pub investigation: Record,
    /// The last quality measurement of the comparison, absent before version 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SavedMetrics>,
    /// The panels of Analyze that were shown, absent before version 13.
    #[serde(default)]
    pub layout: Layout,
    /// The experiment and its results, absent before version 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment: Option<crate::experiment::Experiment>,
}

/// A [`Workspace`] that has a flow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalWorkspace {
    /// Encode.
    #[default]
    Encode,
    /// Analyze.
    Analyze,
    /// Compare.
    Compare,
}

/// One Analyze document: where to read it and what to restore once it is
/// read again. No fact about the file is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalDocument {
    /// The file.
    pub source: WirePath,
    /// Where it came from.
    pub origin: JournalOrigin,
    /// Its last good read and the view on it; `None` when it was never
    /// read.
    pub read: Option<JournalRead>,
}

/// An [`Origin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JournalOrigin {
    /// Opened for analysis.
    File,
    /// A converted file from Encode.
    Result {
        /// The queue item that produced it.
        item: ItemId,
        /// Its source file.
        source: WirePath,
        /// Its size when the job verified it.
        bytes: u64,
        /// The file as the engine read it after it published it, absent
        /// before version 17.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<PublishedFile>,
    },
}

/// A [`Restore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRead {
    /// The file as it was read.
    pub fingerprint: SourceFingerprint,
    /// SHA-256 of the whole file, absent before version 7 and when the
    /// read did not reach the end of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<SourceDigest>,
    /// The selected element, by index.
    pub selected_element: Option<u64>,
    /// The navigator's filter.
    pub filter: RowFilter,
    /// The byte view was shown.
    pub bytes_shown: bool,
    /// The tab of the details pane, absent before version 13.
    #[serde(default)]
    pub tab: i32,
    /// The operating point requested for playback, absent before version 13.
    #[serde(default)]
    pub layer: LayerDecodeSelection,
    /// The film grain policy of the picture view, absent before version 13.
    #[serde(default)]
    pub grain: GrainPolicy,
    /// The surface of the picture view, absent before version 15.
    #[serde(default)]
    pub surface: PictureSurface,
    /// The zoom of the picture view, absent before version 15. Zero is Fit.
    #[serde(default)]
    pub zoom: u8,
}

/// One item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalItem {
    /// Its id.
    pub id: ItemId,
    /// The source file.
    pub source: WirePath,
    /// The source file's size, for display.
    pub size: Option<u64>,
    /// The video stream asked for; `None` lets the engine pick.
    pub video_stream: Option<u32>,
    /// The last successful probe.
    pub facts: Option<SourceFacts>,
    /// Where its output goes.
    pub destination: WirePath,
    /// The user chose the destination.
    pub destination_chosen: bool,
    /// The recorded confirmation of what a video-only output leaves out.
    pub acknowledgement: Option<JournalAcknowledgement>,
    /// The frozen job and policy of a submitted item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted: Option<Submission>,
    /// The known effective policy of the last attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempt_policy: Vec<EffectiveOption>,
    /// Its state and what the last attempt left.
    pub state: JournalState,
}

/// An [`Acknowledgement`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalAcknowledgement {
    /// The file that was looked at.
    pub fingerprint: SourceFingerprint,
    /// The video stream that is kept.
    pub video_stream: u32,
    /// What the output leaves out.
    pub omissions: Omissions,
    /// The settings it was given for.
    pub settings: EncoderSettings,
}

/// An item's state with the data that state carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JournalState {
    /// Not read yet; read again on load.
    Probing,
    /// Read and waiting.
    Waiting,
    /// Cannot be read.
    Unreadable {
        /// The engine's reason, if it gave one.
        code: Option<FailureCode>,
        /// The explanation.
        message: String,
    },
    /// Converting.
    Running {
        /// The job as sent.
        job: JobSpec,
        /// The temporary file the engine announced.
        partial: Option<WirePath>,
        /// The trace temporary file the engine announced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_partial: Option<WirePath>,
    },
    /// Converting, and the engine said it is publishing.
    Publishing {
        /// The job as sent.
        job: JobSpec,
        /// The temporary file the engine announced.
        partial: Option<WirePath>,
        /// The trace temporary file the engine announced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_partial: Option<WirePath>,
    },
    /// Published.
    Completed {
        /// The job as sent, settings included.
        job: JobSpec,
        /// What was produced and checked.
        report: JobReport,
    },
    /// Stopped on request.
    Cancelled {
        /// The job as sent.
        job: JobSpec,
    },
    /// The engine reported a failure.
    Failed {
        /// The job as sent.
        job: JobSpec,
        /// Why.
        failure: Failure,
    },
    /// The worker went away without a terminal event.
    Lost {
        /// The job as sent.
        job: JobSpec,
        /// What happened.
        why: String,
        /// The engine had said it was publishing.
        publishing: bool,
        /// Its temporary file.
        partial: JournalPartial,
        /// The temporary file of its decision trace.
        #[serde(default, skip_serializing_if = "JournalPartial::is_none")]
        trace_partial: JournalPartial,
    },
    /// The app closed or stopped while it converted.
    Interrupted {
        /// The job as sent.
        job: JobSpec,
        /// The engine had said it was publishing.
        publishing: bool,
        /// How the app stopped.
        cause: JournalCause,
        /// Something was at the destination when last checked.
        destination_present: bool,
        /// Its temporary file.
        partial: JournalPartial,
        /// The temporary file of its decision trace.
        #[serde(default, skip_serializing_if = "JournalPartial::is_none")]
        trace_partial: JournalPartial,
    },
}

/// A [`PartialFate`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fate", rename_all = "snake_case")]
pub enum JournalPartial {
    /// None was announced.
    #[default]
    None,
    /// Not dealt with yet.
    Pending {
        /// The file.
        path: WirePath,
    },
    /// Already gone.
    Gone,
    /// Removed by the app.
    Removed {
        /// The file.
        path: WirePath,
    },
    /// Left alone.
    Kept {
        /// The file.
        path: WirePath,
        /// Why.
        reason: String,
    },
}

impl JournalPartial {
    const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// A [`Cause`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalCause {
    /// Closed with a job running.
    AppClosed,
    /// Found still converting at the next start.
    AppStopped,
}

/// The journal of `items` with `settings`, and of `view`.
#[must_use]
pub fn snapshot(
    next_id: ItemId,
    settings: OptionRequest,
    items: &[Item],
    view: JournalView,
) -> Journal {
    Journal {
        version: VERSION,
        next_id,
        settings,
        items: items.iter().map(item).collect(),
        view,
        exports: crate::export_jobs::ExportJobs::default(),
        earlier_metrics: Vec::new(),
        staged: Vec::new(),
        workbench: None,
    }
}

/// The view record of `workspace` and the Analyze documents `saved`, with
/// the one at `shown` shown. The caller adds the comparison.
#[must_use]
pub fn view(workspace: Workspace, saved: &[Saved], shown: usize) -> JournalView {
    JournalView {
        workspace: match workspace {
            Workspace::Encode => JournalWorkspace::Encode,
            Workspace::Analyze => JournalWorkspace::Analyze,
            Workspace::Compare => JournalWorkspace::Compare,
        },
        comparison: None,
        investigation: Record::default(),
        metrics: None,
        layout: Layout::default(),
        experiment: None,
        shown_document: shown,
        documents: saved
            .iter()
            .map(|saved| JournalDocument {
                source: WirePath::from_path(&saved.path),
                origin: match &saved.origin {
                    Origin::File => JournalOrigin::File,
                    Origin::Result(result) => JournalOrigin::Result {
                        item: result.item,
                        source: WirePath::from_path(&result.source),
                        bytes: result.bytes,
                        file: result.file.clone(),
                    },
                },
                read: saved.restore.clone().map(|r| JournalRead {
                    fingerprint: r.fingerprint,
                    digest: r.digest,
                    selected_element: r.selected,
                    filter: r.filter,
                    bytes_shown: r.bytes_shown,
                    tab: r.tab,
                    layer: r.layer,
                    grain: r.grain,
                    surface: r.surface,
                    zoom: r.zoom,
                }),
            })
            .collect(),
    }
}

/// The model's value of a journalled document, or `None` when a path in
/// it was written on another kind of system.
#[must_use]
pub fn saved(dto: &JournalDocument) -> Option<Saved> {
    let path = dto.source.to_path_buf().ok()?;
    let origin = match &dto.origin {
        JournalOrigin::File => Origin::File,
        JournalOrigin::Result {
            item,
            source,
            bytes,
            file,
        } => Origin::Result(ResultOf {
            item: *item,
            source: source.to_path_buf().ok()?,
            output: path.clone(),
            bytes: *bytes,
            file: file.clone(),
        }),
    };
    Some(Saved {
        path,
        origin,
        restore: dto.read.clone().map(|r| Restore {
            fingerprint: r.fingerprint,
            digest: r.digest,
            selected: r.selected_element,
            filter: r.filter,
            bytes_shown: r.bytes_shown,
            tab: r.tab,
            layer: r.layer,
            grain: r.grain,
            surface: r.surface,
            // The journal is lenient. A zoom that the viewer does not offer is Fit.
            zoom: if crate::preview::ZOOMS.contains(&r.zoom) {
                r.zoom
            } else {
                0
            },
        }),
    })
}

/// The model's value of a journalled workspace.
#[must_use]
pub const fn workspace(dto: JournalWorkspace) -> Workspace {
    match dto {
        JournalWorkspace::Encode => Workspace::Encode,
        JournalWorkspace::Analyze => Workspace::Analyze,
        JournalWorkspace::Compare => Workspace::Compare,
    }
}

fn item(item: &Item) -> JournalItem {
    JournalItem {
        id: item.id,
        source: WirePath::from_path(&item.source),
        size: item.size,
        video_stream: item.stream,
        facts: item.facts.clone(),
        destination: WirePath::from_path(&item.destination.path),
        destination_chosen: item.destination.chosen,
        acknowledgement: item.ack.map(|a| JournalAcknowledgement {
            fingerprint: a.fingerprint,
            video_stream: a.video_stream,
            omissions: a.omissions,
            settings: a.settings,
        }),
        submitted: item.submitted.clone(),
        attempt_policy: item
            .attempt
            .as_ref()
            .map_or_else(Vec::new, |attempt| attempt.policy.clone()),
        state: state(item),
    }
}

fn state(item: &Item) -> JournalState {
    let attempt = item.attempt.as_ref();
    let job = attempt.map(|a| a.job.clone());
    let partial = || {
        attempt
            .and_then(|a| a.partial.as_deref())
            .map(WirePath::from_path)
    };
    let trace_partial = || {
        attempt
            .and_then(|a| a.trace_partial.as_deref())
            .map(WirePath::from_path)
    };
    match (item.state, job, item.ending()) {
        (ItemState::Waiting, ..) => JournalState::Waiting,
        (ItemState::Unreadable, ..) => {
            let failure = item.probe_failure.clone();
            JournalState::Unreadable {
                code: failure.as_ref().and_then(|f| f.code),
                message: failure.map_or_default(|f| f.message),
            }
        }
        (ItemState::Running, Some(job), _) => JournalState::Running {
            job,
            partial: partial(),
            trace_partial: trace_partial(),
        },
        (ItemState::Publishing, Some(job), _) => JournalState::Publishing {
            job,
            partial: partial(),
            trace_partial: trace_partial(),
        },
        (ItemState::Completed, Some(job), Some(Ending::Completed(report))) => {
            JournalState::Completed {
                job,
                report: report.clone(),
            }
        }
        (ItemState::Cancelled, Some(job), _) => JournalState::Cancelled { job },
        (ItemState::Failed, Some(job), Some(Ending::Failed(failure))) => JournalState::Failed {
            job,
            failure: failure.clone(),
        },
        (
            ItemState::Lost,
            Some(job),
            Some(Ending::Lost {
                why,
                publishing,
                partial,
                trace_partial,
            }),
        ) => JournalState::Lost {
            job,
            why: why.clone(),
            publishing: *publishing,
            partial: partial_dto(partial),
            trace_partial: partial_dto(trace_partial),
        },
        (ItemState::Interrupted, Some(job), Some(Ending::Interrupted(i))) => {
            JournalState::Interrupted {
                job,
                publishing: i.publishing,
                cause: match i.cause {
                    Cause::AppClosed => JournalCause::AppClosed,
                    Cause::AppStopped => JournalCause::AppStopped,
                },
                destination_present: i.destination_present,
                partial: partial_dto(&i.partial),
                trace_partial: partial_dto(&i.trace_partial),
            }
        }
        // Probing, and any state whose attempt data is missing (which the
        // model never produces): read the file again on load.
        _ => JournalState::Probing,
    }
}

fn partial_dto(fate: &PartialFate) -> JournalPartial {
    match fate {
        PartialFate::None => JournalPartial::None,
        PartialFate::Pending(path) => JournalPartial::Pending {
            path: WirePath::from_path(path),
        },
        PartialFate::Gone => JournalPartial::Gone,
        PartialFate::Removed(path) => JournalPartial::Removed {
            path: WirePath::from_path(path),
        },
        PartialFate::Kept { path, reason } => JournalPartial::Kept {
            path: WirePath::from_path(path),
            reason: reason.clone(),
        },
    }
}

/// The model's value of a journalled acknowledgement.
#[must_use]
pub const fn acknowledgement(dto: &JournalAcknowledgement) -> Acknowledgement {
    Acknowledgement {
        fingerprint: dto.fingerprint,
        video_stream: dto.video_stream,
        omissions: dto.omissions,
        settings: dto.settings,
    }
}

/// The model's value of a journalled temporary-file fate. A path from
/// another platform family is reported as kept, never acted on.
#[must_use]
pub fn partial_fate(dto: &JournalPartial) -> PartialFate {
    let path = |wire: &WirePath| wire.to_path_buf().ok();
    match dto {
        JournalPartial::None => PartialFate::None,
        JournalPartial::Gone => PartialFate::Gone,
        JournalPartial::Pending { path: p } => path(p).map_or_else(foreign, PartialFate::Pending),
        JournalPartial::Removed { path: p } => path(p).map_or_else(foreign, PartialFate::Removed),
        JournalPartial::Kept { path: p, reason } => {
            path(p).map_or_else(foreign, |path| PartialFate::Kept {
                path,
                reason: reason.clone(),
            })
        }
    }
}

fn foreign() -> PartialFate {
    PartialFate::Kept {
        path: PathBuf::new(),
        reason: "its path was written on another kind of system".to_owned(),
    }
}

/// The model's value of a journalled interruption cause.
#[must_use]
pub const fn cause(dto: JournalCause) -> Cause {
    match dto {
        JournalCause::AppClosed => Cause::AppClosed,
        JournalCause::AppStopped => Cause::AppStopped,
    }
}

/// An interruption, with `partials` (the output and the trace temporary
/// files) already converted.
#[must_use]
pub fn interruption(
    publishing: bool,
    cause: Cause,
    destination_present: bool,
    [partial, trace_partial]: [PartialFate; 2],
) -> Interruption {
    Interruption {
        publishing,
        cause,
        destination_present,
        partial,
        trace_partial,
    }
}

/// The bytes written for `journal`.
///
/// # Errors
/// Only if serialization fails, which these DTOs never do.
pub fn encode(journal: &Journal) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(journal)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// What [`load`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No journal: an empty queue.
    Missing,
    /// A journal this build reads.
    Found(Journal),
    /// A journal from a newer build. It was left untouched and must not be
    /// overwritten.
    TooNew {
        /// The version it states.
        version: u32,
    },
    /// The queue and settings parsed and the view did not. The file was
    /// copied here first; the journal comes with the default view.
    ViewUnreadable {
        /// The journal without its view.
        journal: Journal,
        /// The copy of the file as it was.
        copy: PathBuf,
        /// What was wrong with the view.
        error: String,
    },
    /// The journal did not parse and was moved here; the queue starts empty.
    MovedAside {
        /// Where it is now.
        to: PathBuf,
        /// What was wrong with it.
        error: String,
    },
    /// The journal could not be read, or not moved aside. It was left
    /// untouched and must not be overwritten.
    Unreadable {
        /// Why.
        error: String,
    },
}

impl Loaded {
    /// Whether this session may write the journal.
    #[must_use]
    pub const fn may_save(&self) -> bool {
        matches!(
            self,
            Self::Missing | Self::Found(_) | Self::ViewUnreadable { .. } | Self::MovedAside { .. }
        )
    }
}

/// Only the field that must be readable at every version.
#[derive(Deserialize)]
struct Header {
    version: u32,
}

/// Reads the journal at `path`, applying the load rules.
#[must_use]
pub fn load(path: &Path) -> Loaded {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Loaded::Missing,
        Err(e) => {
            return Loaded::Unreadable {
                error: e.to_string(),
            };
        }
    };
    let error = match serde_json::from_slice::<Header>(&bytes) {
        Ok(Header { version }) if version > VERSION => return Loaded::TooNew { version },
        Ok(Header { version }) if version < OLDEST_VERSION => {
            format!("unknown version {version}")
        }
        // Serde supplies additions and converts legacy Simple requests.
        Ok(Header { version }) => match parse_journal(&bytes, version) {
            Ok(journal) => return Loaded::Found(migrate(journal, &bytes)),
            Err(e) => match without_view(&bytes, version) {
                Some(journal) => {
                    // The copy is synced before any save can replace the file.
                    return match free_name(path).and_then(|copy| {
                        fs::copy(path, &copy)?;
                        // Writable: Windows flushes only a handle that can write.
                        OpenOptions::new().write(true).open(&copy)?.sync_all()?;
                        Ok(copy)
                    }) {
                        Ok(copy) => Loaded::ViewUnreadable {
                            journal: migrate(journal, &bytes),
                            copy,
                            error: e.to_string(),
                        },
                        Err(c) => Loaded::Unreadable {
                            error: format!("{e}; it could not be copied aside: {c}"),
                        },
                    };
                }
                None => e.to_string(),
            },
        },
        Err(e) => e.to_string(),
    };
    match move_aside(path) {
        Ok(to) => Loaded::MovedAside { to, error },
        Err(e) => Loaded::Unreadable {
            error: format!("{error}; it could not be moved aside: {e}"),
        },
    }
}

#[derive(Deserialize)]
struct LegacySources {
    items: Vec<LegacySource>,
}

#[derive(Deserialize)]
struct LegacySource {
    facts: Option<LegacyColor>,
}

#[derive(Deserialize)]
struct LegacyColor {
    color: Option<IgnoredAny>,
}

fn migrate(mut journal: Journal, bytes: &[u8]) -> Journal {
    if journal.version < 3 {
        // SourceFacts defaults an absent colour record. Check the original
        // journal so explicitly unknown values from newer probes stay valid.
        let sources = serde_json::from_slice::<LegacySources>(bytes).ok();
        for (index, item) in journal.items.iter_mut().enumerate() {
            let has_color = sources
                .as_ref()
                .and_then(|sources| sources.items.get(index))
                .and_then(|item| item.facts.as_ref())
                .is_some_and(|facts| facts.color.is_some());
            if matches!(item.state, JournalState::Waiting) && !has_color {
                if let Some(facts) = &item.facts {
                    item.video_stream = item.video_stream.or(Some(facts.video_stream));
                }
                item.state = JournalState::Probing;
            }
        }
    }
    if journal.version < 19 {
        // Older probes stored an unreported track size as 0.
        let tracks = journal
            .items
            .iter_mut()
            .filter_map(|item| item.facts.as_mut())
            .flat_map(|facts| &mut facts.video_tracks);
        for track in tracks {
            track.width = track.width.filter(|&w| w > 0);
            track.height = track.height.filter(|&h| h > 0);
        }
    }
    journal.version = VERSION;
    journal
}

/// Parses `bytes` for a journal of `version`, stripping only the retired
/// pre-v21 external decode check from completed reports while preserving
/// strict duplicate-key rejection across the document.
fn parse_journal(bytes: &[u8], version: u32) -> serde_json::Result<Journal> {
    if version >= 21 {
        return serde_json::from_slice(bytes);
    }
    reject_duplicate_keys(bytes, false)?;
    let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
    strip_retired_checks(&mut value);
    serde_json::from_value(value)
}

/// Validates that no JSON object in `bytes` repeats a key (which
/// `serde_json::Value` would otherwise collapse). When `ignore_view` is set,
/// the top-level `"view"` subtree is skipped so corrupt view recovery still
/// runs while duplicate keys in queue/settings data remain rejected.
fn reject_duplicate_keys(bytes: &[u8], ignore_view: bool) -> serde_json::Result<()> {
    struct UniqueValue;
    struct UniqueVisitor;

    impl<'de> Deserialize<'de> for UniqueValue {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(UniqueVisitor).map(|()| Self)
        }
    }

    impl<'de> Visitor<'de> for UniqueVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value with unique object keys")
        }

        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element::<UniqueValue>()?.is_some() {}
            Ok(())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key.clone()) {
                    return Err(de::Error::custom(format!("duplicate field `{key}`")));
                }
                let _: UniqueValue = map.next_value()?;
            }
            Ok(())
        }
    }

    struct RootVisitor {
        ignore_view: bool,
    }

    impl<'de> Visitor<'de> for RootVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object with unique keys")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key.clone()) {
                    return Err(de::Error::custom(format!("duplicate field `{key}`")));
                }
                if self.ignore_view && key == "view" {
                    let _: IgnoredAny = map.next_value()?;
                } else {
                    let _: UniqueValue = map.next_value()?;
                }
            }
            Ok(())
        }
    }

    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.deserialize_map(RootVisitor { ignore_view })?;
    deserializer.end()
}

/// Drops the exact retired pre-v21 external decode check from completed items.
/// Any other unknown kind, failed outcome, or malformed entry is left
/// untouched so deserialization still flags corruption and moves the file
/// aside.
fn strip_retired_checks(value: &mut serde_json::Value) {
    let Some(items) = value
        .get_mut("items")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for item in items {
        let Some(checks) = item
            .pointer_mut("/state/report/checks")
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        checks.retain(|entry| !is_retired_check(entry));
    }
}

fn is_retired_check(entry: &serde_json::Value) -> bool {
    let Some(object) = entry.as_object() else {
        return false;
    };
    if object.len() != 2
        || object.get("kind").and_then(serde_json::Value::as_str) != Some("avm_decode")
    {
        return false;
    }
    let Some(outcome) = object.get("outcome").and_then(serde_json::Value::as_object) else {
        return false;
    };
    outcome.len() == 2
        && outcome.get("outcome").and_then(serde_json::Value::as_str) == Some("not_run")
        && outcome
            .get("reason")
            .is_some_and(serde_json::Value::is_string)
}

/// The journal in `bytes` with its view left out, when the rest parses.
fn without_view(bytes: &[u8], version: u32) -> Option<Journal> {
    reject_duplicate_keys(bytes, true).ok()?;
    let mut value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value.as_object_mut()?.remove("view")?;
    if version < 21 {
        strip_retired_checks(&mut value);
    }
    serde_json::from_value(value).ok()
}

/// Renames `path` to the first free `<name>.corrupt-<n>` beside it.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let to = free_name(path)?;
    fs::rename(path, &to)?;
    Ok(to)
}

/// The first free `<name>.corrupt-<n>` beside `path`.
fn free_name(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the journal path has no file name"))?
        .to_string_lossy()
        .into_owned();
    for n in 1..=1000 {
        let to = path.with_file_name(format!("{name}.corrupt-{n}"));
        // Only this instance touches the folder (it holds the lock), so the
        // name is still free when it is used.
        match fs::symlink_metadata(&to) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(to),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
    }
    Err(io::Error::other("no free name to move it to"))
}

/// Replaces `path` with `bytes` atomically: a temporary file in the same
/// folder is written, flushed and synced, then renamed over `path`; on Unix
/// the folder is synced too, so the new name survives a power loss.
///
/// # Errors
/// Any I/O error; `path` then still holds its previous contents.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the journal path has no file name"))?;
    let mut temp_name = name.to_owned();
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.flush()?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temp, path));
    if let Err(e) = written {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// The state shared between [`Writer`] and its thread.
type SaveNotice = Box<dyn FnOnce(Result<(), String>) + Send>;

struct ConfirmedWrite {
    journal: Journal,
    generation: u64,
    notify: SaveNotice,
}

#[derive(Default)]
struct Slot {
    /// The newest ordinary journal not yet written.
    pending: Option<Journal>,
    /// A snapshot for which the session waits before it starts a job.
    confirmed: Option<ConfirmedWrite>,
    /// The last journal taken for a write. A change of `staged` alone
    /// writes it again.
    latest: Option<Journal>,
    /// The temporary files that report writers of this process recorded
    /// with [`Staging::record`]. Every write adds them to its journal.
    staged: Vec<StagedFile>,
    /// How many changes of `staged` there were, and how many of those are
    /// in a write that ended.
    staged_changes: u64,
    staged_settled: u64,
    /// Why the last write failed; `None` when it worked.
    failure: Option<String>,
    /// [`Writer::after_write`] callers, with the submission each waits for.
    waiters: Vec<(u64, SaveNotice)>,
    /// How many journals were submitted, and how many of those are settled
    /// (written, or skipped for a newer one).
    submitted: u64,
    settled: u64,
    closed: bool,
}

impl Slot {
    /// Whether a journal was submitted that a change of `staged` can be
    /// written with.
    const fn has_journal(&self) -> bool {
        self.latest.is_some() || self.pending.is_some() || self.confirmed.is_some()
    }

    /// Whether only a change of `staged` waits for a write.
    const fn staged_due(&self) -> bool {
        self.staged_settled < self.staged_changes && self.latest.is_some()
    }
}

type Shared = Arc<(Mutex<Slot>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Slot> {
    // A panic while holding the lock leaves at worst an unwritten journal.
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait<'a>(shared: &'a Shared, slot: MutexGuard<'a, Slot>) -> MutexGuard<'a, Slot> {
    shared.1.wait(slot).unwrap_or_else(PoisonError::into_inner)
}

/// Writes journals on its own thread. Only the newest submitted journal is
/// written; one submitted while a write is under way waits for it.
pub struct Writer {
    shared: Shared,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts the writer for `path`. `report` is called on the writer thread
    /// whenever saving starts failing, fails differently or works again,
    /// with `Err(reason)` or `Ok(())`.
    ///
    /// # Errors
    /// When the thread cannot be started.
    pub fn spawn(
        path: PathBuf,
        report: impl Fn(Result<(), String>) + Send + 'static,
    ) -> io::Result<Self> {
        let shared: Shared = Arc::default();
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("queue-journal".to_owned())
            .spawn(move || {
                let mut last: Result<(), String> = Ok(());
                loop {
                    let (journal, upto, staged_upto, notify) = {
                        let mut slot = lock(&worker);
                        while slot.pending.is_none()
                            && slot.confirmed.is_none()
                            && !slot.staged_due()
                            && !slot.closed
                        {
                            slot = wait(&worker, slot);
                        }
                        let (journal, upto, notify) = if let Some(confirmed) = slot.confirmed.take()
                        {
                            (
                                confirmed.journal,
                                confirmed.generation,
                                Some(confirmed.notify),
                            )
                        } else if let Some(journal) = slot.pending.take() {
                            (journal, slot.submitted, None)
                        } else if let Some(journal) =
                            slot.latest.clone().filter(|_| slot.staged_due())
                        {
                            (journal, slot.settled, None)
                        } else {
                            return;
                        };
                        slot.latest = Some(journal.clone());
                        let mut journal = journal;
                        journal.staged.extend(slot.staged.iter().cloned());
                        (journal, upto, slot.staged_changes, notify)
                    };
                    let result = encode(&journal)
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| {
                            write_atomically(&path, &bytes).map_err(|e| e.to_string())
                        });
                    if result != last {
                        report(result.clone());
                        last.clone_from(&result);
                    }
                    let written: Vec<SaveNotice> = {
                        let mut slot = lock(&worker);
                        slot.settled = upto;
                        slot.staged_settled = staged_upto;
                        slot.failure = result.clone().err();
                        let (done, waiting) = std::mem::take(&mut slot.waiters)
                            .into_iter()
                            .partition(|(generation, _)| *generation <= upto);
                        slot.waiters = waiting;
                        done.into_iter().map(|(_, notify)| notify).collect()
                    };
                    worker.1.notify_all();
                    for notify in notify.into_iter().chain(written) {
                        notify(result.clone());
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Queues `journal` as the newest journal, replacing any unwritten one.
    pub fn submit(&self, journal: Journal) {
        let mut slot = lock(&self.shared);
        slot.pending = Some(journal);
        slot.submitted += 1;
        drop(slot);
        self.shared.1.notify_all();
    }

    /// Writes this exact snapshot before it writes any later ordinary snapshot.
    ///
    /// The writer calls `notify` with the result of this write. If another
    /// confirmed snapshot is waiting, this call immediately reports an error
    /// through `notify`.
    pub fn submit_confirmed(
        &self,
        journal: Journal,
        notify: impl FnOnce(Result<(), String>) + Send + 'static,
    ) {
        let mut slot = lock(&self.shared);
        if slot.confirmed.is_some() {
            drop(slot);
            notify(Err("Wait for the previous queue save.".to_owned()));
            return;
        }
        slot.submitted += 1;
        slot.pending = None;
        slot.confirmed = Some(ConfirmedWrite {
            journal,
            generation: slot.submitted,
            notify: Box::new(notify),
        });
        drop(slot);
        self.shared.1.notify_all();
    }

    /// Calls `notify` with the result of the write that holds everything
    /// submitted so far. It never blocks: when that write is done, it calls
    /// `notify` at once with its result, on this thread. Otherwise the
    /// writer thread calls it.
    pub fn after_write(&self, notify: impl FnOnce(Result<(), String>) + Send + 'static) {
        let mut slot = lock(&self.shared);
        let target = slot.submitted;
        if slot.settled < target {
            slot.waiters.push((target, Box::new(notify)));
            return;
        }
        let result = slot.failure.clone().map_or(Ok(()), Err);
        drop(slot);
        notify(result);
    }

    /// Blocks until everything submitted so far is written (or failed),
    /// the changes of the staged files included.
    pub fn flush(&self) {
        let mut slot = lock(&self.shared);
        let target = slot.submitted;
        let staged = slot.staged_changes;
        while slot.settled < target || slot.staged_settled < staged && slot.has_journal() {
            slot = wait(&self.shared, slot);
        }
    }

    /// The handle that report writers on other threads record their
    /// temporary files with.
    #[must_use]
    pub fn staging(&self) -> Staging {
        Staging(Arc::clone(&self.shared))
    }
}

impl Drop for Writer {
    /// Writes what is pending, then stops the thread.
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
        self.shared.1.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Records the temporary files of report writers in the journal that a
/// [`Writer`] writes. It can be used on any thread.
#[derive(Clone)]
pub struct Staging(Shared);

impl std::fmt::Debug for Staging {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Staging")
    }
}

impl Staging {
    /// Adds `file` to the journal and blocks until a journal that holds it
    /// is written. Call [`Staging::forget`] for it in all cases, after its
    /// file is removed.
    ///
    /// # Errors
    /// When the writer stopped, no journal was submitted yet, or the write
    /// failed.
    pub fn record(&self, file: StagedFile) -> Result<(), String> {
        let mut slot = lock(&self.0);
        if slot.closed {
            return Err("Studio is closing.".to_owned());
        }
        if !slot.has_journal() {
            return Err("The journal was not saved yet.".to_owned());
        }
        slot.staged.push(file);
        slot.staged_changes += 1;
        let target = slot.staged_changes;
        self.0.1.notify_all();
        while slot.staged_settled < target {
            slot = wait(&self.0, slot);
        }
        slot.failure.clone().map_or(Ok(()), Err)
    }

    /// Removes the record of the temporary file `partial`. The next journal
    /// written does not hold it. It does not wait for that write.
    pub fn forget(&self, partial: &WirePath) {
        let mut slot = lock(&self.0);
        let before = slot.staged.len();
        slot.staged.retain(|file| &file.partial != partial);
        if slot.staged.len() != before {
            slot.staged_changes += 1;
            drop(slot);
            self.0.1.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    use studio_domain::settings::{Crf, OutputKind, SpeedPreset};

    use crate::state::INITIAL_SETTINGS;
    use crate::testing::{Scratch, abs};

    fn job() -> JobSpec {
        JobSpec {
            trace: None,
            source: WirePath::from_path(&abs("/m/a.mp4")),
            fingerprint: SourceFingerprint {
                len: 10,
                modified: Some((1, 2)),
            },
            video_stream: 0,
            omissions_acknowledged: true,
            destination: WirePath::from_path(&abs("/m/a.ivf")),
            settings: EncoderSettings {
                output: OutputKind::Av2AnnexB,
                preset: SpeedPreset::new(9).unwrap_or_else(|e| unreachable!("{e}")),
                crf: Crf::new(40).unwrap_or_else(|e| unreachable!("{e}")),
            }
            .into(),
            identity: None,
            purpose: studio_domain::job::JobPurpose::Encode,
            pass_digest: None,
            pass_artifact: None,
        }
    }

    fn digest() -> SourceDigest {
        SourceDigest {
            sha256: "ab".repeat(32),
            bytes: 82,
        }
    }

    /// A result paired with the source of its job, under a user assumption.
    fn comparison() -> SavedComparison {
        use studio_domain::compare::{
            AlignmentBasis, ComparisonSetup, EncodeProvenance, Reference, StreamInput,
        };
        let job = job();
        let report = JobReport {
            timing: None,
            trace: None,
            destination: job.destination.clone(),
            pass_digest: None,
            frames: 5,
            bytes: 82,
            published: None,
            checks: Vec::new(),
            disclosures: Vec::new(),
        };
        let mut setup = ComparisonSetup::new(
            Reference::EncodeSource,
            StreamInput {
                path: job.destination.clone(),
                selection: studio_domain::layers::LayerDecodeSelection::Default,
                encode: EncodeProvenance::of(&job, &report, &[]).map(Box::new),
            },
        );
        setup.basis = AlignmentBasis::AssumedOffset { offset: -2 };
        setup.grain = studio_domain::preview::GrainPolicy::Skip;
        SavedComparison {
            setup,
            identity: None,
            // An unmatched row: only side B has an output.
            position: Some(studio_domain::compare::Position {
                a: None,
                b: Some(4),
            }),
            view: crate::compare::pictures::SavedView {
                mode: crate::compare::pictures::Mode::Difference,
                surface: studio_domain::preview::PictureSurface::Y,
                zoom: 8,
                origin: Some((16, 2)),
                ..crate::compare::pictures::SavedView::default()
            },
        }
    }

    // One fixture holds each kind of journalled value.
    #[allow(clippy::too_many_lines)]
    fn journal() -> Journal {
        let item = |id, state| JournalItem {
            id,
            source: WirePath::from_path(&abs(&format!("/m/{id}.mp4"))),
            size: Some(1234),
            video_stream: None,
            facts: None,
            destination: WirePath::from_path(&abs(&format!("/m/{id}.ivf"))),
            destination_chosen: false,
            acknowledgement: None,
            submitted: None,
            attempt_policy: Vec::new(),
            state,
        };
        Journal {
            version: VERSION,
            next_id: 9,
            exports: crate::export_jobs::ExportJobs::default(),
            earlier_metrics: vec![crate::metrics::tests::saved(
                &abs("/m/a.ivf"),
                &abs("/m/2.ivf"),
            )],
            staged: vec![StagedFile {
                partial: WirePath::from_path(&abs("/m/.report.txt.a1.partial")),
                destination: WirePath::from_path(&abs("/m/report.txt")),
            }],
            workbench: None,
            settings: INITIAL_SETTINGS.into(),
            view: JournalView {
                experiment: None,
                workspace: JournalWorkspace::Analyze,
                shown_document: 1,
                documents: vec![
                    JournalDocument {
                        source: WirePath::from_path(&abs("/m/never read.obu")),
                        origin: JournalOrigin::File,
                        read: None,
                    },
                    JournalDocument {
                        source: WirePath::from_path(&abs("/m/1.ivf")),
                        origin: JournalOrigin::Result {
                            item: 1,
                            source: WirePath::from_path(&abs("/m/1.mp4")),
                            bytes: 82,
                            file: None,
                        },
                        read: Some(JournalRead {
                            digest: Some(digest()),
                            fingerprint: SourceFingerprint {
                                len: 82,
                                modified: Some((5, 6)),
                            },
                            selected_element: Some(3),
                            filter: RowFilter {
                                kind: studio_domain::analysis::KindFilter::Obu { obu_type: 2 },
                                layer: None,
                            },
                            bytes_shown: false,
                            tab: 0,
                            layer: studio_domain::layers::LayerDecodeSelection::Default,
                            grain: studio_domain::preview::GrainPolicy::Apply,
                            surface: studio_domain::preview::PictureSurface::Y,
                            zoom: 2,
                        }),
                    },
                ],
                comparison: Some(comparison()),
                investigation: Record {
                    notes: "The second frame has a seam.\nCheck the tile edge.".into(),
                    bookmarks: vec![crate::investigation::Bookmark {
                        note: "Seam starts here".into(),
                        target: crate::investigation::Target::Stream {
                            name: "1.ivf".into(),
                            digest: digest(),
                            offset: 44,
                            element: "OBU 3 \u{b7} OBU_FRAME".into(),
                            output: Some(1),
                            block: None,
                        },
                    }],
                },
                metrics: Some(crate::metrics::tests::saved(
                    &abs("/m/a.ivf"),
                    &abs("/m/1.ivf"),
                )),
                layout: Layout {
                    timeline: true,
                    timeline_table: false,
                },
            },
            items: vec![
                item(1, JournalState::Waiting),
                item(
                    2,
                    JournalState::Running {
                        job: job(),
                        partial: Some(WirePath::from_path(&abs("/m/.2.ivf.Ab12Cd.partial"))),
                        trace_partial: Some(WirePath::from_path(&abs(
                            "/m/.2.ivf.splot-trace.Q1.partial",
                        ))),
                    },
                ),
                item(
                    3,
                    JournalState::Interrupted {
                        job: job(),
                        publishing: true,
                        cause: JournalCause::AppClosed,
                        destination_present: false,
                        partial: JournalPartial::Kept {
                            path: WirePath::Unix(vec![0xff]),
                            reason: "a folder".into(),
                        },
                        trace_partial: JournalPartial::None,
                    },
                ),
                item(
                    4,
                    JournalState::Unreadable {
                        code: Some(FailureCode::UnsupportedSource),
                        message: "HDR".into(),
                    },
                ),
            ],
        }
    }

    #[test]
    fn a_journal_round_trips_through_its_file() {
        let dir = Scratch::new("round-trip");
        let path = dir.path(FILE_NAME);
        assert_eq!(load(&path), Loaded::Missing);
        let bytes = encode(&journal()).unwrap_or_default();
        assert!(write_atomically(&path, &bytes).is_ok());
        assert_eq!(load(&path), Loaded::Found(journal()));
        // The temporary file does not stay behind.
        assert_eq!(dir.entries(), [FILE_NAME]);
        // The format is readable and names the version first.
        let text = String::from_utf8(bytes).unwrap_or_default();
        assert!(
            text.starts_with(&format!("{{\n  \"version\": {VERSION},")),
            "{text}"
        );
        assert!(text.contains("\"kind\": \"running\""), "{text}");
    }

    /// A journal as a version 1 build wrote it: a completed conversion with
    /// its settings, report and acknowledgement, a chosen destination, and
    /// one interrupted while publishing.
    const VERSION_1: &str = r#"{
  "version": 1,
  "next_id": 7,
  "settings": {"output": "ivf", "preset": 6, "crf": 20},
  "items": [
    {
      "id": 5,
      "source": {"kind": "utf8", "value": "/m/harbour.mp4"},
      "size": 4096,
      "video_stream": 1,
      "facts": null,
      "destination": {"kind": "utf8", "value": "/out/harbour.obu"},
      "destination_chosen": true,
      "acknowledgement": {
        "fingerprint": {"len": 4096, "modified": [1795352441, 421141523]},
        "video_stream": 1,
        "omissions": {"other_video": 0, "audio": 2, "subtitles": 1, "attachments": 0, "other": 0, "chapters": 3},
        "settings": {"output": "av2_annex_b", "preset": 9, "crf": 40}
      },
      "state": {
        "kind": "completed",
        "job": {
          "source": {"kind": "utf8", "value": "/m/harbour.mp4"},
          "fingerprint": {"len": 4096, "modified": [1795352441, 421141523]},
          "video_stream": 1,
          "omissions_acknowledged": true,
          "destination": {"kind": "utf8", "value": "/out/harbour.obu"},
          "settings": {"output": "av2_annex_b", "preset": 9, "crf": 40}
        },
        "report": {
          "destination": {"kind": "utf8", "value": "/out/harbour.obu"},
          "frames": 6,
          "bytes": 178,
          "checks": [],
          "disclosures": []
        }
      }
    },
    {
      "id": 6,
      "source": {"kind": "unix", "value": [47, 109, 47, 255]},
      "size": null,
      "video_stream": null,
      "facts": null,
      "destination": {"kind": "utf8", "value": "/out/raw.ivf"},
      "destination_chosen": false,
      "acknowledgement": null,
      "state": {
        "kind": "interrupted",
        "job": {
          "source": {"kind": "unix", "value": [47, 109, 47, 255]},
          "fingerprint": {"len": 10, "modified": null},
          "video_stream": 0,
          "omissions_acknowledged": false,
          "destination": {"kind": "utf8", "value": "/out/raw.ivf"},
          "settings": {"output": "ivf", "preset": 6, "crf": 20}
        },
        "publishing": true,
        "cause": "app_stopped",
        "destination_present": false,
        "partial": {"fate": "removed", "path": {"kind": "utf8", "value": "/out/.raw.ivf.Ab12.partial"}}
      }
    }
  ]
}"#;

    #[test]
    fn legacy_journals_keep_jobs_settings_and_view() -> serde_json::Result<()> {
        use serde_json::{Value, json};

        let dir = Scratch::new("migrate");
        let path = dir.path(FILE_NAME);
        let mut legacy: Value = serde_json::from_str(VERSION_1)?;
        let analyze = JournalView {
            comparison: None,
            investigation: Record::default(),
            ..journal().view
        };
        for (version, view) in [(1, JournalView::default()), (2, analyze)] {
            legacy["version"] = json!(version);
            if version == 2 {
                legacy["view"] = json!(view);
            }
            let original = serde_json::to_vec(&legacy)?;
            assert!(fs::write(&path, &original).is_ok());
            let Loaded::Found(migrated) = load(&path) else {
                unreachable!("{:?}", load(&path))
            };
            assert_eq!(migrated.version, VERSION);
            assert_eq!(migrated.view, view);
            assert_eq!(fs::read(&path).ok(), Some(original));

            let mut expected = legacy.clone();
            expected["version"] = json!(VERSION);
            expected["view"] = json!(view);
            expected["settings"] = json!({"base": legacy["settings"], "values": {}});
            for i in 0..migrated.items.len() {
                let item = &migrated.items[i];
                assert_eq!(item.submitted, None);
                assert_eq!(item.attempt_policy.as_slice(), &[]);
                let job = &mut expected["items"][i]["state"]["job"];
                job["settings"] = json!({"base": job["settings"], "values": {}});
                job["purpose"] = json!("encode");
            }
            let bytes = encode(&migrated)?;
            let mut actual: Value = serde_json::from_slice(&bytes)?;
            for i in 0..migrated.items.len() {
                let job = actual["items"][i]["state"]["job"]
                    .as_object_mut()
                    .unwrap_or_else(|| unreachable!());
                for field in ["identity", "pass_artifact"] {
                    assert!(job.remove(field).is_none_or(|value| value.is_null()));
                }
            }
            assert_eq!(expected, actual);
            assert!(write_atomically(&path, &bytes).is_ok());
            assert_eq!(load(&path), Loaded::Found(migrated));
        }
        Ok(())
    }

    #[test]
    fn legacy_waiting_jobs_refresh_only_incomplete_source_facts() -> serde_json::Result<()> {
        use serde_json::{Value, json};

        let dir = Scratch::new("refresh-legacy");
        let path = dir.path(FILE_NAME);
        let mut legacy: Value = serde_json::from_str(VERSION_1)?;
        let mut waiting = legacy["items"][0].clone();
        waiting["state"] = json!({"kind": "waiting"});
        waiting["video_stream"] = Value::Null;
        waiting["facts"] = json!({
            "reader": "ffmpeg",
            "fingerprint": {"len": 4096, "modified": [1_795_352_441, 421_141_523]},
            "video_stream": 1,
            "video_tracks": [
                {"stream": 1, "codec": "h264", "width": 64, "height": 36, "attached_picture": false},
                {"stream": 2, "codec": "png", "width": 0, "height": 0, "attached_picture": true}
            ],
            "omissions": {"other_video": 0, "audio": 2, "subtitles": 1, "attachments": 0, "other": 0, "chapters": 3},
            "width": 64,
            "height": 36,
            "frame_rate": {"num": 25, "den": 1},
            "pixel_aspect": null,
            "bit_depth": 8,
            "chroma": "yuv420",
            "frame_count": null,
            "disclosures": []
        });
        let mut with_color = waiting.clone();
        with_color["id"] = json!(7);
        with_color["facts"]["color"] = json!({});
        legacy["items"] = json!([waiting, with_color]);
        for version in [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 18, VERSION,
        ] {
            legacy["version"] = json!(version);
            assert!(fs::write(&path, serde_json::to_vec(&legacy)?).is_ok());
            let Loaded::Found(loaded) = load(&path) else {
                unreachable!("expected a readable journal");
            };
            let first = &loaded.items[0];
            let second = &loaded.items[1];
            if version >= 3 {
                assert_eq!(first.state, JournalState::Waiting);
                assert_eq!(first.video_stream, None);
            } else {
                assert_eq!(first.state, JournalState::Probing);
                assert_eq!(first.video_stream, Some(1));
            }
            assert_eq!(second.state, JournalState::Waiting);
            assert_eq!(second.video_stream, None);
            assert_eq!(first.destination, second.destination);
            assert!(first.destination_chosen);
            assert!(first.acknowledgement.is_some());
            assert_eq!(first.acknowledgement, second.acknowledgement);
            assert_eq!(first.facts, second.facts);
            let sizes: Vec<_> = first
                .facts
                .iter()
                .flat_map(|facts| &facts.video_tracks)
                .map(|track| (track.width, track.height))
                .collect();
            // Before version 19, 0 meant unreported. Version 19 is read as written.
            let unreported = if version < 19 { None } else { Some(0) };
            assert_eq!(
                sizes,
                [(Some(64), Some(36)), (unreported, unreported)],
                "{version}"
            );
            assert_eq!(loaded.settings, INITIAL_SETTINGS.into());
            let restored = crate::recovery::recover(loaded, &crate::recovery::RealDisk);
            assert_eq!(
                restored.items[0].state(),
                if version >= 3 {
                    ItemState::Waiting
                } else {
                    ItemState::Probing
                }
            );
            assert_eq!(restored.items[1].state(), ItemState::Waiting);
            assert!(restored.items.iter().all(|item| item.attempt().is_none()));
        }
        Ok(())
    }

    #[test]
    fn an_unreadable_view_keeps_the_queue_and_a_copy_of_the_file() {
        let dir = Scratch::new("bad-view");
        let path = dir.path(FILE_NAME);
        let mut text: serde_json::Value =
            serde_json::from_slice(&encode(&journal()).unwrap_or_default()).unwrap_or_default();
        text["view"]["workspace"] = "decode".into();
        let bytes = serde_json::to_vec(&text).unwrap_or_default();
        assert!(fs::write(&path, &bytes).is_ok());
        let loaded = load(&path);
        assert!(loaded.may_save());
        let Loaded::ViewUnreadable {
            journal: kept,
            copy,
            error,
        } = loaded
        else {
            unreachable!("{loaded:?}")
        };
        assert!(error.contains("decode"), "{error}");
        // The queue and settings are all there; the view is the default.
        assert_eq!(
            kept,
            Journal {
                view: JournalView::default(),
                ..journal()
            }
        );
        // The file stays, and a copy of it as it was is beside it.
        assert_eq!(copy, dir.path("queue.json.corrupt-1"));
        assert_eq!(fs::read(&copy).ok(), Some(bytes.clone()));
        assert_eq!(fs::read(&path).ok(), Some(bytes));
        // Items that do not parse still move the whole file aside.
        text["items"] = "renamed".into();
        assert!(fs::write(&path, serde_json::to_vec(&text).unwrap_or_default()).is_ok());
        assert!(matches!(load(&path), Loaded::MovedAside { .. }));
    }

    #[test]
    fn invalid_attempt_policy_moves_the_unmodified_journal_aside() -> serde_json::Result<()> {
        let dir = Scratch::new("bad-policy");
        let path = dir.path(FILE_NAME);
        let mut text = serde_json::to_value(journal())?;
        text["items"][1]["attempt_policy"] = "invalid".into();
        let bytes = serde_json::to_vec(&text)?;
        assert!(fs::write(&path, &bytes).is_ok());
        let Loaded::MovedAside { to, error } = load(&path) else {
            unreachable!("expected the malformed journal to move aside");
        };
        assert!(error.contains("invalid"), "{error}");
        assert_eq!(fs::read(&to).ok(), Some(bytes));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn a_newer_version_is_left_untouched_and_not_saved_over() {
        let dir = Scratch::new("too-new");
        let path = dir.path(FILE_NAME);
        let version = VERSION + 1;
        let future =
            format!(r#"{{"version": {version}, "items": "renamed", "view": {{"tabs": []}}}}"#);
        let future = future.as_bytes();
        assert!(fs::write(&path, future).is_ok());
        let loaded = load(&path);
        assert_eq!(loaded, Loaded::TooNew { version });
        assert!(!loaded.may_save());
        assert_eq!(fs::read(&path).ok().as_deref(), Some(future));
    }

    #[test]
    fn a_version_13_journal_gains_no_earlier_measurement() -> serde_json::Result<()> {
        let dir = Scratch::new("version-13");
        let path = dir.path(FILE_NAME);
        let mut old = serde_json::to_value(journal())?;
        old["version"] = 13.into();
        let removed = old
            .as_object_mut()
            .and_then(|journal| journal.remove("earlier_metrics"))
            .is_some();
        assert!(removed, "the fixture has no version 14 field");
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let expected = Journal {
            earlier_metrics: Vec::new(),
            ..journal()
        };
        assert_eq!(load(&path), Loaded::Found(expected.clone()));
        // Version 14 keeps them through a save and a load.
        let bytes = encode(&journal())?;
        assert!(write_atomically(&path, &bytes).is_ok());
        assert_eq!(load(&path), Loaded::Found(journal()));
        Ok(())
    }

    #[test]
    fn a_version_17_journal_has_no_staged_file() -> serde_json::Result<()> {
        let dir = Scratch::new("version-17");
        let path = dir.path(FILE_NAME);
        let mut old = serde_json::to_value(journal())?;
        old["version"] = 17.into();
        let removed = old
            .as_object_mut()
            .and_then(|journal| journal.remove("staged"))
            .is_some();
        assert!(removed, "the fixture has no version 18 field");
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let expected = Journal {
            staged: Vec::new(),
            ..journal()
        };
        assert_eq!(load(&path), Loaded::Found(expected));
        // Version 18 keeps them through a save and a load.
        let bytes = encode(&journal())?;
        assert!(write_atomically(&path, &bytes).is_ok());
        assert_eq!(load(&path), Loaded::Found(journal()));
        Ok(())
    }

    #[test]
    fn a_version_6_journal_gains_an_empty_investigation_and_no_digest() -> serde_json::Result<()> {
        let dir = Scratch::new("version-6");
        let path = dir.path(FILE_NAME);
        let mut old = serde_json::to_value(journal())?;
        old["version"] = 6.into();
        let removed = old["view"]
            .as_object_mut()
            .and_then(|view| view.remove("investigation"))
            .is_some()
            && old["view"]["documents"][1]["read"]
                .as_object_mut()
                .and_then(|read| read.remove("digest"))
                .is_some();
        assert!(removed, "the fixture has no version 7 field");
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let mut expected = journal();
        expected.view.investigation = Record::default();
        if let Some(read) = &mut expected.view.documents[1].read {
            read.digest = None;
        }
        assert_eq!(load(&path), Loaded::Found(expected));
        Ok(())
    }

    #[test]
    fn an_unparsable_journal_is_moved_aside_with_a_free_number() {
        let dir = Scratch::new("corrupt");
        let path = dir.path(FILE_NAME);
        assert!(fs::write(dir.path("queue.json.corrupt-1"), b"older").is_ok());
        for (n, bad) in [
            &b"{\"version\": 1, \"next_id\": "[..],
            b"not json",
            b"{\"version\": 0}",
            b"{\"version\": 1, \"next_id\": 1, \"settings\": {}, \"items\": []}",
        ]
        .iter()
        .enumerate()
        {
            assert!(fs::write(&path, bad).is_ok());
            let loaded = load(&path);
            let expected = dir.path(&format!("queue.json.corrupt-{}", n + 2));
            assert!(
                matches!(&loaded, Loaded::MovedAside { to, .. } if *to == expected),
                "{loaded:?}"
            );
            assert!(loaded.may_save());
            assert_eq!(fs::read(&expected).ok().as_deref(), Some(*bad));
            assert!(!path.exists());
        }
        assert_eq!(
            fs::read(dir.path("queue.json.corrupt-1")).ok().as_deref(),
            Some(&b"older"[..])
        );
    }

    /// A journal that its next item id tells apart.
    fn numbered(next_id: ItemId) -> Journal {
        Journal {
            next_id,
            ..journal()
        }
    }

    /// The next item id of the journal at `path`.
    fn written(path: &Path) -> Option<ItemId> {
        match load(path) {
            Loaded::Found(journal) => Some(journal.next_id),
            _ => None,
        }
    }

    #[test]
    fn a_failed_write_leaves_the_old_journal_and_says_why() {
        let dir = Scratch::new("write-fails");
        // The journal's folder is a regular file: nothing can be created in it.
        let blocker = dir.path("not-a-folder");
        assert!(fs::write(&blocker, b"").is_ok());
        let path = blocker.join(FILE_NAME);
        assert!(write_atomically(&path, b"{}").is_err());

        let (tx, rx) = mpsc::channel();
        let writer = Writer::spawn(path, move |result| {
            let _ = tx.send(result);
        });
        let Ok(writer) = writer else {
            unreachable!("no writer thread")
        };
        writer.submit(journal());
        writer.flush();
        let reported = rx.recv_timeout(Duration::from_secs(10));
        assert!(
            matches!(reported, Ok(Err(ref e)) if !e.is_empty()),
            "{reported:?}"
        );
        // The same failure again is not reported again.
        writer.submit(journal());
        writer.flush();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn confirmed_writes_report_the_exact_snapshot_or_error() {
        let dir = Scratch::new("confirmed-writer");
        let folder = dir.path("blocked");
        let path = folder.join(FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let (tx, rx) = mpsc::channel();
        let failed = tx.clone();
        writer.submit_confirmed(numbered(1), move |result| {
            let _ = failed.send(result.map(|()| None));
        });
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(Err(_))
        ));
        fs::create_dir(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let checked_path = path.clone();
        writer.submit_confirmed(numbered(2), move |result| {
            let _ = tx.send(result.map(|()| written(&checked_path)));
        });
        writer.submit(numbered(3));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(Ok(Some(2))));
        writer.flush();
        assert_eq!(written(&path), Some(3));
    }

    /// `after_write` reports the write that holds everything submitted
    /// before it, at once when that write is done, and its failure.
    #[test]
    fn after_write_reports_the_write_that_holds_the_last_submission() {
        let dir = Scratch::new("after-write");
        let folder = dir.path("blocked");
        let path = folder.join(FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let (tx, rx) = mpsc::channel();
        let wait = Duration::from_secs(10);
        writer.submit(numbered(1));
        let failed = tx.clone();
        writer.after_write(move |result| {
            let _ = failed.send(result.map(|()| None));
        });
        assert!(matches!(rx.recv_timeout(wait), Ok(Err(_))));

        fs::create_dir(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        writer.submit(numbered(2));
        writer.submit(numbered(3));
        let checked = path.clone();
        let sender = tx.clone();
        writer.after_write(move |result| {
            let _ = sender.send(result.map(|()| written(&checked)));
        });
        assert_eq!(rx.recv_timeout(wait), Ok(Ok(Some(3))));
        // Nothing new is submitted: the answer comes at once, on this thread.
        let checked = path.clone();
        writer.after_write(move |result| {
            let _ = tx.send(result.map(|()| written(&checked)));
        });
        assert_eq!(rx.try_recv(), Ok(Ok(Some(3))));
    }

    #[test]
    fn the_writer_writes_the_newest_journal_and_reports_recovery() {
        let dir = Scratch::new("writer");
        let path = dir.path(FILE_NAME);
        let blocked = dir.path("blocked");
        let (tx, rx) = mpsc::channel();
        let writer = Writer::spawn(blocked.join(FILE_NAME), {
            let tx = tx.clone();
            move |result| {
                let _ = tx.send(result);
            }
        });
        let Ok(writer) = writer else {
            unreachable!("no writer thread")
        };
        // The folder does not exist yet: failing, then working once it does.
        writer.submit(numbered(1));
        writer.flush();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(Err(_))
        ));
        assert!(fs::create_dir(&blocked).is_ok());
        writer.submit(numbered(2));
        writer.flush();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(Ok(())));
        assert_eq!(written(&blocked.join(FILE_NAME)), Some(2));
        drop(writer);

        // Many quick submissions end with the last one on disk.
        let writer = Writer::spawn(path.clone(), move |result| {
            let _ = tx.send(result);
        });
        let Ok(writer) = writer else {
            unreachable!("no writer thread")
        };
        for n in 0..200 {
            writer.submit(numbered(n));
        }
        drop(writer);
        assert_eq!(written(&path), Some(199));
    }

    #[test]
    fn a_staged_file_is_on_disk_when_its_record_returns_and_gone_after_forget() {
        let dir = Scratch::new("staging");
        let path = dir.path(FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let staging = writer.staging();
        let file = |name: &str| StagedFile {
            partial: WirePath::from_path(&dir.path(&format!(".{name}.a1.partial"))),
            destination: WirePath::from_path(&dir.path(name)),
        };
        // Nothing to write the record with: no journal of the queue yet.
        assert!(staging.record(file("early.txt")).is_err());
        staging.forget(&file("early.txt").partial);

        let mut snapshot = numbered(4);
        snapshot.staged = vec![file("engine.json")];
        writer.submit(snapshot);
        let thread = {
            let staging = staging.clone();
            let file = file("report.txt");
            thread::spawn(move || staging.record(file))
        };
        assert_eq!(thread.join().ok(), Some(Ok(())));
        let on_disk = |path: &Path| match load(path) {
            Loaded::Found(journal) => Some((journal.next_id, journal.staged)),
            _ => None,
        };
        // The record joins the journal of the session; the queue is kept.
        assert_eq!(
            on_disk(&path),
            Some((4, vec![file("engine.json"), file("report.txt")]))
        );
        staging.forget(&file("report.txt").partial);
        writer.flush();
        assert_eq!(on_disk(&path), Some((4, vec![file("engine.json")])));
        drop(writer);
        assert_eq!(
            staging.record(file("late.txt")),
            Err("Studio is closing.".to_owned())
        );
    }

    #[test]
    fn a_version_11_view_opens_with_the_default_layout_and_view() -> serde_json::Result<()> {
        let dir = Scratch::new("migrate-11");
        let path = dir.path(FILE_NAME);
        let mut value = serde_json::to_value(journal())?;
        value["version"] = serde_json::json!(11);
        let view = &mut value["view"];
        if let Some(view) = view.as_object_mut() {
            view.remove("layout");
        }
        if let Some(read) = view["documents"][1]["read"].as_object_mut() {
            for name in ["tab", "layer", "grain"] {
                read.remove(name);
            }
        }
        // The journal is lenient: a field that this build does not know is ignored.
        view["documents"][1]["read"]["later"] = serde_json::json!(true);
        assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
        let Loaded::Found(migrated) = load(&path) else {
            unreachable!("{:?}", load(&path))
        };
        assert_eq!(migrated.version, VERSION);
        assert_eq!(migrated.view.layout, Layout::default());
        let read = migrated.view.documents[1].read.clone();
        assert_eq!(
            read.map(|r| (r.tab, r.layer, r.grain, r.selected_element)),
            Some((
                0,
                LayerDecodeSelection::Default,
                GrainPolicy::Apply,
                Some(3)
            ))
        );
        Ok(())
    }

    #[test]
    fn a_version_14_view_opens_with_the_default_picture_views() -> serde_json::Result<()> {
        let dir = Scratch::new("migrate-14");
        let path = dir.path(FILE_NAME);
        let mut value = serde_json::to_value(journal())?;
        value["version"] = serde_json::json!(14);
        let view = &mut value["view"];
        if let Some(comparison) = view["comparison"].as_object_mut() {
            comparison.remove("view");
        }
        if let Some(read) = view["documents"][1]["read"].as_object_mut() {
            for name in ["surface", "zoom"] {
                read.remove(name);
            }
        }
        assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
        let Loaded::Found(migrated) = load(&path) else {
            unreachable!("{:?}", load(&path))
        };
        assert_eq!(migrated.version, VERSION);
        assert_eq!(
            migrated.view.comparison.map(|saved| saved.view),
            Some(crate::compare::pictures::SavedView::default())
        );
        let read = migrated.view.documents[1].read.clone();
        assert_eq!(
            read.map(|r| (r.surface, r.zoom, r.tab, r.selected_element)),
            Some((PictureSurface::Rgb, 0, 0, Some(3)))
        );
        Ok(())
    }

    /// A version 16 journal has no published file: its results keep their
    /// jobs and are identified by the size, as before. Version 17 keeps the
    /// published file of a report, a converted result and a compared job.
    #[test]
    fn a_version_16_journal_keeps_results_that_only_their_size_identifies() -> serde_json::Result<()>
    {
        use studio_domain::job::PublishedFile;

        let dir = Scratch::new("migrate-16");
        let path = dir.path(FILE_NAME);
        let mut old = journal();
        let mut done = old.items[0].clone();
        done.id = 5;
        let report = JobReport {
            timing: None,
            trace: None,
            destination: job().destination,
            pass_digest: None,
            frames: 5,
            bytes: 82,
            published: None,
            checks: Vec::new(),
            disclosures: Vec::new(),
        };
        done.state = JournalState::Completed {
            job: job(),
            report: report.clone(),
        };
        old.items.push(done);
        let mut value = serde_json::to_value(&old)?;
        value["version"] = serde_json::json!(16);
        assert!(
            value["items"][4]["state"]["report"]
                .get("published")
                .is_none()
        );
        assert!(
            value["view"]["documents"][1]["origin"]
                .get("file")
                .is_none()
        );
        assert!(fs::write(&path, serde_json::to_vec(&value)?).is_ok());
        let Loaded::Found(migrated) = load(&path) else {
            unreachable!("{:?}", load(&path))
        };
        assert_eq!(migrated.version, VERSION);
        assert!(matches!(
            &migrated.items[4].state,
            JournalState::Completed { report: r, .. } if r.published.is_none() && r.bytes == 82
        ));
        let result = saved(&migrated.view.documents[1]).map(|s| s.origin);
        assert!(
            matches!(&result, Some(Origin::Result(r)) if r.file.is_none() && r.bytes == 82),
            "{result:?}"
        );

        // Version 17 keeps the published file everywhere.
        let file = PublishedFile {
            fingerprint: SourceFingerprint {
                len: 82,
                modified: Some((5, 6)),
            },
            file_id: None,
            digest: digest(),
        };
        let mut new = migrated;
        if let JournalState::Completed { report, .. } = &mut new.items[4].state {
            report.published = Some(Box::new(file.clone()));
        }
        if let JournalOrigin::Result { file: kept, .. } = &mut new.view.documents[1].origin {
            *kept = Some(file.clone());
        }
        if let Some(encode) = new
            .view
            .comparison
            .as_mut()
            .and_then(|saved| saved.setup.b.encode.as_mut())
        {
            encode.file = Some(file.clone());
        }
        let bytes = encode(&new).unwrap_or_default();
        assert!(write_atomically(&path, &bytes).is_ok());
        assert_eq!(load(&path), Loaded::Found(new));
        Ok(())
    }

    #[test]
    fn a_journalled_zoom_that_the_viewer_does_not_offer_is_fit() -> serde_json::Result<()> {
        let mut value = serde_json::to_value(journal())?;
        value["view"]["documents"][1]["read"]["zoom"] = serde_json::json!(3);
        let journal: Journal = serde_json::from_value(value)?;
        let restore = |journal: &Journal| saved(&journal.view.documents[1]).and_then(|s| s.restore);
        assert_eq!(restore(&journal).map(|r| r.zoom), Some(0));
        let mut valid = journal.clone();
        if let Some(read) = &mut valid.view.documents[1].read {
            read.zoom = 16;
        }
        assert_eq!(restore(&valid).map(|r| r.zoom), Some(16));
        Ok(())
    }

    #[test]
    fn a_version_19_journal_defaults_workbench_and_v20_clamps_restored_sizes()
    -> serde_json::Result<()> {
        let dir = Scratch::new("version-20");
        let path = dir.path(FILE_NAME);
        let mut old = serde_json::to_value(journal())?;
        old["version"] = serde_json::json!(19);
        assert!(old.get("workbench").is_none());
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let Loaded::Found(migrated) = load(&path) else {
            unreachable!("{:?}", load(&path));
        };
        assert_eq!(migrated.version, VERSION);
        assert_eq!(migrated.workbench, None);

        let mut custom = migrated;
        custom.workbench = Some(WorkbenchPrefs {
            task: 1,
            inspect_detail: 5,
            navigator_open: true,
            inspector_open: false,
            dock_open: false,
            inspect_bytes_open: true,
            navigator_width: 9999,
            inspector_width: 12,
            dock_height: 800,
        });
        let bytes = encode(&custom)?;
        assert!(write_atomically(&path, &bytes).is_ok());
        let Loaded::Found(loaded) = load(&path) else {
            unreachable!("{:?}", load(&path));
        };
        assert_eq!(loaded, custom);
        let layout = loaded.workbench.map_or_default(WorkbenchPrefs::into_layout);
        assert_eq!(layout.task, AnalyzeTask::Bitstream);
        assert_eq!(layout.inspect_detail, InspectDetail::Blocks);
        assert!(layout.navigator_open);
        assert!(!layout.inspector_open);
        assert!(!layout.dock_open);
        assert!(layout.inspect_bytes_open);
        assert!(!layout.focus_viewer);
        assert_eq!(layout.navigator_width, WorkbenchLayout::NAV_RANGE.1);
        assert_eq!(layout.inspector_width, WorkbenchLayout::INSPECTOR_RANGE.0);
        assert_eq!(layout.dock_height, WorkbenchLayout::DOCK_RANGE.1);
        Ok(())
    }

    #[test]
    fn a_version_20_journal_drops_retired_report_checks_on_migration() -> serde_json::Result<()> {
        use studio_domain::job::{Check, CheckKind, CheckOutcome};

        let dir = Scratch::new("version-21");
        let path = dir.path(FILE_NAME);
        let mut old: serde_json::Value = serde_json::from_str(VERSION_1)?;
        old["version"] = serde_json::json!(20);
        old["items"][0]["state"]["report"]["checks"] = serde_json::json!([
            {"kind": "structure", "outcome": {"outcome": "passed"}},
            {"kind": "splot_decode", "outcome": {"outcome": "passed"}},
            {"kind": "avm_decode", "outcome": {"outcome": "not_run", "reason": "not installed"}}
        ]);
        let expected_checks = vec![
            Check {
                kind: CheckKind::Structure,
                outcome: CheckOutcome::Passed,
            },
            Check {
                kind: CheckKind::SplotDecode,
                outcome: CheckOutcome::Passed,
            },
        ];

        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        let loaded = load(&path);
        let Loaded::Found(migrated) = loaded else {
            unreachable!("{loaded:?}");
        };
        assert_eq!(migrated.version, VERSION);
        let JournalState::Completed { report, .. } = &migrated.items[0].state else {
            unreachable!("{:?}", migrated.items[0].state);
        };
        assert_eq!(report.checks, expected_checks);

        // Pre-v21 with the retired check and a corrupt view recovers the queue.
        let mut bad_view = old.clone();
        bad_view["view"] = serde_json::json!({"workspace": "invalid"});
        assert!(fs::write(&path, serde_json::to_vec(&bad_view)?).is_ok());
        let recovered = load(&path);
        let Loaded::ViewUnreadable { journal, .. } = recovered else {
            unreachable!("{recovered:?}");
        };
        let JournalState::Completed { report, .. } = &journal.items[0].state else {
            unreachable!("{:?}", journal.items[0].state);
        };
        assert_eq!(report.checks, expected_checks);

        // Any other unknown check kind in pre-v21 is still moved aside.
        let mut unknown_kind = old.clone();
        unknown_kind["items"][0]["state"]["report"]["checks"] = serde_json::json!([
            {"kind": "bogus_check", "outcome": {"outcome": "failed", "detail": "broken"}}
        ]);
        assert!(fs::write(&path, serde_json::to_vec(&unknown_kind)?).is_ok());
        assert!(matches!(load(&path), Loaded::MovedAside { .. }));

        // A pre-v21 journal with a malformed check entry is still moved aside.
        let mut corrupt = old.clone();
        corrupt["items"][0]["state"]["report"]["checks"] = serde_json::json!([{"kind": 123}]);
        assert!(fs::write(&path, serde_json::to_vec(&corrupt)?).is_ok());
        assert!(matches!(load(&path), Loaded::MovedAside { .. }));

        // Duplicate top-level keys in pre-v21 are rejected rather than collapsed.
        let duplicate =
            serde_json::to_string(&old)?.replacen("\"items\":", "\"items\":[],\"items\":", 1);
        assert!(fs::write(&path, duplicate.as_bytes()).is_ok());
        assert!(matches!(load(&path), Loaded::MovedAside { .. }));

        // A current-version journal does not silently strip the retired check.
        old["version"] = serde_json::json!(VERSION);
        assert!(fs::write(&path, serde_json::to_vec(&old)?).is_ok());
        assert!(matches!(load(&path), Loaded::MovedAside { .. }));
        Ok(())
    }
}
