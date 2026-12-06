// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The one record of files that changed after Studio read them.
//!
//! Every report that a file is not the file that Studio read goes here: a
//! picture view, a measurement or a scan that found a changed input, a
//! Compare read that Studio refused for a digest of an accepted file, and
//! an Analyze document of the file. Evidence that used a changed file does
//! not apply, whatever its policy or operating point: scores, pictures,
//! exports and first-difference results ask [`ChangedFiles::changed`].
//!
//! Only a read that verified a file again clears a report that the file
//! changed: a Compare read or check, a measurement that kept rows or a
//! verified scan. Each observation and each start of a read takes the next
//! tick of one clock. A read clears only the reports that came before it
//! started, so a report during or after the read stays, and a report that
//! a reader finds again later keeps the tick of its first observation.
//!
//! The record also keeps what Studio last knew about the bytes of the file:
//! the digest of the whole file that a reader found, or what a verifying
//! read confirmed, its digest or, for a side without a digest, its size.
//! Evidence that cannot be those bytes does not apply, also after a read
//! that verified other bytes. One rule, [`holds`], decides it: two digests
//! must be equal, and otherwise the sizes must be equal. Newer knowledge
//! replaces older: evidence that is consistent with it can be the bytes
//! that the file holds now.

use studio_domain::analysis::SourceDigest;
use studio_domain::compare::{EvidenceIdentity, InputIdentity};
use studio_domain::job::WirePath;

/// What Studio knows about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    path: WirePath,
    /// The tick of the last report that the file changed. `0` means none.
    changed: u64,
    /// What Studio last knew about the bytes of the whole file, with its
    /// tick: from a reader or from a verifying read.
    bytes: Option<(u64, Bytes)>,
    /// The tick at which the last read that verified the file started.
    verified: u64,
}

/// What Studio knows about the bytes of a whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bytes {
    /// The SHA-256 and the size of the bytes.
    Digest(SourceDigest),
    /// Only the size: a read verified a side without a digest by its
    /// fingerprint.
    Size(u64),
}

impl Bytes {
    /// What the identity of `side` says about the bytes it was read from.
    fn of(side: &InputIdentity) -> Self {
        side.digest
            .clone()
            .map_or(Self::Size(side.fingerprint.len), Self::Digest)
    }
}

/// The record of changed files. The session owns the only one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ChangedFiles {
    clock: u64,
    files: Vec<File>,
}

impl ChangedFiles {
    /// The tick of a read that starts now. Give it to [`Self::verify`]
    /// when the read verified its files.
    pub(crate) const fn start(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn file(&mut self, path: &WirePath) -> &mut File {
        if let Some(at) = self.files.iter().position(|file| file.path == *path) {
            return &mut self.files[at];
        }
        self.files.push(File {
            path: path.clone(),
            changed: 0,
            bytes: None,
            verified: 0,
        });
        let last = self.files.len() - 1;
        &mut self.files[last]
    }

    /// A reader found that the file at `path` is not the file that Studio read.
    pub(crate) fn observe(&mut self, path: &WirePath) {
        let tick = self.start();
        self.file(path).changed = tick;
    }

    /// A reader read the whole file at `path` and found `digest`. Evidence
    /// with another digest of the file does not apply until a later read
    /// verifies the file. Only the last digest counts: the SHA-256 and the
    /// size of the whole file name its bytes, so evidence with the digest
    /// that the file has now was made from the bytes that it holds now.
    pub(crate) fn observe_digest(&mut self, path: &WirePath, digest: SourceDigest) {
        let tick = self.start();
        self.file(path).bytes = Some((tick, Bytes::Digest(digest)));
    }

    /// A read that started at tick `since` verified the file of `side`: it
    /// holds the bytes of the side's digest, or for a side without a digest,
    /// bytes of its size. Reports before that tick do not apply to the file
    /// now. A digest that a reader found after that tick stays the last
    /// known bytes.
    pub(crate) fn verify(&mut self, side: &InputIdentity, since: u64) {
        let file = self.file(side.input.path());
        file.verified = file.verified.max(since);
        if file.bytes.as_ref().is_none_or(|(tick, _)| *tick < since) {
            file.bytes = Some((since, Bytes::of(side)));
        }
    }

    /// A read that started at tick `since` verified both files of `identity`.
    pub(crate) fn verify_identity(&mut self, identity: &EvidenceIdentity, since: u64) {
        for side in [&identity.a, &identity.b] {
            self.verify(side, since);
        }
    }

    /// Whether a file of `identity` changed after the last read that
    /// verified it, or is known to hold other bytes than the identity.
    /// `since` is the tick of a read that runs now: a report or a digest
    /// before it does not stop it. Ended evidence gives `0`.
    pub(crate) fn changed(&self, identity: &EvidenceIdentity, since: u64) -> bool {
        [&identity.a, &identity.b]
            .into_iter()
            .any(|side| self.side_changed(side, since))
    }

    fn side_changed(&self, side: &InputIdentity, since: u64) -> bool {
        let Some(file) = self
            .files
            .iter()
            .find(|file| file.path == *side.input.path())
        else {
            return false;
        };
        file.changed > file.verified.max(since)
            || file
                .bytes
                .as_ref()
                .is_some_and(|(tick, known)| *tick > since && !holds(side, known))
    }
}

/// Whether `side` can come from the bytes that Studio knows as `known`.
/// Two digests must be equal. When one of the two is only a size, the sizes
/// must be equal: another size is other bytes, and the same size says
/// nothing more.
fn holds(side: &InputIdentity, known: &Bytes) -> bool {
    match (Bytes::of(side), known) {
        (Bytes::Digest(read), Bytes::Digest(known)) => read == *known,
        (Bytes::Digest(read), Bytes::Size(len)) => read.bytes == *len,
        (Bytes::Size(len), Bytes::Digest(known)) => len == known.bytes,
        (Bytes::Size(len), Bytes::Size(known)) => len == *known,
    }
}

#[cfg(test)]
mod tests {
    use studio_domain::compare::{AlignmentBasis, COMPARE_SCHEMA, DescribeInput};
    use studio_domain::job::SourceFingerprint;
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::GrainPolicy;

