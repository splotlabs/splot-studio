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
//! The key of a file is its canonical path. Each read resolves the path
//! that Studio asked for and then reads the file at the canonical path, so
//! the read knows the key of its facts when they come in. Nothing is
//! resolved later. Evidence carries the canonical path that its own read
//! found ([`SideFacts::file`](studio_domain::compare::SideFacts::file)).
//! Two spellings of one file, such as a link, a `..` part or another letter
//! case, are one file. A path that names another file than the file of the
//! evidence, such as a link that a user moved to another file, hides the
//! evidence too: the record keeps what each path last named.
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
//! that verified other bytes. One rule, [`Fact::same`], decides it: two digests
//! must be equal, and otherwise the sizes must be equal. Newer knowledge
//! replaces older: evidence that is consistent with it can be the bytes
//! that the file holds now. The same rule, [`learn`], adds the bytes of a
//! file and the file that a path names.

use studio_domain::analysis::SourceDigest;
use studio_domain::compare::{EvidenceIdentity, InputIdentity, SideFiles};
use studio_domain::job::{SourceFingerprint, WirePath};

/// What Studio knows about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    /// The canonical path.
    path: WirePath,
    /// The tick of the last report that the file changed. `0` means none.
    changed: u64,
    /// What Studio last knew about the bytes of the whole file: from a
    /// reader or from a verifying read.
    bytes: Option<Known<Bytes>>,
    /// The tick at which the last read that verified the file started.
    verified: u64,
    /// The tick at which that read ended, and the size and modification
    /// time of the file that it verified.
    verification: Option<(u64, SourceFingerprint)>,
}

/// What Studio knows about one path that it asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spelling {
    /// The absolute path without `.` parts and repeated separators.
    path: WirePath,
    /// The tick until which Studio cannot say which file the path names: a
    /// read did not resolve it, or two reads at the same time found two
    /// files. `0` means never.
    changed: u64,
    /// The tick at which the last read that resolved the path started.
    resolved: u64,
    /// The canonical path of the file that the path last named, and the
    /// reads that found it. `None` inside: the path named no file.
    names: Option<Known<Option<WirePath>>>,
}

/// A fact that a read found, and the ticks between which it read it: the
/// start of the read and the delivery of its end. A read can wait in a
/// queue of the engine, so the fact is from some time in that window.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known<T> {
    started: u64,
    ended: u64,
    value: T,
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

/// A fact that [`learn`] adds to what Studio knows.
trait Fact {
    /// Whether the two facts can be true of the file at the same time.
    fn same(&self, other: &Self) -> bool;
    /// Whether an equal fact says more than this one.
    fn weaker(&self) -> bool {
        false
    }
}

impl Fact for Bytes {
    /// A size and a digest of that size can be the same bytes.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Size(len), other) | (other, Self::Size(len)) => size(other) == *len,
            (Self::Digest(a), Self::Digest(b)) => a == b,
        }
    }

    fn weaker(&self) -> bool {
        matches!(self, Self::Size(_))
    }
}

impl Fact for Option<WirePath> {
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// The record of changed files. The session owns the only one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ChangedFiles {
    clock: u64,
    files: Vec<File>,
    spellings: Vec<Spelling>,
    /// A writer changed the record and the readers do not know it.
    dirty: bool,
}

