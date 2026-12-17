// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The read that Compare runs now: its kind, its rounds of reads and its
//! texts. Compare, Jobs and the engine messages use only these texts.

use studio_domain::compare::{
    ComparisonSetup, EvidenceIdentity, InputIdentity, Reference, Side, SideFacts,
};
use studio_domain::job::WirePath;

use crate::present::compare::{names, pair_text};

/// What a running read does. Compare stores the kind when the read starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    /// Reads a pair from the journal or from an investigation file.
    Restore,
    /// Reads a new pair. It replaced the pair before it when it started.
    NewPair,
    /// Reads both files of the accepted pair again to check them.
    Check,
    /// Reads a new reference for side A and the side B in use.
    Import,
    /// Reads a new side B. Side A stays.
    ReplaceB,
    /// Reads a new pair of picked files. The accepted pair stays until
    /// the read succeeds.
    ReplacePair,
    /// Reads the stream of this side at another operating point.
    OperatingPoint(Side),
}

impl OperationKind {
    /// Whether the reference setup waits until the read ends. An import
    /// over a new pair that is not read yet would lose its side A when the
    /// import fails.
    #[must_use]
    pub const fn locks_reference_setup(self) -> bool {
        self.replaces_accepted() || matches!(self, Self::NewPair)
    }

    /// Whether Studio starts the read without an action of the user. Such a
    /// read keeps the end message of the read that the user started.
    #[must_use]
    pub const fn automatic(self) -> bool {
        matches!(self, Self::Restore)
    }

    /// Whether the read replaces the accepted pair only when it succeeds.
    /// Inputs that change the pair wait until it ends.
    #[must_use]
    pub const fn replaces_accepted(self) -> bool {
        matches!(
            self,
            Self::Import | Self::ReplaceB | Self::ReplacePair | Self::OperatingPoint(_)
        )
    }
}

/// The running read and the inputs that it reads.
#[derive(Debug, Clone, Copy)]
pub struct Running<'a> {
    /// What the read does.
    pub kind: OperationKind,
    /// The inputs that the read reads.
    pub setup: &'a ComparisonSetup,
}

