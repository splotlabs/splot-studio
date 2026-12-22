// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Compare workspace: one pair of inputs and what the engine read from
//! them.
//!
//! A pair is made from a completed encode and the source its job recorded,
//! or from two AV2 files the user picks. Both sides are read by a dedicated
//! inspect process; [`Compare::event`] turns its answers into a
//! [`ComparisonSession`]. Policy edits change the session only. They never
//! touch a queue item or its job.
//!
//! The journal records the inputs, the policy and the identity of the facts
//! last read ([`SavedComparison`]). No fact is shown from the journal: a
//! restored pair is read again when Compare is shown. The stored identity
//! only detects a change, which is then reported.
//!
//! One read runs at a time ([`Compare::running`]). It has a stored kind
//! ([`OperationKind`]). The accepted pair stays as it is while the read
//! runs. Every end of a read that does not succeed goes through
//! [`Compare::stop`], which keeps the accepted pair exactly.

use serde::{Deserialize, Serialize};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, DescribeInput, EvidenceIdentity,
    ExternalReference, InputIdentity, PairingRefusal, Position, Reference, ReferenceFormat, Side,
    SideFacts, StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::Event;

mod operation;
pub mod pictures;
pub mod semantic;

use operation::{Operation, Round, Rounds};
pub use operation::{OperationKind, Running};

/// The longest raw reference layout, as JSON, that Studio accepts.
pub(crate) const MAX_LAYOUT_BYTES: usize = 8192;

/// The comparison the journal records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedComparison {
    /// The inputs and the policy.
    pub setup: ComparisonSetup,
    /// The identity of the facts last read for them, when both sides were read.
    pub identity: Option<EvidenceIdentity>,
    /// The selected row of the alignment, absent before journal version 9.
    /// It is selected again only when a new read has the same identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,
    /// The picture view, absent before journal version 15. It never
    /// changes the alignment or a measurement.
    #[serde(default)]
    pub view: pictures::SavedView,
}

impl SavedComparison {
    /// Whether every path of the comparison names a file on this kind of system.
    #[must_use]
    pub fn is_native(&self) -> bool {
        let stream = |input: &StreamInput| {
            input.path.to_path_buf().is_ok()
                && input
                    .encode
                    .as_ref()
                    .is_none_or(|encode| encode.source.path.to_path_buf().is_ok())
        };
        stream(&self.setup.b)
            && match &self.setup.a {
                Reference::EncodeSource => true,
                Reference::Stream(input) => stream(input),
                Reference::External(reference) => reference.path.to_path_buf().is_ok(),
            }
    }
}

/// Something the user did in the Compare workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A semantic comparison on the current output row.
    Semantic(semantic::Action),
    /// Compare with Source, on the shown converted file.
    PairResult,
    /// Choose File, for one side.
    Pick(Side),
    /// Choose an independent Y4M or raw reference for side A.
    PickReference,
    /// Apply the explicit file format and film grain variant.
    ImportReference {
        /// Use raw planes when true. Use Y4M when false.
        raw: bool,
        /// Film grain variant of the samples the file contains.
        grain: GrainPolicy,
        /// JSON layout descriptor for raw planes.
        layout: String,
    },
    /// Close the reference setup without changing the pair, or stop the
    /// running read.
    CancelReference,
    /// An alignment basis, by its index in the list the workspace shows.
    Basis(usize),
    /// The index offset of the assumed alignment.
    Offset(i64),
    /// Apply film grain, or compare the pictures before grain.
    Grain(bool),
    /// The decoder operating point of the stream of a side, by its index in
    /// the list the workspace shows.
    OperatingPoint(Side, usize),
    /// Stop the running read. The accepted pair stays.
    Stop,
    /// Close the comparison.
    Close,
    /// Open in Analyze: the stream of this side at the selected row.
    Analyze(Side),
    /// Clone Settings: the requested settings of the encode job of this side.
    CloneSettings(Side),
    /// Re-encode: a new job with the settings of the encode job of this side.
    Reencode(Side),
}

/// The actions that Compare offers for one side, or why each is unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideActions {
    /// Open in Analyze: the output ordinal of the selected row that it selects.
    pub analyze: Result<u64, String>,
    /// Clone Settings and Re-encode: the list item of the encode job.
    pub job: Result<crate::queue::ItemId, String>,
}

/// What the session must do for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Start a new inspect process and send these describe requests. A
    /// process that still reads for an older pair is let go first.
    Read(Vec<(u64, DescribeInput)>),
    /// Let the inspect process go.
    Stop,
    /// The read verified the files of these inputs, at these canonical
    /// paths. `since` is the tick of the record of changed files at its
    /// first read, as [`Compare::read_started`] gave it.
    Verified {
        inputs: Vec<(InputIdentity, Option<WirePath>)>,
        since: u64,
    },
    /// The engine found that these files are not the files that Studio
    /// read. `since` is as for [`Effect::Verified`].
    Changed { files: Vec<Found>, since: u64 },
}

/// A file that a read found is not the file that Studio read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The path that Studio asked for.
    pub(crate) asked: WirePath,
    /// The canonical path of the file that the read opened.
    pub(crate) file: Option<WirePath>,
    /// The canonical path of the file of the accepted pair, or of the
    /// first read of the side.
    pub(crate) expected: Option<WirePath>,
}

/// Why a running read ends without its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopCause<'a> {
    /// The user stopped it, in Compare or in Jobs.
    User,
    /// Another action of the user starts a read in its place.
    Replaced,
    /// The inspect process could not start or ended, for this reason.
    Engine(&'a str),
}

/// The accepted pair. A running read never changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pair {
    /// Restored from the journal and not read in this session.
    Saved(ComparisonSetup),
    Ready(Box<ComparisonSession>),
    Failed {
        setup: ComparisonSetup,
        message: String,
    },
}

impl Pair {
    fn setup(&self) -> &ComparisonSetup {
        match self {
            Self::Saved(setup) | Self::Failed { setup, .. } => setup,
            Self::Ready(session) => &session.setup,
        }
    }

    fn edit_setup(&mut self, edit: impl FnOnce(&mut ComparisonSetup)) {
        match self {
            Self::Saved(setup) | Self::Failed { setup, .. } => edit(setup),
            Self::Ready(session) => session.edit_setup(edit),
        }
    }
}

/// How far the engine has read the stream of one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadProgress {
    /// The side that the engine reads now.
    pub side: Side,
    /// The bytes read so far.
    pub read: u64,
    /// The size of the file.
    pub total: u64,
}

