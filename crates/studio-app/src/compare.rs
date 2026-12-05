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
//! Compare with Source on the pair that Compare shows reads both files
//! again ([`Compare::pair_encode`]). The pair stays shown while they are
//! read. When the facts are equal, nothing of the pair changes. When a file
//! changed, the pair fails and says which side changed. A stop of the
//! check keeps the pair as it was read and says that it was not checked.

use serde::{Deserialize, Serialize};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, DescribeInput, EvidenceIdentity,
    ExternalReference, PairingRefusal, Position, Reference, ReferenceFormat, Side, SideFacts,
    StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::Event;

pub mod pictures;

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
    /// Close the reference setup without changing the pair.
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
    /// Close the comparison, or stop its read.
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
    /// A check read both files of the shown session again and found the
    /// facts it was made from. Evidence of its identity applies again.
    Checked,
}

/// The sides still being read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reading {
    setup: ComparisonSetup,
    /// The request of each side, A then B.
    requests: [u64; 2],
    facts: [Option<SideFacts>; 2],
    /// The bytes read of each stream and its size, as the engine last sent them.
    progress: [Option<(u64, u64)>; 2],
    codec_revision: Option<String>,
    /// Facts the final read of the reference must match.
    reference_before_check: Option<SideFacts>,
    /// The stream whose operating point changed.
    again: Option<Side>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pair {
    /// Restored from the journal and not read in this session.
    Saved(ComparisonSetup),
    Reading(Box<Reading>),
    Ready(Box<ComparisonSession>),
    /// The session stays shown while both files are read again.
    Checking {
        session: Box<ComparisonSession>,
        reading: Box<Reading>,
    },
    Failed {
        setup: ComparisonSetup,
        message: String,
    },
}

impl Pair {
    fn setup(&self) -> &ComparisonSetup {
        match self {
            Self::Saved(setup) | Self::Failed { setup, .. } => setup,
            Self::Reading(reading) => &reading.setup,
            Self::Ready(session) | Self::Checking { session, .. } => &session.setup,
        }
    }

    fn setup_mut(&mut self) -> &mut ComparisonSetup {
        match self {
            Self::Saved(setup) | Self::Failed { setup, .. } => setup,
            Self::Reading(reading) => &mut reading.setup,
            // The check compares the facts only. The policy is the session's.
            Self::Ready(session) | Self::Checking { session, .. } => &mut session.setup,
        }
    }