/// The key of the path that Studio asked for: its absolute path without
/// `.` parts and repeated separators. It is a spelling, not a file: the
/// file is the canonical path that a read found.
fn spelling(path: &WirePath) -> WirePath {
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
        if let Some(at) = self.files.iter().position(|file| file.path == *path) {
            return &mut self.files[at];
        }
        self.files.push(File {
            path: path.clone(),
            changed: 0,
            bytes: None,
            verified: 0,
            verification: None,
        });
        let last = self.files.len() - 1;
        &mut self.files[last]
    }

    fn spelling_mut(&mut self, asked: &WirePath) -> &mut Spelling {
        self.dirty = true;
        let path = spelling(asked);
        if let Some(at) = self.spellings.iter().position(|known| known.path == path) {
            return &mut self.spellings[at];
        }
        self.spellings.push(Spelling {
            path,
            changed: 0,
            resolved: 0,
            names: None,
        });
        let last = self.spellings.len() - 1;
        &mut self.spellings[last]
    }

    /// A read that started at tick `started` and ended at tick `ended`
    /// asked for `asked` and opened the file at the canonical path `file`.
    /// `None` means that the read did not resolve the path: then Studio
    /// cannot say which file the path names until a read that starts later.
    fn opened(&mut self, asked: &WirePath, file: Option<&WirePath>, started: u64, ended: u64) {
        if let Some(file) = file {
            self.resolve(asked, Some(file), started, ended);
        } else {
            let known = self.spelling_mut(asked);
            known.changed = known.changed.max(ended);
        }
    }

    /// A read that started at tick `started` and ended at tick `ended`
    /// found that `asked` names the file at the canonical path `file`, or
    /// no file (`None`).
    fn resolve(&mut self, asked: &WirePath, file: Option<&WirePath>, started: u64, ended: u64) {
        let known = self.spelling_mut(asked);
        known.resolved = known.resolved.max(started);
        learn(
            &mut known.names,
            &mut known.changed,
            Known {
                started,
                ended,
                value: file.cloned(),
            },
        );
    }

    /// A reader that started at tick `started` asked for `asked`, opened
    /// the file at the canonical path `file` and found that it is not the
    /// file that Studio read: `expected`, the file of the evidence that the
    /// reader checked, or else the file that the path named at the last read
    /// that the record knows. Give `0` when the start is not known.
    ///
    /// The report is about `file` only when it is that file, or when the
    /// record knows no file that the reader expected. Another file is not a
    /// change of a file: the path names another file now, and that hides
    /// the evidence of the path. Without `file`, the report hides the
    /// evidence of the path until a read resolves it again.
    pub(crate) fn observe(
        &mut self,
        asked: &WirePath,
        file: Option<&WirePath>,
        expected: Option<&WirePath>,
        started: u64,
    ) {
        let tick = self.start();
        let read = expected.cloned().or_else(|| self.names(asked));
        self.opened(asked, file, started, tick);
        if let Some(file) = file.filter(|file| read.as_ref().is_none_or(|read| read == *file)) {
            self.file(file).changed = tick;
        }
    }

    /// The canonical path of the file that `asked` named at the last read
    /// that the record knows.
    fn names(&self, asked: &WirePath) -> Option<WirePath> {
        let path = spelling(asked);
        self.spellings
            .iter()
            .find(|known| known.path == path)
            .and_then(|known| known.names.as_ref())
            .and_then(|names| names.value.clone())
    }

    /// A read that was sent at tick `started` and ends now asked for
    /// `asked`, opened the file at `file` and read the whole file. It found
    /// `digest`. Give `0` when the start is not known. The SHA-256 and the
    /// size of the whole file name its bytes, so evidence with that digest
    /// was made from the bytes that the file held.
    ///
    /// The read happened at some time between its start and now. [`learn`]
    /// adds the bytes to what the record knows. A digest never clears a
    /// report.
    pub(crate) fn observe_digest(
        &mut self,
        asked: &WirePath,
        file: Option<&WirePath>,
        digest: SourceDigest,
        started: u64,
    ) {
        let ended = self.start();
        self.opened(asked, file, started, ended);
        let Some(file) = file else {
            return;
        };
        let file = self.file(file);
        learn(
            &mut file.bytes,
            &mut file.changed,
            Known {
                started,
                ended,
                value: Bytes::Digest(digest),
            },
        );
    }

    /// A read that started at tick `started` and ends now found that
    /// `asked` names the file at the canonical path `file`, or no file
    /// (`None`).
    pub(crate) fn resolved(&mut self, asked: &WirePath, file: Option<&WirePath>, started: u64) {
        let ended = self.start();
        self.resolve(asked, file, started, ended);
    }

    /// A read that started at tick `since` and ends now verified the file
    /// of `side` at the canonical path `file`: it holds the bytes of the
    /// side's digest, or for a side without a digest, bytes of its size.
    /// Reports before that tick do not apply to the file now. [`learn`]
    /// adds the bytes to what the record knows: other bytes from a read at
    /// the same time are a report. A read that did not resolve the path
    /// verifies nothing.
    pub(crate) fn verify(&mut self, side: &InputIdentity, file: Option<&WirePath>, since: u64) {
        let ended = self.start();
        self.opened(side.input.path(), file, since, ended);
        let Some(file) = file else {
            return;
        };
        let file = self.file(file);
        if since >= file.verified {
            file.verified = since;
            file.verification = Some((ended, side.fingerprint));
        }
        learn(
            &mut file.bytes,
            &mut file.changed,
            Known {
                started: since,
                ended,
                value: Bytes::of(side),
            },
        );
    }

    /// A read that started at tick `since` verified both files of
    /// `identity`, at the canonical paths `files`.
    pub(crate) fn verify_identity(
        &mut self,
        identity: &EvidenceIdentity,
        files: &SideFiles,
        since: u64,
    ) {
        for (side, file) in [&identity.a, &identity.b].into_iter().zip(files) {
            self.verify(side, file.as_ref(), since);
        }
    }

    /// Whether a file of `identity`, read at the canonical paths `files`,
    /// changed after the last read that verified it, is known to hold other
    /// bytes than the identity, or is no longer the file that its path
    /// names. Evidence without the canonical path of a side cannot be
    /// checked: it changed. `since` is the tick of a read that runs now: a
    /// report or a digest before it does not stop it. Ended evidence gives
    /// `0`.
    pub(crate) fn changed(
        &self,
        identity: &EvidenceIdentity,
        files: &SideFiles,
        since: u64,
    ) -> bool {
        [&identity.a, &identity.b]
            .into_iter()
            .zip(files)
            .any(|(side, file)| {
                file.as_ref().is_none_or(|file| {
                    self.side_changed(side.input.path(), file, since, |bytes| {
                        Bytes::of(side).same(bytes)
                    })
                })
            })
    }

    /// Whether the file at the canonical path `file` has a report that no
    /// read cleared.
    pub(crate) fn reported(&self, file: &WirePath) -> bool {
        self.files
            .iter()
            .any(|known| known.path == *file && known.changed > known.verified)
    }

    /// Whether Studio cannot say that the path `asked` names an unchanged
    /// file: the path named no file, the record cannot say which file it
    /// names, or that file has a report that no read cleared.
    pub(crate) fn path_reported(&self, asked: &WirePath) -> bool {
        let path = spelling(asked);
        self.spellings
            .iter()
            .find(|known| known.path == path)
            .is_some_and(|known| {
                known.changed > known.resolved
                    || known.names.as_ref().is_some_and(|names| {
                        names.value.as_ref().is_none_or(|file| self.reported(file))
                    })
            })
    }

    /// A trace check has a path and a full digest. Only newer reports
    /// can invalidate that check. A new pair check starts a new interval.
    pub(crate) fn trace_changed(
        &self,
        asked: &WirePath,
        file: &WirePath,
        expected: &studio_domain::trace::FileDigest,
        since: u64,
    ) -> bool {
        let path = spelling(asked);
        if self
            .spellings
            .iter()
            .find(|k| k.path == path)
            .is_some_and(|known| {
                known.changed > since
                    || known.names.as_ref().is_some_and(|names| {
                        names.ended > since && names.value.as_ref() != Some(file)
                    })
            })
        {
            return true;
        }
        self.files
            .iter()
            .find(|f| f.path == *file)
            .is_some_and(|f| {
                f.changed > since
                    || f.bytes.as_ref().is_some_and(|bytes| {
                        bytes.ended > since
                            && match &bytes.value {
                                Bytes::Size(len) => *len != expected.bytes,
                                Bytes::Digest(d) => {
                                    d.bytes != expected.bytes || d.sha256 != expected.sha256
                                }
                            }
                    })
            })
    }

    /// The tick at which the last read that verified the file at the
    /// canonical path `file` ended, and the size and modification time that
    /// it found.
    pub(crate) fn last_verification(&self, file: &WirePath) -> Option<(u64, SourceFingerprint)> {
        self.files
            .iter()
            .find(|known| known.path == *file)
            .and_then(|known| known.verification)
    }

    /// Check a completed document read against the latest path and content facts.
    pub(crate) fn document_changed(
        &self,
        asked: &WirePath,
        file: &WirePath,
        digest: &SourceDigest,
        since: u64,
    ) -> bool {
        self.side_changed(asked, file, since, |bytes| {
            Bytes::Digest(digest.clone()).same(bytes)
        })
    }

    /// A canvas refusal invalidates older evidence. It does not identify
    /// the bytes of a replacement or supersede a later verification.
    pub(crate) fn canvas_changed(
        &mut self,
        asked: &WirePath,
        expected: &WirePath,
        found: Option<&WirePath>,
        started: u64,
    ) {
        let changed = if found == Some(expected) {
            &mut self.file(expected).changed
        } else {
            // A missing or redirected alias says nothing about either file.
            &mut self.spelling_mut(asked).changed
        };
        *changed = (*changed).max(started);
    }

    fn side_changed(
        &self,
        asked: &WirePath,
        file: &WirePath,
        since: u64,
        holds: impl FnOnce(&Bytes) -> bool,
    ) -> bool {
        let path = spelling(asked);
        let renamed = self
            .spellings
            .iter()
            .find(|known| known.path == path)
            .is_some_and(|known| {
                known.changed > known.resolved.max(since)
                    || known.names.as_ref().is_some_and(|names| {
                        names.ended > since && names.value.as_ref() != Some(file)
                    })
            });
        renamed
            || self
                .files
                .iter()
                .find(|known| known.path == *file)
                .is_some_and(|known| {
                    known.changed > known.verified.max(since)
                        || known
                            .bytes
                            .as_ref()
                            .is_some_and(|bytes| bytes.ended > since && !holds(&bytes.value))
                })
    }
}