impl Running<'_> {
    /// Whether a second round reads side A again after the first round.
    pub(super) fn confirms(&self) -> bool {
        match self.kind {
            OperationKind::Import | OperationKind::ReplaceB => true,
            OperationKind::OperatingPoint(Side::B) => {
                matches!(self.setup.a, Reference::External(_))
            }
            _ => false,
        }
    }

    /// The file name of `side`. Only side A of a new encode pair can have
    /// no file, and the texts of that read name the pair with [`pair_text`].
    fn name(&self, side: Side) -> String {
        let (a, b) = names(self.setup);
        match side {
            Side::A => a.unwrap_or_default(),
            Side::B => b,
        }
    }

    /// What the read reads, as the object of a sentence.
    fn object(&self) -> String {
        match self.kind {
            OperationKind::Import => format!("the reference {}", self.name(Side::A)),
            OperationKind::ReplaceB => format!("{} for side B", self.name(Side::B)),
            OperationKind::OperatingPoint(side) => format!(
                "side {side} {} at the selected operating point",
                self.name(side)
            ),
            OperationKind::Restore
            | OperationKind::NewPair
            | OperationKind::ReplacePair
            | OperationKind::Check => pair_text(self.setup),
        }
    }

    /// What Studio does while the read runs.
    #[must_use]
    pub fn text(&self) -> String {
        let (a, b) = (self.name(Side::A), self.name(Side::B));
        let pair = pair_text(self.setup);
        match self.kind {
            OperationKind::Restore => {
                format!("Studio reads the saved comparison of {pair}. It decodes each stream once.")
            }
            OperationKind::NewPair | OperationKind::ReplacePair => {
                format!("Studio reads {pair}. It decodes each stream once.")
            }
            OperationKind::Check => {
                format!("Studio reads {pair} again to check that they did not change.")
            }
            OperationKind::Import => {
                format!("Studio reads the reference {a} and side B {b} to import the reference.")
            }
            OperationKind::ReplaceB => {
                format!("Studio reads the new file {b} for side B and reads side A {a} again.")
            }
            OperationKind::OperatingPoint(Side::B) if self.confirms() => format!(
                "Studio reads side B {b} at the selected operating point and reads side A {a} again."
            ),
            OperationKind::OperatingPoint(side) => format!(
                "Studio reads side {side} {} again at the selected operating point.",
                self.name(side)
            ),
        }
    }

    /// The label of the control that stops the read.
    #[must_use]
    pub const fn stop_label(&self) -> &'static str {
        match self.kind {
            OperationKind::Restore | OperationKind::NewPair | OperationKind::ReplacePair => {
                "Stop Reading"
            }
            OperationKind::Check => "Stop Check",
            OperationKind::Import => "Stop Import",
            OperationKind::ReplaceB => "Stop Reading Side B",
            OperationKind::OperatingPoint(_) => "Stop Reading Operating Point",
        }
    }

    /// What the stop control does, for its accessible description.
    #[must_use]
    pub fn stop_description(&self) -> String {
        let object = self.object();
        match self.kind {
            OperationKind::Restore | OperationKind::NewPair => {
                format!("Stop the read of {object}. The chosen files stay.")
            }
            OperationKind::Check => format!("Stop the check of {object}. The comparison stays."),
            OperationKind::Import => {
                format!("Stop the import of {object}. The reference setup stays.")
            }
            OperationKind::ReplaceB
            | OperationKind::ReplacePair
            | OperationKind::OperatingPoint(_) => {
                format!("Stop the read of {object}. The comparison stays as it is.")
            }
        }
    }

    /// The message after the user stopped the read.
    #[must_use]
    pub fn stopped(&self) -> String {
        match self.kind {
            OperationKind::Check => format!(
                "Studio did not check {} again. You stopped the check.",
                self.object()
            ),
            OperationKind::Import => format!("You stopped the import of {}.", self.object()),
            _ => format!("You stopped the read of {}.", self.object()),
        }
    }

    /// The message after another action of the user replaced the read.
    #[must_use]
    pub fn replaced(&self) -> String {
        let action = match self.kind {
            OperationKind::Check => "check",
            OperationKind::Import => "import",
            _ => "read",
        };
        format!(
            "Studio stopped the {action} of {} to start another read.",
            self.object()
        )
    }

    /// The message when the read cannot give a result, for `detail`, a
    /// reason that does not name the read.
    #[must_use]
    pub fn refused(&self, detail: &str) -> String {
        let object = self.object();
        match self.kind {
            OperationKind::Restore => {
                format!("Studio cannot read the saved comparison of {object}. {detail}")
            }
            OperationKind::Check => format!("Studio did not check {object} again. {detail}"),
            OperationKind::Import => format!("Studio did not import {object}. {detail}"),
            _ => format!("Studio did not read {object}. {detail}"),
        }
    }

    /// The message after the engine stopped during the read.
    #[must_use]
    pub fn engine_stopped(&self, detail: &str) -> String {
        match self.kind {
            OperationKind::Check => format!(
                "Studio did not check {} again. The engine stopped. {detail}",
                self.object()
            ),
            OperationKind::Import => format!(
                "The engine stopped during the import of {}. {detail}",
                self.object()
            ),
            _ => format!(
                "The engine stopped before it read {}. {detail}",
                self.object()
            ),
        }
    }

    /// The message when a file that the read uses changed during the read.
    #[must_use]
    pub fn file_changed(&self) -> String {
        let a = self.name(Side::A);
        match (self.kind, &self.setup.a) {
            (OperationKind::Check, _) => format!(
                "A file of {} changed while Studio checked them. Use Compare with Source again \
                 to check them.",
                self.object()
            ),
            (OperationKind::Import, _) => {
                format!("The reference {a} changed during the import. Select it again.")
            }
            (_, Reference::External(_)) => {
                format!("Side A {a} changed. Import the reference again.")
            }
            _ => format!("Side A {a} changed. Choose the file for side A again."),
        }
    }

    /// The message when the engine has another codec revision than an
    /// earlier read that the result uses.
    #[must_use]
    pub fn codec_changed(&self) -> String {
        match self.kind {
            OperationKind::Check => format!(
                "The engine has another codec revision than the read of {}.",
                self.object()
            ),
            OperationKind::Import => format!(
                "The codec revision changed during the import of {}. Start the import again.",
                self.object()
            ),
            OperationKind::OperatingPoint(side) => format!(
                "The codec revision changed during the read of {}. Choose the operating point of \
                 side {side} again.",
                self.object()
            ),
            _ => format!(
                "The codec revision changed during the read of {}. Choose side B again.",
                self.object()
            ),
        }
    }

    /// Why the facts of `side` from one engine answer cannot replace the
    /// accepted pair. Only an explicit file pick can replace the accepted
    /// bytes of a side: `picked_b` says that the user picked the side B of
    /// this read. A refusal for a digest also gives the accepted file that
    /// is not the file that Studio read.
    pub(super) fn refusal(
        &self,
        side: Side,
        facts: &SideFacts,
        revision: &str,
        accepted: &EvidenceIdentity,
        picked_b: bool,
    ) -> Option<(String, Option<WirePath>)> {
        let digest =
            |identity: &InputIdentity| facts.digest.is_none() || facts.digest != identity.digest;
        let accepted_side = match side {
            Side::A => &accepted.a,
            Side::B => &accepted.b,
        };
        let changed = || Some(accepted_side.input.path().clone());
        match (self.kind, side) {
            (OperationKind::OperatingPoint(_), _) if revision != accepted.codec_revision => {
                Some((self.codec_changed(), None))
            }
            (OperationKind::OperatingPoint(point), _) if point == side && digest(accepted_side) => {
                Some((self.refused(&digest_refusal(side)), changed()))
            }
            (OperationKind::Import | OperationKind::ReplacePair, Side::B)
                if !picked_b && digest(&accepted.b) =>
            {
                Some((self.refused(&digest_refusal(side)), changed()))
            }
            (OperationKind::ReplaceB, Side::A) if facts.digest != accepted.a.digest => {
                Some((self.file_changed(), changed()))
            }
            _ => None,
        }
    }
}

