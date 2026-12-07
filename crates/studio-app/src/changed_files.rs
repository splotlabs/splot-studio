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
use studio_domain::job::{SourceFingerprint, WirePath};

/// What Studio knows about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    path: WirePath,
    /// The tick of the last report that the file changed. `0` means none.
    changed: u64,
    /// What Studio last knew about the bytes of the whole file: from a
    /// reader or from a verifying read.
    bytes: Option<Known>,
    /// The tick at which the last read that verified the file started.
    verified: u64,
    /// The tick at which that read ended, and the size and modification
    /// time of the file that it verified.
    verification: Option<(u64, SourceFingerprint)>,
}

/// Bytes that a read found, and the ticks between which it read them: the
/// start of the read and the delivery of its end. A read can wait in a
/// queue of the engine, so the bytes are from some time in that window.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    started: u64,
    ended: u64,
    bytes: Bytes,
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
    /// A writer changed the record and the readers do not know it.
    dirty: bool,
}

/// The one key of the file at `path`: its absolute path without `.` parts
/// and repeated separators. Every writer and reader of the record uses it.
// shortcut: a symbolic link, a `..` part or another letter case gives a second
// key for one file. Upgrade when the engine reports the identity of the file
// that it read.
fn key(path: &WirePath) -> WirePath {
    path.to_path_buf()
        .ok()
        .and_then(|path| std::path::absolute(path).ok())
        .map_or_else(|| path.clone(), |path| WirePath::from_path(&path))
}