/// What the workspace shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status<'a> {
    /// No pair. The files picked so far, A then B.
    Empty((Option<&'a Reference>, Option<&'a StreamInput>)),
    /// The engine reads the files of this pair.
    Reading(&'a ComparisonSetup),
    /// Both sides are read.
    Ready(&'a ComparisonSession),
    /// The pair cannot be compared.
    Failed {
        /// The inputs.
        setup: &'a ComparisonSetup,
        /// Why.
        message: &'a str,
    },
}

impl<'a> Status<'a> {
    /// The inputs and policy of the pair, when there is one.
    #[must_use]
    pub const fn setup(&self) -> Option<&'a ComparisonSetup> {
        match self {
            Self::Empty(_) => None,
            Self::Reading(setup) | Self::Failed { setup, .. } => Some(setup),
            Self::Ready(session) => Some(&session.setup),
        }
    }
}

/// The Compare workspace's model.
#[derive(Debug, Default)]
pub struct Compare {
    /// Files picked while the pair is incomplete, A then B.
    picked: (Option<Reference>, Option<StreamInput>),
    reference_path: Option<WirePath>,
    reference_error: Option<String>,
    /// Monotonic counter incremented whenever a new reference draft is opened or replaced.
    reference_draft_seq: u64,
    /// The accepted pair.
    pair: Option<Pair>,
    /// The read that runs now.
    running: Option<Operation>,
    /// The identity of the facts of the accepted pair, or the identity that
    /// the journal recorded for it.
    expected: Option<EvidenceIdentity>,
    /// A message about the accepted pair.
    notice: Option<String>,
    /// The notice reports a check of the files. It is not a problem.
    notice_is_check: bool,
    /// Separate drag-and-drop guidance or refusal notice (`(message, is_problem)`).
    drop_notice: Option<(String, bool)>,
    /// Operation sequence ID that emitted an active busy-drop notice, so it
    /// retires once that pass finishes.
    drop_notice_operation: Option<u64>,
    /// How the last read that kept the accepted pair ended: a stop, an
    /// engine end or a refusal. The next read clears it.
    outcome: Option<String>,
    next_request: u64,
    next_operation: u64,
    running_operation: Option<u64>,
    dirty: bool,
}

impl Compare {
    /// The model of a journalled comparison. Nothing is read yet.
    #[must_use]
    pub fn restored(saved: Option<SavedComparison>) -> Self {
        let mut compare = Self::default();
        if let Some(saved) = saved {
            compare.pair = Some(Pair::Saved(saved.setup));
            compare.expected = saved.identity;
        }
        compare
    }

    /// Takes the comparison of an opened investigation in place of the
    /// current pair. Nothing is read yet. Request ids go on counting, so an
    /// answer for the replaced pair changes nothing.
    pub(crate) fn replace(&mut self, saved: Option<SavedComparison>) -> Vec<Effect> {
        *self = Self {
            next_request: self.next_request,
            next_operation: self.next_operation,
            reference_draft_seq: self.reference_draft_seq,
            dirty: true,
            ..Self::restored(saved)
        };
        vec![Effect::Stop]
    }

    /// The accepted pair: the pair that a running read keeps until it succeeds.
    const fn accepted(&self) -> Option<&Pair> {
        self.pair.as_ref()
    }

    /// The canonical path of the file of `side` of the accepted pair, when
    /// the running read reads the same input on that side. A read of
    /// another input, such as a new side B, expects no file of the pair.
    fn accepted_file(&self, side: Side) -> Option<WirePath> {
        let (Some(Pair::Ready(session)), Some(running)) = (self.accepted(), &self.running) else {
            return None;
        };
        let same = running.setup.describe(side).ok()? == session.setup.describe(side).ok()?;
        same.then(|| session.facts(side).file.clone()).flatten()
    }