fn digest_refusal(side: Side) -> String {
    let mut text = format!(
        "Side {side} does not match its accepted digest. Choose the file for side {side} again."
    );
    if side == Side::B {
        text.push_str(
            " If side A also does not open, close the comparison and choose both files again.",
        );
    }
    text
}

/// The answers of one round of reads. A round never holds facts of another
/// round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Round {
    /// The request of each side, A then B. A side that the round does not
    /// read has an id that no request uses.
    pub(super) requests: [u64; 2],
    /// The sides that the round reads.
    pub(super) reads: [bool; 2],
    pub(super) facts: [Option<SideFacts>; 2],
    /// The bytes read of each stream and its size, as the engine last sent them.
    pub(super) progress: [Option<(u64, u64)>; 2],
    pub(super) codec_revision: Option<String>,
}

impl Round {
    pub(super) const fn new(requests: [u64; 2], reads: [bool; 2]) -> Self {
        Self {
            requests,
            reads,
            facts: [None, None],
            progress: [None, None],
            codec_revision: None,
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.reads
            .iter()
            .zip(&self.facts)
            .all(|(reads, facts)| !reads || facts.is_some())
    }
}

/// The rounds of reads of one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Rounds {
    /// The first read of the sides that the operation reads.
    First(Round),
    /// The second read of side A, after the first round completed.
    Confirm { first: Box<Round>, confirm: Round },
}

impl Rounds {
    pub(super) const fn current(&self) -> &Round {
        match self {
            Self::First(round) | Self::Confirm { confirm: round, .. } => round,
        }
    }

    pub(super) const fn current_mut(&mut self) -> &mut Round {
        match self {
            Self::First(round) | Self::Confirm { confirm: round, .. } => round,
        }
    }
}

/// The read that runs now. The accepted pair stays as it is until the
/// read succeeds, so a stop returns to it exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Operation {
    pub(super) kind: OperationKind,
    pub(super) setup: ComparisonSetup,
    pub(super) rounds: Rounds,
    /// This read must open both published results of a verified trace pair.
    pub(super) require_published: bool,
    /// The tick of the record of changed files at the first read. `0`
    /// until the session gives it.
    pub(super) since: u64,
}

impl Operation {
    pub(super) const fn running(&self) -> Running<'_> {
        Running {
            kind: self.kind,
            setup: &self.setup,
        }
    }

    /// The sides that the first round reads.
    pub(super) fn first_reads(kind: OperationKind) -> [bool; 2] {
        match kind {
            OperationKind::OperatingPoint(side) => [side == Side::A, side == Side::B],
            _ => [true, true],
        }
    }
}