    use super::*;

    fn digest(byte: &str) -> SourceDigest {
        SourceDigest {
            sha256: byte.repeat(32),
            bytes: 100,
        }
    }

    fn input(name: &str, sha: &str) -> InputIdentity {
        InputIdentity {
            input: DescribeInput::Stream {
                path: path(name),
                selection: LayerDecodeSelection::Default,
            },
            fingerprint: SourceFingerprint {
                len: 100,
                modified: Some((1, 0)),
            },
            digest: Some(digest(sha)),
        }
    }

    fn path(name: &str) -> WirePath {
        WirePath::Utf8(format!("/media/{name}"))
    }

    fn identity(grain: GrainPolicy) -> EvidenceIdentity {
        EvidenceIdentity {
            schema: COMPARE_SCHEMA,
            codec_revision: "1234abcd".into(),
            a: input("a.ivf", "aa"),
            b: input("b.ivf", "bb"),
            grain,
            basis: AlignmentBasis::Timestamps,
        }
    }

    #[test]
    fn a_report_about_one_file_hides_all_evidence_that_used_it() {
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(&identity(GrainPolicy::Skip), read);
        files.observe(&path("b.ivf"));
        // The policy is not part of the file: both identities changed.
        assert!(files.changed(&identity(GrainPolicy::Skip), 0));
        assert!(files.changed(&identity(GrainPolicy::Apply), 0));
        let mut other = identity(GrainPolicy::Skip);
        other.b = input("c.ivf", "cc");
        assert!(!files.changed(&other, 0));
    }

    #[test]
    fn only_a_read_that_started_after_the_report_clears_it() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let early = files.start();
        files.observe(&path("a.ivf"));
        // A read that started before the report cannot clear it.
        files.verify_identity(&evidence, early);
        assert!(files.changed(&evidence, 0));
        let late = files.start();
        files.verify_identity(&evidence, late);
        assert!(!files.changed(&evidence, 0));
        // A report after the read stays.
        files.observe(&path("a.ivf"));
        assert!(files.changed(&evidence, 0));
        // An earlier read that ends after a later one changes nothing.
        files.verify_identity(&evidence, early);
        assert!(files.changed(&evidence, 0));
    }