    /// The running read, if any.
    #[must_use]
    pub fn running(&self) -> Option<Running<'_>> {
        self.running.as_ref().map(Operation::running)
    }

    /// Whether a running read replaces the accepted pair only when it
    /// succeeds. Inputs that change the pair wait until it ends.
    pub(crate) fn locked(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|operation| operation.kind.replaces_accepted())
    }

    /// Whether a running read locks the reference setup and side picks.
    #[must_use]
    pub fn setup_locked(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|operation| operation.kind.locks_reference_setup())
    }

    /// Whether Compare is reading a pair or locked by an active pass.
    #[must_use]
    pub fn busy(&self) -> bool {
        matches!(self.status(), Status::Reading(_)) || self.setup_locked()
    }

    /// Whether Compare is reading or running any pass (including `Check`) that
    /// declines file drops.
    #[must_use]
    pub fn drop_busy(&self) -> bool {
        self.busy() || self.running.is_some()
    }

    /// Which side slots are unset when no pair is accepted or reading (`(a_empty, b_empty)`).
    #[must_use]
    pub(crate) fn empty_slots(&self) -> (bool, bool) {
        match self.status() {
            Status::Empty((a, b)) => (a.is_none(), b.is_none()),
            Status::Reading(_) | Status::Ready(_) | Status::Failed { .. } => (false, false),
        }
    }

    /// Whether the next dropped AV2 stream targets Side A (otherwise Side B).
    #[must_use]
    pub fn drop_targets_side_a(&self) -> bool {
        (self.empty_slots().0 && self.reference_draft().is_none()) || self.pending_b().is_some()
    }

    /// Monotonic sequence counter incremented whenever a new reference draft is
    /// opened or replaced, so `ReferenceSetup` can reset its inputs.
    #[must_use]
    pub fn reference_draft_seq(&self) -> i32 {
        i32::try_from(self.reference_draft_seq & u64::from(i32::MAX as u32)).unwrap_or(0)
    }

    /// Whether the accepted pair uses an encode job's source as Side A.
    #[must_use]
    pub(crate) fn accepted_has_encode_source(&self) -> bool {
        self.accepted()
            .is_some_and(|pair| pair.setup().a == Reference::EncodeSource)
    }

    /// What the journal records.
    #[must_use]
    pub fn saved(&self) -> Option<SavedComparison> {
        let (setup, identity) = match self.status() {
            Status::Ready(session) => (&session.setup, session.identity()),
            status => (status.setup()?, self.expected.clone()),
        };
        // A new reference stays in Compare until the engine accepts it.
        if matches!(setup.a, Reference::External(_)) && identity.is_none() {
            return None;
        }
        Some(SavedComparison {
            setup: setup.clone(),
            identity,
            // The picture area owns the position and the view. The session
            // adds them.
            position: None,
            view: pictures::SavedView::default(),
        })
    }

    /// What the workspace shows: the accepted pair, or else the new pair
    /// that is read now.
    #[must_use]
    pub fn status(&self) -> Status<'_> {
        match (self.accepted(), &self.running) {
            (Some(Pair::Saved(setup)), _) => Status::Reading(setup),
            (Some(Pair::Ready(session)), _) => Status::Ready(session),
            (Some(Pair::Failed { setup, message }), _) => Status::Failed { setup, message },
            (None, Some(operation)) => Status::Reading(&operation.setup),
            (None, None) => Status::Empty((self.picked.0.as_ref(), self.picked.1.as_ref())),
        }
    }

    /// A message about the accepted pair that is not a failure.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Whether the notice is a problem. The result of a check that found no
    /// change is not.
    #[must_use]
    pub const fn notice_is_problem(&self) -> bool {
        self.notice.is_some() && !self.notice_is_check
    }

    /// Separate drag-and-drop guidance or refusal notice (`(message, is_problem)`).
    #[must_use]
    pub fn drop_notice(&self) -> Option<(&str, bool)> {
        self.drop_notice
            .as_ref()
            .map(|(message, problem)| (message.as_str(), *problem))
    }

    /// Sets the drag-and-drop notice without disturbing accepted-pair or check notices.
    pub(crate) fn set_notice(&mut self, message: impl Into<String>, problem: bool) {
        self.drop_notice = Some((message.into(), problem));
        self.drop_notice_operation = None;
        self.dirty = true;
    }

    /// Records a busy-drop refusal tied to the active running operation so it
    /// retires automatically when that pass ends.
    pub(crate) fn set_busy_drop_notice(&mut self, message: impl Into<String>) {
        self.drop_notice = Some((message.into(), true));
        self.drop_notice_operation = self.running.as_ref().and(self.running_operation);
        self.dirty = true;
    }

    fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_is_check = false;
    }

    /// Clears the drag-and-drop notice without disturbing accepted-pair or check notices.
    pub(crate) fn clear_drop_notice(&mut self) {
        let had_notice = self.drop_notice.take().is_some();
        let had_op = self.drop_notice_operation.take().is_some();
        if had_notice || had_op {
            self.dirty = true;
        }
    }

    fn retire_drop_notice(&mut self, finished_op: Option<u64>) {
        if let (Some(finished), Some(waiting)) = (finished_op, self.drop_notice_operation)
            && finished == waiting
        {
            self.drop_notice = None;
            self.drop_notice_operation = None;
            self.dirty = true;
        }
    }

    /// How the last read that kept the accepted pair ended: a stop, an
    /// engine end or a refusal. The next read clears it.
    #[must_use]
    pub fn outcome(&self) -> Option<&str> {
        self.outcome.as_deref()
    }

    /// Whether the model changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// The progress of the side that the engine reads now. The engine reads
    /// the sides one after the other. A source is probed and sends none.
    #[must_use]
    pub fn progress(&self) -> Option<ReadProgress> {
        let round = self.running.as_ref()?.rounds.current();
        [Side::A, Side::B]
            .into_iter()
            .zip(round.facts.iter().zip(round.progress))
            .find_map(|(side, (facts, progress))| match (facts, progress) {
                (None, Some((read, total))) => Some(ReadProgress { side, read, total }),
                _ => None,
            })
    }

    /// Pairs a completed encode with the source its job recorded. A read
    /// that would replace the accepted pair stops first. When the accepted
    /// pair is this one and read, both files are read again to check them:
    /// the pair keeps its policy, its operating point and its position
    /// unless a file changed. A pair that failed is read again at the stream
    /// default. A pair that is read now stays as it is.
    pub(crate) fn pair_encode(&mut self, result: StreamInput) -> Vec<Effect> {
        // The end message of the replaced read itself. The outcome can be
        // older: an import keeps the end message of the check it replaced.
        let replaced = self
            .running()
            .filter(|_| self.locked())
            .map(|running| running.replaced());
        let mut effects = if replaced.is_some() {
            self.stop(StopCause::Replaced)
        } else {
            Vec::new()
        };
        let shown = self.status().setup().is_some_and(|setup| {
            setup.a == Reference::EncodeSource && setup.b.same_stream(&result)
        });
        effects.extend(match self.accepted() {
            Some(Pair::Ready(_)) if shown && self.running.is_none() => self.check(),
            // A read of this pair runs, or a restored pair waits until Compare shows it.
            Some(Pair::Ready(_) | Pair::Saved(_)) | None if shown => Vec::new(),
            _ => self.start(ComparisonSetup::new(Reference::EncodeSource, result)),
        });
        // The next read keeps the reason why the replaced read ended, unless
        // the reference setup still shows it.
        if replaced.is_some()
            && self.reference_draft().map(|(_, error)| error) != replaced.as_deref()
        {
            self.outcome = replaced;
        }
        effects
    }

    /// Reads both files of the accepted session again. The session stays shown.
    fn check(&mut self) -> Vec<Effect> {
        let Some(Pair::Ready(session)) = self.accepted() else {
            return Vec::new();
        };
        let setup = session.setup.clone();
        // The result of an earlier check does not apply while this one runs.
        if self.notice_is_check {
            self.clear_notice();
        }
        self.begin(OperationKind::Check, setup)
    }

    /// The reference file awaiting setup.
    #[must_use]
    pub fn reference_draft(&self) -> Option<(&WirePath, &str)> {
        self.reference_path
            .as_ref()
            .map(|path| (path, self.reference_error.as_deref().unwrap_or_default()))
    }

    pub(crate) fn set_reference_draft(&mut self, path: Option<WirePath>) {
        if self.waiting_for_b() {
            self.picked.0 = None;
        }
        if path.is_some() {
            self.reference_draft_seq = self.reference_draft_seq.wrapping_add(1);
        }
        self.reference_path = path;
        self.reference_error = None;
        self.dirty = true;
    }

    /// Whether the user submitted the reference before choosing side B.
    pub(crate) fn waiting_for_b(&self) -> bool {
        matches!(self.picked, (Some(Reference::External(_)), None))
    }

    /// Cancel of the reference setup. While a read runs it is the stop of
    /// that read, and the setup stays. Otherwise it closes the setup.
    pub(crate) fn cancel_reference(&mut self) -> Vec<Effect> {
        if self.running.is_some() {
            return self.stop(StopCause::User);
        }
        self.set_reference_draft(None);
        Vec::new()
    }

    pub(crate) fn import_reference(
        &mut self,
        raw: bool,
        grain: GrainPolicy,
        layout: &str,
    ) -> Vec<Effect> {
        let setup_locked = self
            .running
            .as_ref()
            .is_some_and(|operation| operation.kind.locks_reference_setup());
        let Some(path) = self.reference_path.clone().filter(|_| !setup_locked) else {
            return Vec::new();
        };
        let format = if raw {
            let parsed = if layout.len() > MAX_LAYOUT_BYTES {
                Err(format!("The layout exceeds {MAX_LAYOUT_BYTES} bytes."))
            } else {
                serde_json::from_str(layout)
                    .map_err(|error| format!("Correct the raw layout JSON. {error}"))
            };
            match parsed {
                Ok(layout) => ReferenceFormat::Raw(layout),
                Err(message) => {
                    // A later B pick must not import the layout that this one replaced.
                    if self.waiting_for_b() {
                        self.picked.0 = None;
                    }
                    self.reference_error = Some(message);
                    self.dirty = true;
                    return Vec::new();
                }
            }
        } else {
            ReferenceFormat::Y4m
        };
        let reference = Reference::External(ExternalReference {
            path,
            grain,
            format,
        });
        let Some(b) = self.next_b() else {
            self.picked.0 = Some(reference);
            self.reference_error = None;
            self.dirty = true;
            return Vec::new();
        };
        self.start_import(reference, b)
    }

    fn start_import(&mut self, reference: Reference, b: StreamInput) -> Vec<Effect> {
        let mut setup = ComparisonSetup::new(reference, b);
        if let Some(previous) = self.status().setup() {
            setup.grain = previous.grain;
            if let (Reference::External(previous_reference), Reference::External(new_reference)) =
                (&previous.a, &setup.a)
                && previous_reference.path == new_reference.path
            {
                setup.basis = previous.basis;
            }
        }
        self.reference_error = None;
        // A picked side B stays until the read succeeds.
        self.picked.0 = None;
        self.begin(OperationKind::Import, setup)
    }

    /// Sets the stream of `side`. The pair is read once both sides are set.
    /// An accepted pair stays until the new pair is read: a stop or a
    /// failure of the read returns to it. A new side B for the pair of an
    /// encode with its source has no side A, because the source belonged to
    /// the result that it replaces. It waits for a pick of side A.
    pub(crate) fn pick(&mut self, side: Side, input: StreamInput) -> Vec<Effect> {
        if self.locked() {
            return Vec::new();
        }
        match side {
            Side::A => self.pick_reference(Reference::Stream(input)),
            Side::B => {
                if matches!(self.status(), Status::Empty(_)) && self.reference_path.is_some() {
                    if let Some(a) = self.picked.0.take() {
                        // The open reference draft stays for its own Import.
                        return if matches!(a, Reference::External(_)) {
                            self.start_import(a, input)
                        } else {
                            self.begin(OperationKind::NewPair, ComparisonSetup::new(a, input))
                        };
                    }
                    self.picked.1 = Some(input);
                    self.dirty = true;
                    return Vec::new();
                }
                if let Some(previous) = self.accepted().map(Pair::setup) {
                    if previous.a == Reference::EncodeSource {
                        self.picked.1 = Some(input);
                        self.dirty = true;
                        return Vec::new();
                    }
                    let setup = ComparisonSetup::new(previous.a.clone(), input);
                    // An open reference draft stays for its own Import. Its error was about the old B.
                    self.reference_error = None;
                    return self.begin(OperationKind::ReplaceB, setup);
                }
                let a = self
                    .status()
                    .setup()
                    .map(|setup| &setup.a)
                    .and_then(|a| {
                        // The encode source belonged to the result this replaces.
                        (!matches!(a, Reference::EncodeSource)).then(|| a.clone())
                    })
                    .or_else(|| self.picked.0.take());
                // The draft also stays when side A is a stream. Only Import replaces side A.
                let draft = self.reference_path.take();
                let effects = self.set_picks(a, Some(input));
                self.reference_path = draft;
                effects
            }
        }
    }

    /// The file that the user picked for side B of the next pair, while the
    /// accepted pair stays. The next pick or import of side A reads it.
    #[must_use]
    pub fn pending_b(&self) -> Option<&StreamInput> {
        self.pair.as_ref().and(self.picked.1.as_ref())
    }

    /// The side B of the next read: the file that the user picked for it,
    /// or else the side B in use.
    fn next_b(&self) -> Option<StreamInput> {
        self.picked
            .1
            .clone()
            .or_else(|| self.status().setup().map(|setup| setup.b.clone()))
    }

    fn pick_reference(&mut self, a: Reference) -> Vec<Effect> {
        let b = self.next_b();
        match (b, self.pair.is_some()) {
            (Some(b), true) => {
                self.set_reference_draft(None);
                self.begin(OperationKind::ReplacePair, ComparisonSetup::new(a, b))
            }
            (b, _) => self.set_picks(Some(a), b),
        }
    }

    fn set_picks(&mut self, a: Option<Reference>, b: Option<StreamInput>) -> Vec<Effect> {
        self.set_reference_draft(None);
        match (a, b) {
            (Some(a), Some(b)) => self.start(ComparisonSetup::new(a, b)),
            (a, b) => {
                self.picked = (a, b);
                self.pair = None;
                self.running = None;
                let finished_op = self.running_operation.take();
                self.retire_drop_notice(finished_op);
                self.expected = None;
                self.clear_notice();
                self.outcome = None;
                vec![Effect::Stop]
            }
        }
    }

    /// Reads a new pair in place of the accepted pair.
    fn start(&mut self, setup: ComparisonSetup) -> Vec<Effect> {
        self.picked = (None, None);
        self.set_reference_draft(None);
        self.pair = None;
        self.clear_notice();
        self.expected = None;
        self.begin(OperationKind::NewPair, setup)
    }

    /// A decision pair refers to exact outputs. An ordinary file pick
    /// can instead use a replacement as an independent stream.
    pub(crate) fn open_published(&mut self, setup: ComparisonSetup) -> Vec<Effect> {
        let mut effects = self.replace(None);
        effects.extend(self.start(setup));
        if let Some(operation) = &mut self.running {
            operation.require_published = true;
        }
        effects
    }

    /// Reads a restored pair, once Compare is shown.
    pub(crate) fn read_saved(&mut self) -> Vec<Effect> {
        match self.accepted() {
            Some(Pair::Saved(setup)) if self.running.is_none() => {
                let setup = setup.clone();
                self.begin(OperationKind::Restore, setup)
            }
            _ => Vec::new(),
        }
    }

    fn request_ids(&mut self) -> [u64; 2] {
        let requests = [self.next_request + 1, self.next_request + 2];
        self.next_request += 2;
        requests
    }

    /// Starts a read of `kind`. A read that ran before is let go. A check
    /// that a change of the pair replaces says so: a new pair replaces
    /// the pair that it checked. A read that Studio starts by itself keeps
    /// the end message of the read before it.
    fn begin(&mut self, kind: OperationKind, setup: ComparisonSetup) -> Vec<Effect> {
        self.dirty = true;
        if !kind.automatic() {
            self.clear_drop_notice();
            self.outcome = self
                .running()
                .filter(|running| running.kind == OperationKind::Check && kind.replaces_accepted())
                .map(|running| running.replaced());
        }
        let requests = self.request_ids();
        let reads = Operation::first_reads(kind);
        let describes: Result<Vec<_>, _> = [Side::A, Side::B]
            .into_iter()
            .zip(requests)
            .zip(reads)
            .filter(|(_, reads)| *reads)
            .map(|((side, request), _)| setup.describe(side).map(|input| (request, input)))
            .collect();
        self.next_operation += 1;
        self.running_operation = Some(self.next_operation);
        self.running = Some(Operation {
            kind,
            setup,
            rounds: Rounds::First(Round::new(requests, reads)),
            require_published: false,
            since: 0,
        });
        match describes {
            Ok(describes) => vec![Effect::Read(describes)],
            Err(refusal) => self.fail(&refusal.to_string()),
        }
    }

    /// Decodes the stream of `side` at another operating point. Studio also
    /// verifies the reference again if side A is an external file. The
    /// evidence identity contains the selection, so results of the old
    /// selection do not apply to the new session. Only a read pair can
    /// change, because its facts name the operating points of the stream.
    pub(crate) fn select(&mut self, side: Side, selection: LayerDecodeSelection) -> Vec<Effect> {
        let Some(Pair::Ready(session)) = self.accepted().filter(|_| self.running.is_none()) else {
            return Vec::new();
        };
        let mut setup = session.setup.clone();
        let input = match (side, &mut setup.a) {
            (Side::B, _) => &mut setup.b,
            (Side::A, Reference::Stream(input)) => input,
            (Side::A, Reference::EncodeSource | Reference::External(_)) => return Vec::new(),
        };
        let declared = selection == LayerDecodeSelection::Default
            || session.facts(side).operating_points.contains(&selection);
        if input.selection == selection || !declared {
            return Vec::new();
        }
        input.selection = selection;
        self.begin(OperationKind::OperatingPoint(side), setup)
    }

    fn edit_policy(&mut self, edit: impl Fn(&mut ComparisonSetup)) {
        if let Some(pair) = &mut self.pair {
            pair.edit_setup(&edit);
            self.dirty = true;
        }
        if let Some(operation) = &mut self.running {
            edit(&mut operation.setup);
            self.dirty = true;
        }
        // The accepted identity follows the policy. Its files stay the same.
        if let (Some(expected), Some(pair)) = (&mut self.expected, &self.pair) {
            expected.grain = pair.setup().grain;
            expected.basis = pair.setup().basis;
        }
    }

    /// Changes the alignment policy of the pair.
    pub(crate) fn set_basis(&mut self, basis: AlignmentBasis) {
        self.edit_policy(|setup| setup.basis = basis);
    }

    /// Changes the film grain policy of the pair.
    pub(crate) fn set_grain(&mut self, grain: GrainPolicy) {
        self.edit_policy(|setup| setup.grain = grain);
    }

    /// Forgets the pair, the picked files and the reference setup, and lets
    /// any read go.
    pub(crate) fn close(&mut self) -> Vec<Effect> {
        *self = Self {
            next_request: self.next_request,
            next_operation: self.next_operation,
            reference_draft_seq: self.reference_draft_seq,
            dirty: true,
            ..Self::default()
        };
        vec![Effect::Stop]
    }

    /// Ends the running read without its result, for every cause: a stop
    /// in Compare or in Jobs, or an end of the engine. It never closes the
    /// reference setup.
    pub(crate) fn stop(&mut self, cause: StopCause<'_>) -> Vec<Effect> {
        let Some(running) = self.running() else {
            return Vec::new();
        };
        let message = match cause {
            StopCause::User => running.stopped(),
            StopCause::Replaced => running.replaced(),
            StopCause::Engine(detail) => running.engine_stopped(detail),
        };
        self.end(message, false)
    }

    /// Ends the running read because the engine refused it, it read facts
    /// that the result cannot use, or the pair cannot be made.
    fn refuse(&mut self, message: String) -> Vec<Effect> {
        self.end(message, true)
    }

    /// Refuses the running read for `detail`, a reason that does not name
    /// the read or its file.
    fn fail(&mut self, detail: &str) -> Vec<Effect> {
        let Some(running) = self.running() else {
            return Vec::new();
        };
        let message = running.refused(detail);
        self.refuse(message)
    }

    /// Returns to the accepted pair with `message`. A read that has no
    /// accepted pair to return to fails with it.
    fn end(&mut self, message: String, refused: bool) -> Vec<Effect> {
        let Some(operation) = self.running.take() else {
            return Vec::new();
        };
        let finished_op = self.running_operation.take();
        self.retire_drop_notice(finished_op);
        self.dirty = true;
        match operation.kind {
            // The accepted pair does not read now. Its earlier facts do not apply.
            OperationKind::Check if refused => {
                self.clear_notice();
                if let Some(pair) = self.pair.take() {
                    self.pair = Some(Pair::Failed {
                        setup: pair.setup().clone(),
                        message,
                    });
                }
            }
            OperationKind::Restore | OperationKind::NewPair => {
                self.pair = Some(Pair::Failed {
                    setup: operation.setup,
                    message,
                });
            }
            OperationKind::Import => {
                if self.pair.is_none() {
                    self.picked = (None, Some(operation.setup.b));
                }
                self.reference_error = Some(message);
            }
            OperationKind::Check
            | OperationKind::ReplaceB
            | OperationKind::ReplacePair
            | OperationKind::OperatingPoint(_) => {
                self.outcome = Some(message);
            }
        }
        vec![Effect::Stop]
    }

    /// The session started the first read of the running operation at tick
    /// `ticket` of its record of changed files. The verification at the end
    /// clears only reports before that tick.
    pub(crate) fn read_started(&mut self, ticket: u64) {
        if let Some(operation) = self
            .running
            .as_mut()
            .filter(|operation| operation.since == 0)
        {
            operation.since = ticket;
        }
    }

    /// One answer from the inspect process. An answer to a request of an
    /// older read or round changes nothing.
    pub(crate) fn event(&mut self, request: u64, event: Event) -> Vec<Effect> {
        let Some(at) = self.running.as_ref().and_then(|operation| {
            let requests = operation.rounds.current().requests;
            requests.iter().position(|id| *id == request)
        }) else {
            return Vec::new();
        };
        let side = [Side::A, Side::B][at];
        let expected = self.accepted_file(side);
        let Some(operation) = &mut self.running else {
            return Vec::new();
        };
        let round = operation.rounds.current_mut();
        let since = operation.since;
        match event {
            Event::CompareDescribed {
                codec_revision,
                facts,
            } => {
                if operation.require_published && !published(&operation.setup, side, &facts) {
                    let asked = operation.setup.describe(side).ok();
                    let mut effects = self.fail(&format!(
                        "Side {side} does not match the verified trace output. Check the pair again."
                    ));
                    if let Some(input) = asked {
                        effects.push(Effect::Changed {
                            files: vec![Found {
                                asked: input.path().clone(),
                                file: facts.file.clone(),
                                expected,
                            }],
                            since,
                        });
                    }
                    return effects;
                }
                let picked_b = self.picked.1.is_some();
                if let Some(accepted) = &self.expected
                    && let Some((reason, changed)) = operation.running().refusal(
                        side,
                        &facts,
                        &codec_revision,
                        accepted,
                        picked_b,
                    )
                {
                    let file = facts.file.clone();
                    let mut effects = self.refuse(reason);
                    effects.extend(changed.map(|asked| Effect::Changed {
                        files: vec![Found {
                            asked,
                            file,
                            expected,
                        }],
                        since,
                    }));
                    return effects;
                }
                let round = operation.rounds.current_mut();
                round.facts[at] = Some(*facts);
                round.codec_revision = Some(codec_revision);
                self.dirty = true;
                self.advance()
            }
            Event::CompareProgress { read, total } => {
                round.progress[at] = Some((read, total));
                self.dirty = true;
                Vec::new()
            }
            Event::CompareFailed {
                code,
                message,
                file,
            } => {
                let source =
                    matches!(operation.setup.a, Reference::EncodeSource) && side == Side::A;
                let source_changed = code == AnalysisFailure::SourceChanged;
                let changed = (source_changed || operation.require_published)
                    .then(|| operation.setup.describe(side).ok())
                    .flatten()
                    .map(|input| Effect::Changed {
                        files: vec![Found {
                            asked: input.path().clone(),
                            file,
                            expected,
                        }],
                        since,
                    });
                let mut effects = self.fail(&if source && source_changed {
                    PairingRefusal::SourceChanged.to_string()
                } else {
                    format!("The engine cannot read side {side}. {message}")
                });
                effects.extend(changed);
                effects
            }
            Event::Error { message, .. } => {
                self.fail(&format!("The engine refused the request. {message}"))
            }
            _ => Vec::new(),
        }
    }

    /// The facts of `side` in the accepted session. An operating point
    /// read keeps the other side.
    fn retained(&self, side: Side) -> Option<SideFacts> {
        match self.accepted() {
            Some(Pair::Ready(session)) => Some(session.facts(side).clone()),
            _ => None,
        }
    }

    /// Goes on once the round under way has its answers: a check ends, a
    /// first round that needs it starts the second read of side A, and
    /// else Studio makes the session.
    fn advance(&mut self) -> Vec<Effect> {
        let Some(operation) = &self.running else {
            return Vec::new();
        };
        if !operation.rounds.current().complete() {
            return Vec::new();
        }
        let running = operation.running();
        let (first, confirm) = match &operation.rounds {
            Rounds::First(_) if operation.kind == OperationKind::Check => return self.checked(),
            Rounds::First(first) if running.confirms() => {
                let first = first.clone();
                return self.confirm(first);
            }
            Rounds::First(first) => (first, None),
            Rounds::Confirm { first, confirm } => (first.as_ref(), Some(confirm)),
        };
        if let Some(confirm) = confirm {
            if confirm.codec_revision != first.codec_revision {
                return self.refuse(running.codec_changed());
            }
            // Side A must read the same in both rounds. Separate file reads
            // cannot make an atomic snapshot of two paths.
            let before = first.facts[0].clone().or_else(|| self.retained(Side::A));
            if confirm.facts[0] != before {
                let changed = operation.setup.describe(Side::A).ok().map(|input| {
                    // A second read of another file is no change of the first.
                    Effect::Changed {
                        files: vec![Found {
                            asked: input.path().clone(),
                            file: confirm.facts[0].as_ref().and_then(|now| now.file.clone()),
                            expected: before.and_then(|then| then.file),
                        }],
                        since: operation.since,
                    }
                });
                let mut effects = self.refuse(running.file_changed());
                effects.extend(changed);
                return effects;
            }
        }
        // The latest read of each side. An operating point read keeps the
        // accepted facts of the side that it does not read.
        let fact = |side: Side| {
            let at = usize::from(side == Side::B);
            confirm
                .and_then(|round| round.facts[at].clone())
                .or_else(|| first.facts[at].clone())
                .or_else(|| self.retained(side))
        };
        let (Some(a), Some(b), Some(codec_revision)) =
            (fact(Side::A), fact(Side::B), first.codec_revision.clone())
        else {
            // Only an operating point read of a Ready pair skips a side.
            return self.fail("Studio has no facts of one side. Choose the files again.");
        };
        let setup = operation.setup.clone();
        self.accept(setup, codec_revision, a, b)
    }

    /// Starts the second read of side A after the first round.
    fn confirm(&mut self, first: Round) -> Vec<Effect> {
        let requests = self.request_ids();
        let Some(operation) = &mut self.running else {
            return Vec::new();
        };
        let describe = match operation.setup.describe(Side::A) {
            Ok(describe) => describe,
            Err(refusal) => return self.fail(&refusal.to_string()),
        };
        operation.rounds = Rounds::Confirm {
            first: Box::new(first),
            confirm: Round::new(requests, [true, false]),
        };
        self.dirty = true;
        vec![Effect::Read(vec![(requests[0], describe)])]
    }

    /// Whether the alignment of `setup` applies to its side A, read as `a`.
    /// An assumed offset is an assumption about the samples of one
    /// reference. It stays only when the accepted pair had this reference:
    /// the same path, layout and digest.
    fn offset_applies(&self, setup: &ComparisonSetup, a: &SideFacts) -> bool {
        let (AlignmentBasis::AssumedOffset { .. }, Reference::External(reference)) =
            (setup.basis, &setup.a)
        else {
            return true;
        };
        self.expected.as_ref().is_some_and(|accepted| {
            a.digest.is_some()
                && accepted.a.digest == a.digest
                && matches!(&accepted.a.input, DescribeInput::Reference { reference: old }
                    if old.path == reference.path && old.format == reference.format)
        })
    }

    fn accept(
        &mut self,
        mut setup: ComparisonSetup,
        codec_revision: String,
        a: SideFacts,
        b: SideFacts,
    ) -> Vec<Effect> {
        let job_notice = drop_unchecked_jobs(&mut setup, &a, &b);
        let offset_notice = (!self.offset_applies(&setup, &a)).then(|| {
            setup.basis = AlignmentBasis::Timestamps;
            "The reference is not the reference of the assumed offset. Studio aligns the \
             sides by their timestamps. Set the offset again if it applies."
                .to_owned()
        });
        let session = match ComparisonSession::resolve(setup, codec_revision, a, b) {
            Ok(session) => session,
            Err(refusal) => return self.fail(&refusal.to_string()),
        };
        let Some(operation) = self.running.take() else {
            return Vec::new();
        };
        let finished_op = self.running_operation.take();
        self.retire_drop_notice(finished_op);
        let identity = session.identity();
        self.notice = job_notice;
        self.notice_is_check = false;
        if !operation.kind.automatic() {
            self.outcome = None;
        }
        if operation.kind == OperationKind::Import {
            self.set_reference_draft(None);
        }
        // A requested change has a new identity. A dropped job already says what changed.
        if operation.kind == OperationKind::Restore
            && self.expected.is_some()
            && self.expected != identity
            && self.notice.is_none()
        {
            self.notice = Some(
                "A file or the codec changed after Studio saved this comparison. \
                 Earlier results for it do not apply."
                    .into(),
            );
        }
        if let Some(offset_notice) = offset_notice {
            self.notice = Some(match self.notice.take() {
                Some(notice) => format!("{notice} {offset_notice}"),
                None => offset_notice,
            });
        }
        // The read verified the files that it read. A report during the read
        // stays: the record clears only reports before its first read.
        let reads = Operation::first_reads(operation.kind);
        let read_a = reads[0] || operation.running().confirms();
        let [file_a, file_b] = session.files();
        let inputs = identity.as_ref().map_or_else(Vec::new, |identity| {
            [
                (read_a, &identity.a, file_a),
                (reads[1], &identity.b, file_b),
            ]
            .into_iter()
            .filter(|(read, ..)| *read)
            .map(|(_, input, file)| (input.clone(), file))
            .collect()
        });
        self.expected = identity;
        self.pair = Some(Pair::Ready(Box::new(session)));
        // Only the picks that this read used are done. A side B that waits
        // for a side A stays, for example through the read of a restore.
        if self.picked.0.as_ref() == Some(&operation.setup.a) {
            self.picked.0 = None;
        }
        if self.picked.1.as_ref() == Some(&operation.setup.b) {
            self.picked.1 = None;
        }
        self.dirty = true;
        vec![
            Effect::Stop,
            Effect::Verified {
                inputs,
                since: operation.since,
            },
        ]
    }

    /// Ends the check of the accepted session once both sides are read again.
    fn checked(&mut self) -> Vec<Effect> {
        let Some(operation) = self.running.take() else {
            return Vec::new();
        };
        let finished_op = self.running_operation.take();
        self.retire_drop_notice(finished_op);
        let Some(Pair::Ready(session)) = self.pair.take() else {
            return Vec::new();
        };
        let running = operation.running();
        let round = operation.rounds.current();
        let changed: Vec<Side> = [(Side::A, &session.a), (Side::B, &session.b)]
            .into_iter()
            .zip(&round.facts)
            .filter(|((_, then), now)| now.as_ref() != Some(*then))
            .map(|((side, _), _)| side)
            .collect();
        self.dirty = true;
        if changed.is_empty() && round.codec_revision.as_ref() == Some(&session.codec_revision) {
            let [file_a, file_b] = session.files();
            let inputs = session.identity().map_or_else(Vec::new, |identity| {
                vec![(identity.a, file_a), (identity.b, file_b)]
            });
            self.pair = Some(Pair::Ready(session));
            self.notice = Some("Studio read both files again. They did not change.".into());
            self.notice_is_check = true;
            return vec![
                Effect::Stop,
                Effect::Verified {
                    inputs,
                    since: operation.since,
                },
            ];
        }
        let what = if changed.is_empty() {
            running.codec_changed()
        } else {
            let sides: Vec<String> = changed.iter().map(|side| format!("side {side}")).collect();
            format!(
                "The file of {} changed after Studio read it.",
                sides.join(" and ")
            )
        };
        // A second read of another file is no change of the first.
        let files: Vec<Found> = changed
            .iter()
            .filter_map(|side| {
                let input = session.setup.describe(*side).ok()?;
                let at = usize::from(*side == Side::B);
                Some(Found {
                    asked: input.path().clone(),
                    file: round.facts[at].as_ref().and_then(|now| now.file.clone()),
                    expected: session.facts(*side).file.clone(),
                })
            })
            .collect();
        self.clear_notice();
        self.pair = Some(Pair::Failed {
            setup: session.setup,
            message: format!(
                "{what} The comparison and its measurement do not apply. \
                 Compare again to read the files again."
            ),
        });
        if files.is_empty() {
            vec![Effect::Stop]
        } else {
            vec![
                Effect::Stop,
                Effect::Changed {
                    files,
                    since: operation.since,
                },
            ]
        }
    }

    /// The record of changed files has a report about a file of the pair
    /// after the check. The notice that the files did not change goes.
    pub(crate) fn file_changed_after_check(&mut self) {
        if std::mem::take(&mut self.notice_is_check) {
            self.clear_notice();
            self.dirty = true;
        }
    }

    /// The record of changed files has a report about a file of the pair
    /// that came during the check. The check does not say that the files
    /// did not change.
    pub(crate) fn changed_during_check(&mut self) {
        if !std::mem::take(&mut self.notice_is_check) {
            return;
        }
        self.clear_notice();
        if let Some(Pair::Ready(session)) = &self.pair {
            let running = Running {
                kind: OperationKind::Check,
                setup: &session.setup,
            };
            self.outcome = Some(running.file_changed());
        }
        self.dirty = true;
    }
}