    fn reading_mut(&mut self) -> Option<&mut Reading> {
        match self {
            Self::Reading(reading) | Self::Checking { reading, .. } => Some(reading),
            _ => None,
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

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Change {
    Import,
    ReplaceB,
    OperatingPoint,
}

impl Change {
    /// Only an explicit file pick can replace the accepted bytes on that side.
    fn refusal(
        self,
        side: Side,
        facts: &SideFacts,
        revision: &str,
        accepted: &EvidenceIdentity,
    ) -> Option<&'static str> {
        match (self, side) {
            (Self::OperatingPoint, _) if revision != accepted.codec_revision => {
                Some("The codec revision changed. Import the reference again.")
            }
            (Self::Import | Self::OperatingPoint, Side::B)
                if facts.digest.is_none() || facts.digest != accepted.b.digest =>
            {
                Some(
                    "Side B does not match its accepted digest. Choose the file for side B again. \
                     If side A also does not open, close the comparison and choose both files again.",
                )
            }
            (Self::ReplaceB, Side::A) if facts.digest != accepted.a.digest => {
                Some("Side A changed. Import the reference again.")
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
struct PendingChange {
    kind: Change,
    /// Keep the prior state, including a failed restore, until the new read succeeds.
    previous: Option<Pair>,
}

/// The Compare workspace's model.
#[derive(Debug, Default)]
pub struct Compare {
    /// Files picked while the pair is incomplete, A then B.
    picked: (Option<Reference>, Option<StreamInput>),
    reference_path: Option<WirePath>,
    reference_error: Option<String>,
    pair: Option<Pair>,
    /// The verified session stays visible until Studio accepts the change.
    pending_change: Option<PendingChange>,
    /// The identity of the facts the journal recorded.
    expected: Option<EvidenceIdentity>,
    notice: Option<String>,
    /// The notice reports a check of the files. It is not a problem.
    notice_is_check: bool,
    /// The picture views found a changed file while the check ran. The
    /// check may have read the files before the change.
    changed_during_check: bool,
    next_request: u64,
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
            dirty: true,
            ..Self::restored(saved)
        };
        vec![Effect::Stop]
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

    /// What the workspace shows.
    #[must_use]
    pub fn status(&self) -> Status<'_> {
        let previous = self
            .pending_change
            .as_ref()
            .and_then(|change| change.previous.as_ref());
        match previous.or(self.pair.as_ref()) {
            None => Status::Empty((self.picked.0.as_ref(), self.picked.1.as_ref())),
            Some(Pair::Saved(setup)) => Status::Reading(setup),
            Some(Pair::Reading(reading)) => Status::Reading(&reading.setup),
            Some(Pair::Ready(session) | Pair::Checking { session, .. }) => Status::Ready(session),
            Some(Pair::Failed { setup, message }) => Status::Failed { setup, message },
        }
    }

    /// The inputs that a pending change reads. [`Self::status`] shows the
    /// accepted pair until the change succeeds.
    #[must_use]
    pub fn changing_setup(&self) -> Option<&ComparisonSetup> {
        self.pending_change.as_ref()?;
        self.pair.as_ref().map(Pair::setup)
    }

    /// A message about the pair that is not a failure.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Whether the notice is a problem. The progress and the result of a
    /// check that found no change are not.
    #[must_use]
    pub const fn notice_is_problem(&self) -> bool {
        self.notice.is_some() && !self.notice_is_check
    }

    /// Whether the model changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// Whether an inspect process must run.
    pub(crate) const fn reading(&self) -> bool {
        matches!(self.pair, Some(Pair::Reading(_) | Pair::Checking { .. }))
    }

    /// The progress of the side that the engine reads now. The engine reads
    /// the sides one after the other. A source is probed and sends none.
    #[must_use]
    pub fn progress(&self) -> Option<ReadProgress> {
        let Some(Pair::Reading(reading) | Pair::Checking { reading, .. }) = &self.pair else {
            return None;
        };
        [Side::A, Side::B]
            .into_iter()
            .zip(reading.facts.iter().zip(reading.progress))
            .find_map(|(side, (facts, progress))| match (facts, progress) {
                (None, Some((read, total))) => Some(ReadProgress { side, read, total }),
                _ => None,
            })
    }

    /// The stream whose operating point Studio is changing.
    #[must_use]
    pub fn reading_again(&self) -> Option<Side> {
        match &self.pair {
            Some(Pair::Reading(reading)) => reading.again,
            _ => None,
        }
    }

    /// Whether both files of the shown pair are read again.
    #[must_use]
    pub const fn checking(&self) -> bool {
        matches!(self.pair, Some(Pair::Checking { .. }))
    }

    /// Pairs a completed encode with the source its job recorded. When the
    /// pair is already this one and read, both files are read again to
    /// check them: the pair keeps its policy, its operating point and its
    /// position unless a file changed. A pair that failed is read again at
    /// the stream default. A pair that is read now stays as it is.
    pub(crate) fn pair_encode(&mut self, result: StreamInput) -> Vec<Effect> {
        let current = self.pair.as_ref().filter(|pair| {
            pair.setup().a == Reference::EncodeSource && pair.setup().b.same_stream(&result)
        });
        match current {
            Some(Pair::Ready(_)) => self.check(),
            Some(Pair::Saved(_) | Pair::Reading(_) | Pair::Checking { .. }) => Vec::new(),
            Some(Pair::Failed { .. }) | None => {
                self.start(ComparisonSetup::new(Reference::EncodeSource, result))
            }
        }
    }

    /// Reads both files of the shown session again. The session stays shown.
    fn check(&mut self) -> Vec<Effect> {
        let Some(Pair::Ready(session)) = self.pair.take() else {
            return Vec::new();
        };
        self.dirty = true;
        let inputs = session
            .setup
            .describe(Side::A)
            .and_then(|a| Ok((a, session.setup.describe(Side::B)?)));
        let Ok((a, b)) = inputs else {
            // A session was made from these inputs, so this does not happen.
            self.pair = Some(Pair::Ready(session));
            return Vec::new();
        };
        let requests = self.request_ids();
        self.notice =
            Some("Studio reads both files again to check that they did not change.".into());
        self.notice_is_check = true;
        self.changed_during_check = false;
        self.pair = Some(Pair::Checking {
            reading: Box::new(Reading {
                setup: session.setup.clone(),
                requests,
                facts: [None, None],
                progress: [None, None],
                codec_revision: None,
                reference_before_check: None,
                again: None,
            }),
            session,
        });
        vec![Effect::Read(vec![(requests[0], a), (requests[1], b)])]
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
        self.reference_path = path;
        self.reference_error = None;
        self.dirty = true;
    }

    /// Whether Studio reads the inputs of a new reference import or of a
    /// new side B for an accepted reference.
    #[must_use]
    pub fn importing_reference(&self) -> bool {
        matches!(self.change(), Some(Change::Import | Change::ReplaceB))
    }

    /// Whether Studio reads a new side B and keeps the accepted reference.
    #[must_use]
    pub fn replacing_b(&self) -> bool {
        self.change() == Some(Change::ReplaceB)
    }

    /// Whether the user submitted the reference before choosing side B.
    pub(crate) fn waiting_for_b(&self) -> bool {
        matches!(self.picked, (Some(Reference::External(_)), None))
    }

    /// Whether Studio reads a new operating point for an accepted reference pair.
    #[must_use]
    pub fn selecting_reference_point(&self) -> bool {
        self.change() == Some(Change::OperatingPoint)
    }

    fn change(&self) -> Option<Change> {
        self.pending_change.as_ref().map(|pending| pending.kind)
    }

    fn begin_change(&mut self, kind: Change) {
        let previous = match self.pair.take() {
            Some(Pair::Checking { session, .. }) => Some(Pair::Ready(session)),
            // The change lets the restore's worker go. A failed change reads the restore again.
            Some(Pair::Reading(reading)) if self.expected.is_some() => {
                Some(Pair::Saved(reading.setup))
            }
            stable @ Some(Pair::Ready(_) | Pair::Failed { .. } | Pair::Saved(_)) => stable,
            _ => None,
        };
        if previous.is_none() {
            self.expected = None;
        }
        self.pending_change = Some(PendingChange { kind, previous });
        self.changed_during_check = false;
    }

    pub(crate) fn cancel_reference(&mut self) -> Vec<Effect> {
        // The B read is not the import of the open draft. The draft stays for its own Import.
        if self.replacing_b() {
            return self.stop_check();
        }
        let effects = if self.importing_reference() {
            let effects = self.stop_check();
            // The form closes. Keep its stop message in the workspace.
            if let Some(message) = self.reference_error.take() {
                self.notice = Some(message);
                self.notice_is_check = false;
            }
            effects
        } else {
            Vec::new()
        };
        self.set_reference_draft(None);
        effects
    }

    pub(crate) fn import_reference(
        &mut self,
        raw: bool,
        grain: GrainPolicy,
        layout: &str,
    ) -> Vec<Effect> {
        let Some(path) = self
            .reference_path
            .clone()
            .filter(|_| !self.importing_reference() && !self.selecting_reference_point())
        else {
            return Vec::new();
        };
        let format = if raw {
            const MAX_LAYOUT_BYTES: usize = 8192;
            let parsed = if layout.len() > MAX_LAYOUT_BYTES {
                Err("The layout exceeds 8192 bytes.".to_owned())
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
        let Some(b) = self
            .pair
            .as_ref()
            .map(|pair| pair.setup().b.clone())
            .or_else(|| self.picked.1.take())
        else {
            self.picked.0 = Some(reference);
            self.reference_error = None;
            self.dirty = true;
            return Vec::new();
        };
        self.start_import(reference, b)
    }

    fn start_import(&mut self, reference: Reference, b: StreamInput) -> Vec<Effect> {
        if self.checking() {
            self.notice =
                Some("Studio stopped the recheck of the files to import the reference.".into());
            self.notice_is_check = false;
        }
        let mut setup = ComparisonSetup::new(reference, b);
        if let Some(previous) = self.pair.as_ref().map(Pair::setup) {
            setup.grain = previous.grain;
            if let (Reference::External(previous_reference), Reference::External(new_reference)) =
                (&previous.a, &setup.a)
                && previous_reference.path == new_reference.path
            {
                setup.basis = previous.basis;
            }
        } else {
            self.notice = None;
            self.notice_is_check = false;
        }
        self.reference_error = None;
        self.picked = (None, None);
        self.begin_change(Change::Import);
        self.read(setup)
    }

    /// Sets the stream of `side`. The pair is read once both sides are set.
    pub(crate) fn pick(&mut self, side: Side, input: StreamInput) -> Vec<Effect> {
        if self.importing_reference() || self.selecting_reference_point() {
            return Vec::new();
        }
        match side {
            Side::A => self.pick_reference(Reference::Stream(input)),
            Side::B => {
                if self.pair.is_none() && self.reference_path.is_some() {
                    if let Some(a) = self.picked.0.take() {
                        return if matches!(a, Reference::External(_)) {
                            self.start_import(a, input)
                        } else {
                            self.read(ComparisonSetup::new(a, input))
                        };
                    }
                    self.picked.1 = Some(input);
                    self.dirty = true;
                    return Vec::new();
                }
                if let Some(previous) = &self.pair
                    && matches!(previous.setup().a, Reference::External(_))
                {
                    let setup = ComparisonSetup::new(previous.setup().a.clone(), input);
                    // An open reference draft stays for its own Import. Its error was about the old B.
                    self.reference_error = None;
                    self.begin_change(Change::ReplaceB);
                    return self.read(setup);
                }
                let a = self
                    .pair
                    .as_ref()
                    .map(|pair| &pair.setup().a)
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

    fn pick_reference(&mut self, a: Reference) -> Vec<Effect> {
        let b = self
            .pair
            .as_ref()
            .map(|pair| pair.setup().b.clone())
            .or_else(|| self.picked.1.take());
        self.set_picks(Some(a), b)
    }

    fn set_picks(&mut self, a: Option<Reference>, b: Option<StreamInput>) -> Vec<Effect> {
        self.set_reference_draft(None);
        match (a, b) {
            (Some(a), Some(b)) => self.start(ComparisonSetup::new(a, b)),
            (a, b) => {
                self.picked = (a, b);
                self.pair = None;
                self.expected = None;
                self.notice = None;
                self.notice_is_check = false;
                vec![Effect::Stop]
            }
        }
    }

    fn start(&mut self, setup: ComparisonSetup) -> Vec<Effect> {
        self.dirty = true;
        self.picked = (None, None);
        self.pending_change = None;
        self.set_reference_draft(None);
        self.notice = None;
        self.notice_is_check = false;
        self.expected = None;
        self.read(setup)
    }

    /// Reads a restored pair, once Compare is shown.
    pub(crate) fn read_saved(&mut self) -> Vec<Effect> {
        match self.pair.take() {
            Some(Pair::Saved(setup)) => self.read(setup),
            pair => {
                self.pair = pair;
                Vec::new()
            }
        }
    }

    fn request_ids(&mut self) -> [u64; 2] {
        let requests = [self.next_request + 1, self.next_request + 2];
        self.next_request += 2;
        requests
    }

    fn read(&mut self, setup: ComparisonSetup) -> Vec<Effect> {
        self.dirty = true;
        let inputs = setup
            .describe(Side::A)
            .and_then(|a| Ok((a, setup.describe(Side::B)?)));
        match inputs {
            Ok((a, b)) => {
                let requests = self.request_ids();
                self.pair = Some(Pair::Reading(Box::new(Reading {
                    setup,
                    requests,
                    facts: [None, None],
                    progress: [None, None],
                    codec_revision: None,
                    reference_before_check: None,
                    again: None,
                })));
                vec![Effect::Read(vec![(requests[0], a), (requests[1], b)])]
            }
            Err(refusal) => self.reject_read(Some(setup), refusal.to_string()),
        }
    }

    /// Decodes the stream of `side` at another operating point. Studio also
    /// verifies the reference again if side A is an external file. The
    /// evidence identity contains the selection, so results of the old
    /// selection do not apply to the new session. Only a read pair can
    /// change, because its facts name the operating points of the stream.
    pub(crate) fn select(&mut self, side: Side, selection: LayerDecodeSelection) -> Vec<Effect> {
        let Some(Pair::Ready(session)) = &self.pair else {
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
        let Ok(describe) = setup.describe(side) else {
            return Vec::new();
        };
        let at = usize::from(side == Side::B);
        let mut facts = [Some(session.a.clone()), Some(session.b.clone())];
        facts[at] = None;
        // Two ids, as for any read. The side that is not read again sends none.
        let codec_revision = Some(session.codec_revision.clone());
        let requests = self.request_ids();
        let reading = Reading {
            setup,
            requests,
            facts,
            progress: [None, None],
            codec_revision,
            reference_before_check: None,
            again: Some(side),
        };
        if matches!(reading.setup.a, Reference::External(_)) {
            self.begin_change(Change::OperatingPoint);
        } else {
            self.expected = None;
        }
        self.pair = Some(Pair::Reading(Box::new(reading)));
        self.notice = None;
        self.notice_is_check = false;
        self.dirty = true;
        vec![Effect::Read(vec![(requests[at], describe)])]
    }

    /// Changes the alignment policy of the pair.
    pub(crate) fn set_basis(&mut self, basis: AlignmentBasis) {
        if let Some(pair) = &mut self.pair {
            pair.setup_mut().basis = basis;
            self.dirty = true;
        }
    }

    /// Changes the film grain policy of the pair.
    pub(crate) fn set_grain(&mut self, grain: GrainPolicy) {
        if let Some(pair) = &mut self.pair {
            pair.setup_mut().grain = grain;
            self.dirty = true;
        }
    }

    /// Forgets the pair and the picked files.
    pub(crate) fn close(&mut self) -> Vec<Effect> {
        *self = Self {
            next_request: self.next_request,
            dirty: true,
            ..Self::default()
        };
        vec![Effect::Stop]
    }

    fn fail(&mut self, message: String) -> Vec<Effect> {
        let setup = self.pair.take().map(|pair| {
            if matches!(pair, Pair::Checking { .. }) {
                // The failure replaces the progress of the check.
                self.notice = None;
                self.notice_is_check = false;
            }
            pair.setup().clone()
        });
        self.reject_read(setup, message)
    }

    fn reject_read(&mut self, setup: Option<ComparisonSetup>, message: String) -> Vec<Effect> {
        if let Some(change) = self.pending_change.take() {
            if change.kind == Change::Import {
                if change.previous.is_none() {
                    self.picked = (None, setup.map(|setup| setup.b));
                }
                self.reference_error = Some(message);
            } else {
                self.notice = Some(message);
                self.notice_is_check = false;
            }
            self.pair = change.previous;
        } else if let Some(setup) = setup {
            self.pair = Some(Pair::Failed { setup, message });
        }
        self.dirty = true;
        vec![Effect::Stop]
    }

    /// The picture views found that a file changed after Studio read it.
    pub(crate) fn change_found(&mut self) {
        self.changed_during_check |= self.checking() || self.pending_change.is_some();
    }

    /// Stops a check, a reference import, a side-B replacement or the
    /// operating-point read of a verified pair.
    pub(crate) fn stop_check(&mut self) -> Vec<Effect> {
        if self.replacing_b() {
            return self.fail("You stopped the read of the new side B.".into());
        }
        if self.importing_reference() {
            return self.fail("You stopped the reference import.".into());
        }
        if self.selecting_reference_point() {
            return self.fail("You stopped the read of the selected operating point.".into());
        }
        if self.unchecked("You stopped the check.") {
            vec![Effect::Stop]
        } else {
            Vec::new()
        }
    }

    /// Ends a check without its result. Returns whether a check ran.
    fn unchecked(&mut self, why: &str) -> bool {
        let Some(Pair::Checking { session, .. }) = self
            .pair
            .take_if(|pair| matches!(pair, Pair::Checking { .. }))
        else {
            return false;
        };
        self.pair = Some(Pair::Ready(session));
        self.notice = Some(format!("Studio did not check the files again. {why}"));
        self.notice_is_check = false;
        self.dirty = true;
        true
    }

    /// The inspect process could not start or ended while it read.
    pub(crate) fn interrupted(&mut self, detail: &str) -> Vec<Effect> {
        if self.replacing_b() {
            return self.fail(format!(
                "The engine stopped before it read the new side B. {detail}"
            ));
        }
        if self.importing_reference() {
            return self.fail(format!(
                "The engine stopped during the reference import. {detail}"
            ));
        }
        if self.selecting_reference_point() {
            return self.fail(format!(
                "The engine stopped before it read the selected operating point. {detail}"
            ));
        }
        if self.unchecked(&format!("The engine stopped. {detail}")) {
            Vec::new()
        } else if self.reading() {
            self.fail(format!(
                "The engine stopped before it read both files. {detail}"
            ))
        } else {
            Vec::new()
        }
    }

    /// One answer from the inspect process. An answer to a request of an
    /// older pair changes nothing.
    pub(crate) fn event(&mut self, request: u64, event: Event) -> Vec<Effect> {
        let Some(reading) = self.pair.as_mut().and_then(Pair::reading_mut) else {
            return Vec::new();
        };
        let Some(at) = reading.requests.iter().position(|id| *id == request) else {
            return Vec::new();
        };
        let side = [Side::A, Side::B][at];
        match event {
            Event::CompareDescribed {
                codec_revision,
                facts,
            } => {
                if let Some(change) = &self.pending_change {
                    if self.changed_during_check {
                        return self
                            .fail("A file changed during the read. Select it again.".into());
                    }
                    if let Some(accepted) = &self.expected
                        && let Some(reason) =
                            change.kind.refusal(side, &facts, &codec_revision, accepted)
                    {
                        return self.fail(reason.into());
                    }
                }
                if reading.reference_before_check.is_some()
                    && reading.codec_revision.as_ref() != Some(&codec_revision)
                {
                    return self.fail(
                        "The codec revision changed during import. Start the import again.".into(),
                    );
                }
                reading.facts[at] = Some(*facts);
                reading.codec_revision = Some(codec_revision);
                self.dirty = true;
                self.resolve()
            }
            Event::CompareProgress { read, total } => {
                reading.progress[at] = Some((read, total));
                self.dirty = true;
                Vec::new()
            }
            Event::CompareFailed { code, message } => {
                let source = matches!(reading.setup.a, Reference::EncodeSource) && side == Side::A;
                self.fail(if source && code == AnalysisFailure::SourceChanged {
                    PairingRefusal::SourceChanged.to_string()
                } else {
                    format!("Studio cannot read side {side}. {message}")
                })
            }
            Event::Error { message, .. } => {
                self.fail(format!("The engine refused the request. {message}"))
            }
            _ => Vec::new(),
        }
    }

    /// Confirm A against its earlier read after B has been described. Each side describes
    /// observed bytes. Separate file reads cannot establish an atomic snapshot of two paths.
    /// A change reported before acceptance invalidates the pending read.
    fn confirm_reference(&mut self, mut reading: Box<Reading>) -> Vec<Effect> {
        let describe = match reading.setup.describe(Side::A) {
            Ok(describe) => describe,
            Err(refusal) => return self.reject_read(Some(reading.setup), refusal.to_string()),
        };
        reading.reference_before_check = reading.facts[0].take();
        reading.requests = self.request_ids();
        reading.progress = [None, None];
        let request = reading.requests[0];
        self.pair = Some(Pair::Reading(reading));
        vec![Effect::Read(vec![(request, describe)])]
    }

    /// Makes the session once both sides are read.
    fn resolve(&mut self) -> Vec<Effect> {
        let reading = match self.pair.take() {
            Some(Pair::Reading(reading)) => reading,
            Some(Pair::Checking { session, reading }) => return self.checked(session, reading),
            pair => {
                self.pair = pair;
                return Vec::new();
            }
        };
        if self.pending_change.is_some()
            && reading.reference_before_check.is_none()
            && matches!(reading.facts, [Some(_), Some(_)])
        {
            return self.confirm_reference(reading);
        }
        let Reading {
            setup,
            facts: [Some(a), Some(b)],
            codec_revision: Some(codec_revision),
            reference_before_check,
            ..
        } = *reading
        else {
            self.pair = Some(Pair::Reading(reading));
            return Vec::new();
        };
        if reference_before_check.is_some_and(|previous| previous != a) {
            let message = if self.change() == Some(Change::Import) {
                "The reference changed during import. Select it again."
            } else {
                "Side A changed. Import the reference again."
            };
            return self.reject_read(Some(setup), message.into());
        }
        self.accept_read(setup, codec_revision, a, b)
    }

    fn accept_read(
        &mut self,
        mut setup: ComparisonSetup,
        codec_revision: String,
        a: SideFacts,
        b: SideFacts,
    ) -> Vec<Effect> {
        let changing = self.pending_change.is_some();
        let mut job_notice = None;
        // The app attached the job of a picked file by its path. A file that
        // the job did not publish, or that Studio cannot check against the
        // job, is an independent stream and keeps no settings.
        if !matches!(setup.a, Reference::EncodeSource) {
            let a_stream = match &mut setup.a {
                Reference::Stream(input) => Some((Side::A, input, &a)),
                _ => None,
            };
            let mut changed = Vec::new();
            let mut older = Vec::new();
            for (side, input, facts) in a_stream.into_iter().chain([(Side::B, &mut setup.b, &b)]) {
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
            if !notice.is_empty() {
                job_notice = Some(notice.join(" "));
            }
            if setup.basis == AlignmentBasis::Provenance && setup.common_source().is_none() {
                setup.basis = AlignmentBasis::Timestamps;
            }
        }
        match ComparisonSession::resolve(setup.clone(), codec_revision, a, b) {
            Ok(session) => {
                let identity = session.identity();
                if changing || job_notice.is_some() {
                    self.notice = job_notice;
                    self.notice_is_check = false;
                }
                if self
                    .pending_change
                    .take()
                    .is_some_and(|change| change.kind == Change::Import)
                {
                    self.set_reference_draft(None);
                }
                // A requested change has a new identity. A dropped job already says what changed.
                if !changing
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
                self.expected = identity;
                self.pair = Some(Pair::Ready(Box::new(session)));
            }
            Err(refusal) => return self.reject_read(Some(setup), refusal.to_string()),
        }
        vec![Effect::Stop]
    }
}

impl Compare {
    /// Ends the check of `session` once both sides are read again.
    fn checked(&mut self, session: Box<ComparisonSession>, reading: Box<Reading>) -> Vec<Effect> {
        let Reading {
            facts: [Some(a), Some(b)],
            codec_revision: Some(codec_revision),
            ..
        } = *reading
        else {
            self.pair = Some(Pair::Checking { session, reading });
            return Vec::new();
        };
        let changed: Vec<String> = [(Side::A, &session.a, &a), (Side::B, &session.b, &b)]
            .into_iter()
            .filter(|(_, then, now)| then != now)
            .map(|(side, ..)| format!("side {side}"))
            .collect();
        self.dirty = true;
        if changed.is_empty() && codec_revision == session.codec_revision {
            self.pair = Some(Pair::Ready(session));
            if std::mem::take(&mut self.changed_during_check) {
                self.notice = Some(
                    "A file changed while Studio checked the files. \
                     Compare with Source again to check them."
                        .into(),
                );
                self.notice_is_check = false;
                return vec![Effect::Stop];
            }
            self.notice = Some("Studio read both files again. They did not change.".into());
            return vec![Effect::Stop, Effect::Checked];
        }
        let what = if changed.is_empty() {
            "The engine has another codec revision than the read of this comparison.".to_owned()
        } else {
            format!(
                "The file of {} changed after Studio read it.",
                changed.join(" and ")
            )
        };
        self.notice = None;
        self.notice_is_check = false;
        self.pair = Some(Pair::Failed {
            setup: session.setup,
            message: format!(
                "{what} The comparison and its measurement do not apply. \
                 Compare again to read the files again."
            ),
        });
        vec![Effect::Stop]
    }
}

#[cfg(test)]
mod tests;