    #[test]
    fn a_running_read_is_stopped_only_by_a_report_after_its_start() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        files.observe(&path("a.ivf"));
        let read = files.start();
        assert!(files.changed(&evidence, 0));
        assert!(!files.changed(&evidence, read));
        files.observe(&path("b.ivf"));
        assert!(files.changed(&evidence, read));
    }

    #[test]
    fn a_digest_that_a_reader_found_counts_only_after_the_last_verification() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        // An old reading of another digest. A later read verified the file.
        files.observe_digest(&path("a.ivf"), digest("ff"));
        let read = files.start();
        files.verify_identity(&evidence, read);
        assert!(!files.changed(&evidence, 0));
        // The same digest after the read is no change.
        files.observe_digest(&path("a.ivf"), digest("aa"));
        assert!(!files.changed(&evidence, 0));
        files.observe_digest(&path("a.ivf"), digest("ff"));
        assert!(files.changed(&evidence, 0));
        let again = files.start();
        files.verify_identity(&evidence, again);
        assert!(!files.changed(&evidence, 0));
    }

    #[test]
    fn a_read_that_verified_other_bytes_keeps_the_evidence_blocked() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let mut other = identity(GrainPolicy::Skip);
        other.a = input("a.ivf", "ff");
        files.observe_digest(&path("a.ivf"), digest("ff"));
        let read = files.start();
        files.verify_identity(&other, read);
        assert!(!files.changed(&other, 0));
        // The file holds the bytes of `other`, not those of the evidence.
        assert!(files.changed(&evidence, 0));
        // A read that verifies the bytes of the evidence gives it back.
        let again = files.start();
        files.verify_identity(&evidence, again);
        assert!(!files.changed(&evidence, 0));
        assert!(files.changed(&other, 0));
    }

    #[test]
    fn a_digest_of_another_size_changes_a_side_without_a_digest() {
        let mut files = ChangedFiles::default();
        let mut evidence = identity(GrainPolicy::Skip);
        evidence.a.digest = None;
        // The size of the side is all that Studio knows of its bytes.
        files.observe_digest(&path("a.ivf"), digest("ff"));
        assert!(!files.changed(&evidence, 0));
        files.observe_digest(
            &path("a.ivf"),
            SourceDigest {
                sha256: "ff".repeat(32),
                bytes: 120,
            },
        );
        assert!(files.changed(&evidence, 0));
        let read = files.start();
        files.verify_identity(&evidence, read);
        assert!(!files.changed(&evidence, 0));
    }

    /// A side of `a.ivf` without a digest, known by its size only.
    fn sized(len: u64) -> InputIdentity {
        let mut side = input("a.ivf", "aa");
        side.digest = None;
        side.fingerprint.len = len;
        side
    }

    #[test]
    fn a_read_without_a_digest_keeps_the_size_that_it_verified() {
        let mut files = ChangedFiles::default();
        let mut larger = identity(GrainPolicy::Skip);
        larger.a.digest = Some(SourceDigest {
            sha256: "ee".repeat(32),
            bytes: 120,
        });
        files.observe_digest(&path("a.ivf"), digest("ee"));
        let mut verified = identity(GrainPolicy::Skip);
        verified.a = sized(100);
        let read = files.start();
        files.verify_identity(&verified, read);
        assert!(!files.changed(&verified, 0));
        // Digest evidence of another size is other bytes.
        assert!(files.changed(&larger, 0));
        // Digest evidence of the verified size can be these bytes.
        assert!(!files.changed(&identity(GrainPolicy::Skip), 0));
        // A side without a digest of another size is other bytes too.
        let mut other = identity(GrainPolicy::Skip);
        other.a = sized(120);
        assert!(files.changed(&other, 0));
        // A read that verifies the larger bytes gives their evidence back.
        let again = files.start();
        files.verify_identity(&larger, again);
        assert!(!files.changed(&larger, 0));
        assert!(files.changed(&verified, 0));
    }

    #[test]
    fn a_later_digest_of_the_bytes_of_the_evidence_gives_it_back() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let mut older = identity(GrainPolicy::Skip);
        older.a = input("a.ivf", "ff");
        files.observe_digest(&path("a.ivf"), digest("ff"));
        assert!(files.changed(&evidence, 0));
        assert!(
            !files.changed(&older, 0),
            "made from the bytes of the file now"
        );
        // The file holds the bytes of the evidence again.
        files.observe_digest(&path("a.ivf"), digest("aa"));
        assert!(!files.changed(&evidence, 0));
        assert!(files.changed(&older, 0));
        // A report that the file changed is not a digest: it stays.
        files.observe(&path("a.ivf"));
        files.observe_digest(&path("a.ivf"), digest("aa"));
        assert!(files.changed(&evidence, 0));
    }
}