impl ChangedFiles {
    /// The tick of a read that starts now. Give it to [`Self::verify`]
    /// when the read verified its files.
    pub(crate) const fn start(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Whether a writer changed the record since the last call. The session
    /// brings the readers up to date then.
    pub(crate) const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    fn file(&mut self, path: &WirePath) -> &mut File {
        self.dirty = true;
        let path = key(path);
        if let Some(at) = self.files.iter().position(|file| file.path == path) {
            return &mut self.files[at];
        }
        self.files.push(File {
            path,
            changed: 0,
            bytes: None,
            verified: 0,
            verification: None,
        });
        let last = self.files.len() - 1;
        &mut self.files[last]
    }

    /// A reader found that the file at `path` is not the file that Studio read.
    pub(crate) fn observe(&mut self, path: &WirePath) {
        let tick = self.start();
        self.file(path).changed = tick;
    }

    /// A read that was sent at tick `started` and ends now read the whole
    /// file at `path` and found `digest`. Give `0` when the start is not
    /// known. The SHA-256 and the size of the whole file name its bytes, so
    /// evidence with that digest was made from the bytes that the file held.
    ///
    /// The read happened at some time between its start and now. [`learn`]
    /// adds the bytes to what the record knows. A digest never clears a
    /// report.
    pub(crate) fn observe_digest(&mut self, path: &WirePath, digest: SourceDigest, started: u64) {
        let ended = self.start();
        let file = self.file(path);
        learn(
            file,
            Known {
                started,
                ended,
                bytes: Bytes::Digest(digest),
            },
        );
    }

    /// A read that started at tick `since` and ends now verified the file
    /// of `side`: it holds the bytes of the side's digest, or for a side
    /// without a digest, bytes of its size. Reports before that tick do not
    /// apply to the file now. [`learn`] adds the bytes to what the record
    /// knows: other bytes from a read at the same time are a report.
    pub(crate) fn verify(&mut self, side: &InputIdentity, since: u64) {
        let ended = self.start();
        let file = self.file(side.input.path());
        if since >= file.verified {
            file.verified = since;
            file.verification = Some((ended, side.fingerprint));
        }
        learn(
            file,
            Known {
                started: since,
                ended,
                bytes: Bytes::of(side),
            },
        );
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

    /// Whether the file at `path` has a report that no read cleared.
    pub(crate) fn reported(&self, path: &WirePath) -> bool {
        let path = key(path);
        self.files
            .iter()
            .any(|file| file.path == path && file.changed > file.verified)
    }

    /// The tick at which the last read that verified the file at `path`
    /// ended, and the size and modification time that it found.
    pub(crate) fn last_verification(&self, path: &WirePath) -> Option<(u64, SourceFingerprint)> {
        let path = key(path);
        self.files
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.verification)
    }

    fn side_changed(&self, side: &InputIdentity, since: u64) -> bool {
        let path = key(side.input.path());
        let Some(file) = self.files.iter().find(|file| file.path == path) else {
            return false;
        };
        file.changed > file.verified.max(since)
            || file
                .bytes
                .as_ref()
                .is_some_and(|known| known.ended > since && !holds(side, &known.bytes))
    }
}

/// Adds bytes that a read `found` to what `file` knows. Each read happened
/// at some time in its window, so each side of the rule takes the time that
/// is safe for it:
///
/// - A read that started after the other read ended: its bytes are what
///   the file holds. A read that ended before the other started adds
///   nothing.
/// - Two reads whose windows overlap and the same bytes: the file held
///   them at some time in each window, so the known window is the whole
///   time of both. A narrower window would let a later read with other
///   bytes that overlaps only the wider one count as older. A size and a
///   digest of that size can be the same bytes, and the digest stays.
/// - Two reads whose windows overlap and other bytes: Studio cannot tell
///   which came last. The file is changed until the end of the later
///   window, so only a read that starts after it verifies the file.
fn learn(file: &mut File, found: Known) {
    let Some(known) = &mut file.bytes else {
        file.bytes = Some(found);
        return;
    };
    if found.started > known.ended {
        file.bytes = Some(found);
        return;
    }
    if known.started > found.ended {
        return;
    }
    let same = match (&known.bytes, &found.bytes) {
        (Bytes::Size(len), other) | (other, Bytes::Size(len)) => size(other) == *len,
        (Bytes::Digest(a), Bytes::Digest(b)) => a == b,
    };
    if same {
        known.started = known.started.min(found.started);
        known.ended = known.ended.max(found.ended);
        if matches!(known.bytes, Bytes::Size(_)) {
            known.bytes = found.bytes;
        }
    } else {
        file.changed = file.changed.max(known.ended).max(found.ended);
        if found.ended > known.ended {
            file.bytes = Some(found);
        }
    }
}

/// The size of the bytes.
const fn size(bytes: &Bytes) -> u64 {
    match bytes {
        Bytes::Digest(digest) => digest.bytes,
        Bytes::Size(len) => *len,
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
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), tick);
        let read = files.start();
        files.verify_identity(&evidence, read);
        assert!(!files.changed(&evidence, 0));
        // The same digest after the read is no change.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("aa"), tick);
        assert!(!files.changed(&evidence, 0));
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), tick);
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
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), tick);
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
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), tick);
        assert!(!files.changed(&evidence, 0));
        let tick = files.start();
        files.observe_digest(
            &path("a.ivf"),
            SourceDigest {
                sha256: "ff".repeat(32),
                bytes: 120,
            },
            tick,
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
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ee"), tick);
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
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), tick);
        assert!(files.changed(&evidence, 0));
        assert!(
            !files.changed(&older, 0),
            "made from the bytes of the file now"
        );
        // The file holds the bytes of the evidence again.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("aa"), tick);
        assert!(!files.changed(&evidence, 0));
        assert!(files.changed(&older, 0));
        // A report that the file changed is not a digest: it stays.
        files.observe(&path("a.ivf"));
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), digest("aa"), tick);
        assert!(files.changed(&evidence, 0));
    }

    /// Review of #383: a read can wait in the queue of the engine, so it
    /// read the file at some time between its start and its end. Other
    /// bytes count as a change at the end: a read that was sent before a
    /// verification and ends after it hides the verified evidence.
    #[test]
    fn a_digest_with_other_bytes_counts_from_the_end_of_its_read() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let analyze = files.start();
        let read = files.start();
        files.verify_identity(&evidence, read);
        // The file changed after the verification and the queued read found it.
        files.observe_digest(&path("a.ivf"), digest("ff"), analyze);
        assert!(files.changed(&evidence, 0));
        assert!(files.changed(&evidence, read), "it stops the read too");
        // Only a read that started after the end verifies the file again.
        files.verify_identity(&evidence, read);
        assert!(files.changed(&evidence, 0));
        let again = files.start();
        files.verify_identity(&evidence, again);
        assert!(!files.changed(&evidence, 0));
        // Other bytes from a read that started after the last end hide the
        // evidence, and nothing is unsure: their own evidence applies.
        let later = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), later);
        assert!(files.changed(&evidence, 0));
        let mut other = identity(GrainPolicy::Skip);
        other.a = input("a.ivf", "ff");
        assert!(!files.changed(&other, 0));
    }

    /// Review of #383: the known bytes found again confirm them only from
    /// the start of the read. They never clear a report while the read ran,
    /// and they do not give back evidence when other bytes came during it.
    #[test]
    fn a_digest_of_the_known_bytes_confirms_them_only_from_its_start() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let read = files.start();
        files.verify_identity(&evidence, read);
        let analyze = files.start();
        files.observe(&path("a.ivf"));
        files.observe_digest(&path("a.ivf"), digest("aa"), analyze);
        assert!(files.changed(&evidence, 0), "the report while it ran stays");

        // Other bytes that another read found while this read ran: Studio
        // cannot tell which came last.
        let mut files = ChangedFiles::default();
        let analyze = files.start();
        let other = files.start();
        files.observe_digest(&path("a.ivf"), digest("ff"), other);
        files.observe_digest(&path("a.ivf"), digest("aa"), analyze);
        assert!(files.changed(&evidence, 0));
        let mut changed = identity(GrainPolicy::Skip);
        changed.a = input("a.ivf", "ff");
        assert!(files.changed(&changed, 0));
        let again = files.start();
        files.verify_identity(&evidence, again);
        assert!(!files.changed(&evidence, 0));
    }

    /// Item 14 of #383: two spellings of one path are one file.
    #[test]
    fn two_spellings_of_a_path_are_one_file() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        files.observe(&WirePath::Utf8("/media/./a.ivf".into()));
        assert!(files.changed(&evidence, 0));
        let mut spelled = identity(GrainPolicy::Skip);
        spelled.a.input = DescribeInput::Stream {
            path: WirePath::Utf8("/media//a.ivf".into()),
            selection: LayerDecodeSelection::Default,
        };
        assert!(files.changed(&spelled, 0));
        let read = files.start();
        files.verify_identity(&spelled, read);
        assert!(!files.changed(&evidence, 0));
        assert_eq!(files.files.len(), 2, "a.ivf and b.ivf");
    }

    /// Evidence of `a.ivf` with the digest of `sha`, at `name`.
    fn at(name: &str, sha: &str) -> EvidenceIdentity {
        let mut evidence = identity(GrainPolicy::Skip);
        evidence.a = input(name, sha);
        evidence
    }

    /// Review of #383: a verification and a digest from reads whose windows
    /// overlap, with other bytes. Studio cannot tell which bytes came last:
    /// neither evidence applies until a read that starts later.
    #[test]
    fn a_verification_and_other_bytes_at_the_same_time_hide_both() {
        let (verified, other) = (at("a.ivf", "aa"), at("a.ivf", "ff"));
        // Analyze [1, 3] ends inside Compare [2, 4], and Analyze [3, 4]
        // inside Compare [1, 5].
        for analyze_first in [true, false] {
            let mut files = ChangedFiles::default();
            let (analyze, compare) = if analyze_first {
                let analyze = files.start();
                (analyze, files.start())
            } else {
                let compare = files.start();
                (files.start(), compare)
            };
            files.observe_digest(&path("a.ivf"), digest("ff"), analyze);
            files.verify(&verified.a, compare);
            assert!(files.changed(&verified, 0), "{analyze_first}");
            assert!(files.changed(&other, 0), "{analyze_first}");
            let later = files.start();
            files.verify(&verified.a, later);
            assert!(!files.changed(&verified, 0), "{analyze_first}");
            assert!(files.changed(&other, 0), "{analyze_first}");
        }
    }

    /// A file of `a.ivf` that knows the bytes of each read in `reads`, in
    /// that order, as `(started, ended, bytes)`.
    fn learned(reads: &[(u64, u64, Bytes)]) -> File {
        let mut file = File {
            path: path("a.ivf"),
            changed: 0,
            bytes: None,
            verified: 0,
            verification: None,
        };
        for (started, ended, bytes) in reads {
            let (started, ended, bytes) = (*started, *ended, bytes.clone());
            learn(
                &mut file,
                Known {
                    started,
                    ended,
                    bytes,
                },
            );
        }
        file
    }

    /// Review of #383: two reads with the same bytes whose windows overlap
    /// join to the whole time of both. A read with other bytes that
    /// overlaps only the longer window is a change, not an older read.
    #[test]
    fn overlapping_reads_with_the_same_bytes_keep_the_whole_window() {
        let (aa, ff) = (Bytes::Digest(digest("aa")), Bytes::Digest(digest("ff")));
        let file = learned(&[(5, 6, aa.clone()), (1, 10, aa), (2, 4, ff)]);
        assert_eq!(file.changed, 10);
        // A size does not narrow the window of a digest of that size.
        let (aa, ff) = (Bytes::Digest(digest("aa")), Bytes::Digest(digest("ff")));
        let file = learned(&[(1, 5, aa), (4, 6, Bytes::Size(100)), (2, 3, ff)]);
        assert_eq!(file.changed, 6);
        assert_eq!(
            file.bytes.map(|known| (known.started, known.ended)),
            Some((1, 6))
        );
    }

    #[test]
    fn a_writer_marks_the_record_for_the_readers() {
        let mut files = ChangedFiles::default();
        let read = files.start();
        assert!(!files.take_dirty());
        files.observe(&path("a.ivf"));
        assert!(files.take_dirty() && !files.take_dirty());
        files.verify_identity(&identity(GrainPolicy::Skip), read);
        assert!(files.take_dirty());
    }
}