/// Adds a fact that a read `found` to what Studio `known`s. Each read
/// happened at some time in its window, so each side of the rule takes the
/// time that is safe for it:
///
/// - A read that started after the other read ended: its fact is what is
///   true now. A read that ended before the other started adds nothing.
/// - Two reads whose windows overlap and the same fact: it was true at some
///   time in each window, so the known window is the whole time of both. A
///   narrower window would let a later read with another fact that
///   overlaps only the wider one count as older. A size and a digest of
///   that size can be the same bytes, and the digest stays.
/// - Two reads whose windows overlap and other facts: Studio cannot tell
///   which came last. The fact is unknown until the end of the later
///   window (`changed`), so only a read that starts after it confirms it.
fn learn<T: Fact>(known: &mut Option<Known<T>>, changed: &mut u64, found: Known<T>) {
    let Some(old) = known else {
        *known = Some(found);
        return;
    };
    if found.started > old.ended {
        *known = Some(found);
        return;
    }
    if old.started > found.ended {
        return;
    }
    if old.value.same(&found.value) {
        old.started = old.started.min(found.started);
        old.ended = old.ended.max(found.ended);
        if old.value.weaker() {
            old.value = found.value;
        }
    } else {
        *changed = (*changed).max(old.ended).max(found.ended);
        if found.ended > old.ended {
            *known = Some(found);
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

    /// The canonical paths of the files of `identity`, read as they are
    /// spelled.
    fn real(identity: &EvidenceIdentity) -> SideFiles {
        [
            Some(identity.a.input.path().clone()),
            Some(identity.b.input.path().clone()),
        ]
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
    fn trace_checks_ignore_older_reports_and_require_a_new_check_after_a_change() {
        let mut files = ChangedFiles::default();
        let asked = path("result");
        let file = path("actual");
        let other = path("other");
        let original = digest("aa");
        let expected = studio_domain::trace::FileDigest {
            bytes: original.bytes,
            sha256: original.sha256.clone(),
        };
        files.observe(&asked, None, None, 0);
        let first = files.start();
        files.observe_digest(&asked, Some(&file), original, first);
        files.observe(&other, Some(&other), None, first);
        assert!(!files.trace_changed(&asked, &file, &expected, first));
        files.observe(&asked, Some(&file), Some(&file), 0);
        assert!(files.trace_changed(&asked, &file, &expected, first));
        let second = files.start();
        assert!(!files.trace_changed(&asked, &file, &expected, second));
        files.observe_digest(&path("alias"), Some(&file), digest("bb"), second);
        assert!(files.trace_changed(&asked, &file, &expected, second));
    }

    #[test]
    fn a_report_about_one_file_hides_all_evidence_that_used_it() {
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(
            &identity(GrainPolicy::Skip),
            &real(&identity(GrainPolicy::Skip)),
            read,
        );
        files.observe(
            &path("b.ivf"),
            Some(&path("b.ivf")),
            Some(&path("b.ivf")),
            0,
        );
        // The policy is not part of the file: both identities changed.
        assert!(files.changed(
            &identity(GrainPolicy::Skip),
            &real(&identity(GrainPolicy::Skip)),
            0
        ));
        assert!(files.changed(
            &identity(GrainPolicy::Apply),
            &real(&identity(GrainPolicy::Apply)),
            0
        ));
        let mut other = identity(GrainPolicy::Skip);
        other.b = input("c.ivf", "cc");
        assert!(!files.changed(&other, &real(&other), 0));
    }

    #[test]
    fn only_a_read_that_started_after_the_report_clears_it() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let early = files.start();
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        // A read that started before the report cannot clear it.
        files.verify_identity(&evidence, &real(&evidence), early);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let late = files.start();
        files.verify_identity(&evidence, &real(&evidence), late);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        // A report after the read stays.
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        assert!(files.changed(&evidence, &real(&evidence), 0));
        // An earlier read that ends after a later one changes nothing.
        files.verify_identity(&evidence, &real(&evidence), early);
        assert!(files.changed(&evidence, &real(&evidence), 0));
    }

    #[test]
    fn a_running_read_is_stopped_only_by_a_report_after_its_start() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        let read = files.start();
        assert!(files.changed(&evidence, &real(&evidence), 0));
        assert!(!files.changed(&evidence, &real(&evidence), read));
        files.observe(
            &path("b.ivf"),
            Some(&path("b.ivf")),
            Some(&path("b.ivf")),
            0,
        );
        assert!(files.changed(&evidence, &real(&evidence), read));
    }

    #[test]
    fn a_later_read_of_the_same_file_invalidates_the_old_canvas_digest() {
        let mut files = ChangedFiles::default();
        let file = path("atlas.obu");
        let other = path("copy.obu");
        for (asked, sha) in [(&file, "aa"), (&other, "ff")] {
            let tick = files.start();
            files.observe_digest(asked, Some(&file), digest(sha), tick);
        }
        assert!(!files.reported(&file));
        assert!(files.document_changed(&file, &file, &digest("aa"), 0));
        assert!(!files.document_changed(&other, &file, &digest("ff"), 0));
        let tick = files.start();
        files.resolved(&other, Some(&other), tick);
        assert!(files.document_changed(&other, &file, &digest("ff"), 0));
        assert!(!files.document_changed(&file, &file, &digest("ff"), 0));
    }

    #[test]
    fn late_canvas_failures_do_not_revoke_newer_stream_and_trace_checks() {
        let file = path("a.ivf");
        let evidence = identity(GrainPolicy::Skip);
        let trace = studio_domain::trace::FileDigest {
            bytes: 100,
            sha256: "aa".repeat(32),
        };
        for found in [None, Some(&file), Some(&path("other.ivf"))] {
            let mut files = ChangedFiles::default();
            let canvas = files.start();
            let newer = files.start();
            files.verify_identity(&evidence, &real(&evidence), newer);
            files.canvas_changed(&file, &file, found, canvas);
            assert!(!files.changed(&evidence, &real(&evidence), 0));
            assert!(!files.trace_changed(&file, &file, &trace, newer));
            let later = files.start();
            files.canvas_changed(&file, &file, found, later);
            assert!(files.changed(&evidence, &real(&evidence), 0));
            assert!(files.trace_changed(&file, &file, &trace, newer));
            assert!(files.document_changed(&file, &file, &digest("aa"), newer));
            let reopened = files.start();
            files.observe_digest(&file, Some(&file), digest("aa"), reopened);
            assert!(!files.document_changed(&file, &file, &digest("aa"), reopened));
        }
    }

    #[test]
    fn a_digest_that_a_reader_found_counts_only_after_the_last_verification() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        // An old reading of another digest. A later read verified the file.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), tick);
        let read = files.start();
        files.verify_identity(&evidence, &real(&evidence), read);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        // The same digest after the read is no change.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("aa"), tick);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), tick);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let again = files.start();
        files.verify_identity(&evidence, &real(&evidence), again);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
    }

    #[test]
    fn a_read_that_verified_other_bytes_keeps_the_evidence_blocked() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let mut other = identity(GrainPolicy::Skip);
        other.a = input("a.ivf", "ff");
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), tick);
        let read = files.start();
        files.verify_identity(&other, &real(&other), read);
        assert!(!files.changed(&other, &real(&other), 0));
        // The file holds the bytes of `other`, not those of the evidence.
        assert!(files.changed(&evidence, &real(&evidence), 0));
        // A read that verifies the bytes of the evidence gives it back.
        let again = files.start();
        files.verify_identity(&evidence, &real(&evidence), again);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        assert!(files.changed(&other, &real(&other), 0));
    }

    #[test]
    fn a_digest_of_another_size_changes_a_side_without_a_digest() {
        let mut files = ChangedFiles::default();
        let mut evidence = identity(GrainPolicy::Skip);
        evidence.a.digest = None;
        // The size of the side is all that Studio knows of its bytes.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), tick);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        let tick = files.start();
        files.observe_digest(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            SourceDigest {
                sha256: "ff".repeat(32),
                bytes: 120,
            },
            tick,
        );
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let read = files.start();
        files.verify_identity(&evidence, &real(&evidence), read);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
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
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ee"), tick);
        let mut verified = identity(GrainPolicy::Skip);
        verified.a = sized(100);
        let read = files.start();
        files.verify_identity(&verified, &real(&verified), read);
        assert!(!files.changed(&verified, &real(&verified), 0));
        // Digest evidence of another size is other bytes.
        assert!(files.changed(&larger, &real(&larger), 0));
        // Digest evidence of the verified size can be these bytes.
        assert!(!files.changed(
            &identity(GrainPolicy::Skip),
            &real(&identity(GrainPolicy::Skip)),
            0
        ));
        // A side without a digest of another size is other bytes too.
        let mut other = identity(GrainPolicy::Skip);
        other.a = sized(120);
        assert!(files.changed(&other, &real(&other), 0));
        // A read that verifies the larger bytes gives their evidence back.
        let again = files.start();
        files.verify_identity(&larger, &real(&larger), again);
        assert!(!files.changed(&larger, &real(&larger), 0));
        assert!(files.changed(&verified, &real(&verified), 0));
    }

    #[test]
    fn a_later_digest_of_the_bytes_of_the_evidence_gives_it_back() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let mut older = identity(GrainPolicy::Skip);
        older.a = input("a.ivf", "ff");
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), tick);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        assert!(
            !files.changed(&older, &real(&older), 0),
            "made from the bytes of the file now"
        );
        // The file holds the bytes of the evidence again.
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("aa"), tick);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        assert!(files.changed(&older, &real(&older), 0));
        // A report that the file changed is not a digest: it stays.
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        let tick = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("aa"), tick);
        assert!(files.changed(&evidence, &real(&evidence), 0));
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
        files.verify_identity(&evidence, &real(&evidence), read);
        // The file changed after the verification and the queued read found it.
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), analyze);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        assert!(
            files.changed(&evidence, &real(&evidence), read),
            "it stops the read too"
        );
        // Only a read that started after the end verifies the file again.
        files.verify_identity(&evidence, &real(&evidence), read);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let again = files.start();
        files.verify_identity(&evidence, &real(&evidence), again);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
        // Other bytes from a read that started after the last end hide the
        // evidence, and nothing is unsure: their own evidence applies.
        let later = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), later);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let mut other = identity(GrainPolicy::Skip);
        other.a = input("a.ivf", "ff");
        assert!(!files.changed(&other, &real(&other), 0));
    }

    /// Review of #383: the known bytes found again confirm them only from
    /// the start of the read. They never clear a report while the read ran,
    /// and they do not give back evidence when other bytes came during it.
    #[test]
    fn a_digest_of_the_known_bytes_confirms_them_only_from_its_start() {
        let mut files = ChangedFiles::default();
        let evidence = identity(GrainPolicy::Skip);
        let read = files.start();
        files.verify_identity(&evidence, &real(&evidence), read);
        let analyze = files.start();
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("aa"), analyze);
        assert!(
            files.changed(&evidence, &real(&evidence), 0),
            "the report while it ran stays"
        );

        // Other bytes that another read found while this read ran: Studio
        // cannot tell which came last.
        let mut files = ChangedFiles::default();
        let analyze = files.start();
        let other = files.start();
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), other);
        files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("aa"), analyze);
        assert!(files.changed(&evidence, &real(&evidence), 0));
        let mut changed = identity(GrainPolicy::Skip);
        changed.a = input("a.ivf", "ff");
        assert!(files.changed(&changed, &real(&changed), 0));
        let again = files.start();
        files.verify_identity(&evidence, &real(&evidence), again);
        assert!(!files.changed(&evidence, &real(&evidence), 0));
    }

    /// Evidence of `a.ivf`, spelled `asked` and read at the canonical path
    /// `file`, with the digest of `sha`.
    fn spelled(asked: &str, file: &str, sha: &str) -> (EvidenceIdentity, SideFiles) {
        let mut evidence = identity(GrainPolicy::Skip);
        evidence.a.input = DescribeInput::Stream {
            path: WirePath::Utf8(asked.into()),
            selection: LayerDecodeSelection::Default,
        };
        evidence.a.digest = Some(digest(sha));
        let files = [
            Some(WirePath::Utf8(file.into())),
            Some(evidence.b.input.path().clone()),
        ];
        (evidence, files)
    }

    /// Item of #387: two spellings of one file are one file. A report
    /// under one spelling hides the evidence that a read verified under
    /// the other, and a read under one spelling verifies it again.
    #[test]
    fn two_spellings_of_one_file_are_one_file() {
        let canonical = WirePath::Utf8("/data/a.ivf".into());
        let (linked, linked_files) = spelled("/media/link.ivf", "/data/a.ivf", "aa");
        let (direct, direct_files) = spelled("/media/../data/a.ivf", "/data/a.ivf", "aa");
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(&linked, &linked_files, read);
        assert!(!files.changed(&linked, &linked_files, 0));
        files.observe(direct.a.input.path(), Some(&canonical), Some(&canonical), 0);
        assert!(files.changed(&linked, &linked_files, 0), "one file");
        assert!(files.path_reported(linked.a.input.path()));
        let read = files.start();
        files.verify_identity(&direct, &direct_files, read);
        assert!(!files.changed(&linked, &linked_files, 0));
        assert!(!files.changed(&direct, &direct_files, 0));
        assert_eq!(files.files.len(), 2, "a.ivf and b.ivf");
        // A digest of other bytes under one spelling is about the file too.
        let tick = files.start();
        files.observe_digest(direct.a.input.path(), Some(&canonical), digest("ff"), tick);
        assert!(files.changed(&linked, &linked_files, 0));
    }

    /// Item of #387: a report about one file never applies to another file,
    /// also when Studio asked for both by one path at other times.
    #[test]
    fn a_report_on_one_file_never_applies_to_another_file() {
        let (first, first_files) = spelled("/media/link.ivf", "/data/a.ivf", "aa");
        let (other, other_files) = spelled("/media/other.ivf", "/data/c.ivf", "aa");
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(&first, &first_files, read);
        files.verify_identity(&other, &other_files, read);
        let c = WirePath::Utf8("/data/c.ivf".into());
        files.observe(other.a.input.path(), Some(&c), Some(&c), 0);
        assert!(files.changed(&other, &other_files, 0));
        assert!(!files.changed(&first, &first_files, 0));
        assert!(!files.reported(&WirePath::Utf8("/data/a.ivf".into())));

        // A reader of the evidence of the link found that the link names
        // c.ivf now, which is not the file of the evidence. That is no
        // report about c.ivf, whose evidence under its own path applies.
        let mut files = ChangedFiles::default();
        let (direct, direct_files) = spelled("/data/c.ivf", "/data/c.ivf", "aa");
        let read = files.start();
        files.verify_identity(&first, &first_files, read);
        files.verify_identity(&direct, &direct_files, read);
        files.observe(first.a.input.path(), Some(&c), first_files[0].as_ref(), 0);
        assert!(files.changed(&first, &first_files, 0), "the link moved");
        assert!(!files.changed(&direct, &direct_files, 0));
        assert!(!files.reported(&c));
        assert!(!files.reported(&WirePath::Utf8("/data/a.ivf".into())));

        // A reader without an expected file: the file that the record last
        // knew at the path decides. The link named a.ivf, so a report that
        // found c.ivf there is no report about c.ivf.
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(&first, &first_files, read);
        files.verify_identity(&direct, &direct_files, read);
        files.observe(first.a.input.path(), Some(&c), None, 0);
        assert!(!files.reported(&c));
        assert!(!files.changed(&direct, &direct_files, 0));
        // A path that the record never resolved: the file that the reader
        // opened is the only file that the report can be about.
        files.observe(&WirePath::Utf8("/media/new.ivf".into()), Some(&c), None, 0);
        assert!(files.reported(&c));
    }

    /// Item of #387: a link that moves to another file between two reads
    /// gives two files. The evidence of the first file applies to that
    /// file under another spelling, but not to the link, which names the
    /// other file now. A report about the new file does not reach the old.
    #[test]
    fn a_link_moved_between_two_reads_gives_two_files() {
        let (old, old_files) = spelled("/media/link.ivf", "/data/a.ivf", "aa");
        let (direct, direct_files) = spelled("/data/a.ivf", "/data/a.ivf", "aa");
        let (new, new_files) = spelled("/media/link.ivf", "/data/c.ivf", "aa");
        let mut files = ChangedFiles::default();
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        files.verify_identity(&direct, &direct_files, read);
        let read = files.start();
        files.verify_identity(&new, &new_files, read);
        assert_eq!(files.files.len(), 3, "a.ivf, c.ivf and b.ivf");
        assert!(files.changed(&old, &old_files, 0), "the link names c.ivf");
        assert!(!files.changed(&new, &new_files, 0));
        assert!(!files.changed(&direct, &direct_files, 0));
        // The record knows that the link named c.ivf at the last read.
        let c = WirePath::Utf8("/data/c.ivf".into());
        files.observe(new.a.input.path(), Some(&c), None, 0);
        assert!(files.changed(&new, &new_files, 0));
        assert!(
            !files.changed(&direct, &direct_files, 0),
            "a.ivf did not change"
        );
        // A read that found the link on a.ivf again gives its evidence back.
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        assert!(!files.changed(&old, &old_files, 0));
        assert!(files.changed(&new, &new_files, 0));
    }

    /// Item of #387: two reads at the same time that found two files for
    /// one path: Studio cannot tell which came last. A read that did not
    /// resolve the path, or found that it names no file, hides the evidence
    /// of the path too. Only a read that starts later gives it back.
    #[test]
    fn a_path_that_names_an_unknown_file_hides_its_evidence() {
        let (old, old_files) = spelled("/media/link.ivf", "/data/a.ivf", "aa");
        let (new, new_files) = spelled("/media/link.ivf", "/data/c.ivf", "aa");
        let mut files = ChangedFiles::default();
        let early = files.start();
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        // A read sent before the verification found the other file, which
        // is not the file of its evidence.
        files.observe(
            old.a.input.path(),
            new_files[0].as_ref(),
            old_files[0].as_ref(),
            early,
        );
        assert!(files.changed(&old, &old_files, 0));
        assert!(files.changed(&new, &new_files, 0));
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        assert!(!files.changed(&old, &old_files, 0));
        // A report without a canonical path.
        files.observe(old.a.input.path(), None, old_files[0].as_ref(), 0);
        assert!(files.changed(&old, &old_files, 0));
        assert!(files.path_reported(old.a.input.path()));
        assert!(!files.reported(&WirePath::Utf8("/data/a.ivf".into())));
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        assert!(!files.changed(&old, &old_files, 0));
        // A path that names no file.
        let check = files.start();
        files.resolved(old.a.input.path(), None, check);
        assert!(files.changed(&old, &old_files, 0));
        assert!(files.path_reported(old.a.input.path()));
        // Evidence without a canonical path cannot be checked.
        let read = files.start();
        files.verify_identity(&old, &old_files, read);
        assert!(!files.changed(&old, &old_files, 0));
        assert!(files.changed(&old, &[None, old_files[1].clone()], 0));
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
            files.observe_digest(&path("a.ivf"), Some(&path("a.ivf")), digest("ff"), analyze);
            files.verify(&verified.a, Some(verified.a.input.path()), compare);
            assert!(
                files.changed(&verified, &real(&verified), 0),
                "{analyze_first}"
            );
            assert!(files.changed(&other, &real(&other), 0), "{analyze_first}");
            let later = files.start();
            files.verify(&verified.a, Some(verified.a.input.path()), later);
            assert!(
                !files.changed(&verified, &real(&verified), 0),
                "{analyze_first}"
            );
            assert!(files.changed(&other, &real(&other), 0), "{analyze_first}");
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
                &mut file.bytes,
                &mut file.changed,
                Known {
                    started,
                    ended,
                    value: bytes,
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
        files.observe(
            &path("a.ivf"),
            Some(&path("a.ivf")),
            Some(&path("a.ivf")),
            0,
        );
        assert!(files.take_dirty() && !files.take_dirty());
        files.verify_identity(
            &identity(GrainPolicy::Skip),
            &real(&identity(GrainPolicy::Skip)),
            read,
        );
        assert!(files.take_dirty());
    }
}