fn published(setup: &ComparisonSetup, side: Side, facts: &SideFacts) -> bool {
    let stream = match (side, &setup.a) {
        (Side::A, Reference::Stream(stream)) => stream,
        (Side::A, _) => return false,
        (Side::B, _) => &setup.b,
    };
    stream
        .encode
        .as_ref()
        .is_some_and(|job| job.file.is_some() && job.published(stream.selection, facts))
}

/// The app attached the job of a picked file by its path. A file that the
/// job did not publish, or that Studio cannot check against the job, is an
/// independent stream and keeps no settings. Returns what to say about it.
fn drop_unchecked_jobs(
    setup: &mut ComparisonSetup,
    a: &SideFacts,
    b: &SideFacts,
) -> Option<String> {
    if matches!(setup.a, Reference::EncodeSource) {
        return None;
    }
    let a_stream = match &mut setup.a {
        Reference::Stream(input) => Some((Side::A, input, a)),
        _ => None,
    };
    let mut changed = Vec::new();
    let mut older = Vec::new();
    for (side, input, facts) in a_stream.into_iter().chain([(Side::B, &mut setup.b, b)]) {
        match input.encode.as_deref() {
            Some(job) if !job.checkable(input.selection) => older.push(side),
            Some(job) if !job.published(input.selection, facts) => changed.push(side),
            _ => continue,
        }
        input.encode = None;
    }
    let sides = |sides: &[Side]| {
        sides
            .iter()
            .map(|side| format!("side {side}"))
            .collect::<Vec<_>>()
            .join(" and ")
    };
    let mut notice = Vec::new();
    if !changed.is_empty() {
        notice.push(format!(
            "The file of {} is not the file that its encode job published. \
             Studio does not use the settings of that job.",
            sides(&changed)
        ));
    }
    if !older.is_empty() {
        notice.push(format!(
            "Studio cannot check the file of an older encode job at another operating \
             point. Studio does not use the settings of the job of {}.",
            sides(&older)
        ));
    }
    if setup.basis == AlignmentBasis::Provenance && setup.common_source().is_none() {
        setup.basis = AlignmentBasis::Timestamps;
    }
    (!notice.is_empty()).then(|| notice.join(" "))
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod drop_tests {
    use super::*;
    use crate::compare::tests::Reply;

    fn stream(name: &str) -> StreamInput {
        StreamInput {
            path: WirePath::Utf8(format!("/media/{name}")),
            selection: LayerDecodeSelection::Default,
            encode: None,
        }
    }

    fn describe_event(len: u64, outputs: u64) -> Event {
        use studio_domain::analysis::SourceDigest;
        use studio_domain::compare::{Clock, SampleDomain};
        use studio_domain::job::{ChromaLayout, Rational, SourceFingerprint};

        Event::CompareDescribed {
            codec_revision: "658ace72".into(),
            facts: Box::new(SideFacts {
                file: None,
                y4m_header_proof: None,
                fingerprint: SourceFingerprint {
                    len,
                    modified: Some((1_800_000_000, 0)),
                },
                digest: Some(SourceDigest {
                    sha256: "aa".repeat(32),
                    bytes: len,
                }),
                outputs: Some(outputs),
                domain: Some(SampleDomain {
                    width: 64,
                    height: 48,
                    bit_depth: 8,
                    chroma: ChromaLayout::Yuv420,
                    primaries: None,
                    transfer: None,
                    matrix: None,
                    full_range: None,
                    chroma_position: None,
                    film_grain: false,
                }),
                clock: Clock::constant(Rational { num: 25, den: 1 }),
                operating_points: Vec::new(),
            }),
        }
    }

    #[test]
    fn set_notice_keeps_drop_notice_separate_from_accepted_pair_and_check_notices() {
        let mut compare = Compare::default();
        assert_eq!(compare.drop_notice(), None);
        assert_eq!(compare.notice(), None);
        assert!(!compare.notice_is_problem());

        // Simulate an accepted-pair problem notice alongside a drop notice.
        compare.notice = Some("The file of side B is not the file.".into());
        compare.notice_is_check = false;

        compare.set_notice("Informational guidance.", false);
        assert!(compare.take_dirty());
        assert_eq!(
            compare.drop_notice(),
            Some(("Informational guidance.", false))
        );
        assert_eq!(
            compare.notice(),
            Some("The file of side B is not the file.")
        );
        assert!(compare.notice_is_problem());

        compare.set_notice("Problem guidance.", true);
        assert!(compare.take_dirty());
        assert_eq!(compare.drop_notice(), Some(("Problem guidance.", true)));
        assert_eq!(
            compare.notice(),
            Some("The file of side B is not the file.")
        );

        compare.clear_drop_notice();
        assert!(compare.take_dirty());
        assert_eq!(compare.drop_notice(), None);
        assert_eq!(
            compare.notice(),
            Some("The file of side B is not the file.")
        );
        assert!(compare.notice_is_problem());
    }

    #[test]
    fn drop_busy_and_target_helpers_reflect_check_draft_and_pending_b() {
        let mut compare = Compare::default();
        assert!(!compare.busy());
        assert!(!compare.drop_busy());
        assert!(!compare.setup_locked());
        assert!(compare.drop_targets_side_a());
        assert_eq!(compare.reference_draft_seq(), 0);

        // Opening a reference draft keeps Empty((true, true)) targeting Side B
        // and increments reference_draft_seq.
        compare.set_reference_draft(Some(WirePath::Utf8("/media/ref.y4m".into())));
        assert_eq!(compare.reference_draft_seq(), 1);
        assert!(!compare.drop_targets_side_a());

        compare.set_reference_draft(Some(WirePath::Utf8("/media/ref2.y4m".into())));
        assert_eq!(compare.reference_draft_seq(), 2);

        compare.set_reference_draft(None);
        assert_eq!(compare.reference_draft_seq(), 2);
        assert!(compare.drop_targets_side_a());

        compare.pick(Side::A, stream("a.ivf"));
        assert!(!compare.drop_targets_side_a());
        assert!(!compare.drop_busy());

        compare.pick(Side::B, stream("b.ivf"));
        assert!(compare.busy());
        assert!(compare.drop_busy());
        assert!(compare.setup_locked());

        // Check leaves manual picker unlocked, but drop_busy() declines drops.
        let running_check = tests::running(OperationKind::Check);
        assert!(!running_check.setup_locked());
        assert!(!running_check.busy());
        assert!(running_check.drop_busy());
        assert!(running_check.accepted_has_encode_source());

        // Staging pending_b on EncodeSource targets Side A for the next drop.
        let mut encode_check = tests::running(OperationKind::Check);
        let _ = encode_check.stop(StopCause::User);
        assert!(!encode_check.drop_busy());
        assert!(!encode_check.drop_targets_side_a());
        assert_eq!(encode_check.pick(Side::B, stream("staged.ivf")), []);
        assert!(encode_check.pending_b().is_some());
        assert!(encode_check.drop_targets_side_a());
    }

    #[test]
    fn busy_drop_notice_retires_when_blocking_pass_ends_or_errors() {
        // 1. Retires when Check finishes cleanly.
        let mut compare = tests::running(OperationKind::Check);
        compare.set_busy_drop_notice("Stop the active compare pass before dropping a new file.");
        assert!(compare.drop_notice().is_some());
        let Some(op) = compare.running.as_ref() else {
            unreachable!();
        };
        let reqs = op.rounds.current().requests;
        compare.reply(reqs[0], describe_event(9_000, 5));
        compare.reply(reqs[1], describe_event(700, 5));
        assert!(!compare.drop_busy());
        assert_eq!(compare.drop_notice(), None);

        // 2. Retires on engine error.
        let mut compare = tests::running(OperationKind::ReplaceB);
        compare.set_busy_drop_notice("Stop the active compare pass before dropping a new file.");
        assert!(compare.drop_notice().is_some());
        let _ = compare.stop(StopCause::Engine("worker exited"));
        assert!(!compare.drop_busy());
        assert_eq!(compare.drop_notice(), None);
    }
}
