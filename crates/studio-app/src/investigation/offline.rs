// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A single offline document. Studio reads only the inert JSON footer.
//! The body is a human record, never input to a decoder or a web view.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

use ring::digest;
use serde::{Deserialize, Serialize};
use studio_domain::analysis::SourceDigest;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SamplePoint};
use studio_domain::validation::Finding;

use super::{FileError, MAX_FILE_BYTES, MAX_NOTES, Record, clean, file, task_result};
use crate::analysis::Analysis;
use crate::preview::Preview;
use crate::publish::{Saved, new_file};

mod crop;
mod scope;
pub(crate) use scope::ScopeLocation;

const SCHEMA: u32 = 3;

fn report_schema(locator: Option<&Locator>) -> u32 {
    if locator.is_some_and(|l| l.scope.is_some()) {
        SCHEMA
    } else if locator.is_some_and(|l| l.operation.is_some()) {
        2
    } else {
        1
    }
}
const HEADER: &str = r#"<!doctype html>
<html lang="en"><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'">
<title>Splot Studio evidence</title>
<pre>"#;
const FOOTER: &str = "\n<template id=\"splot-evidence\">";
const END: &str = "</template></html>\n";

/// Machine navigation carries no path, URL, sample value or diagnostic text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locator {
    /// Complete Analyze source identity.
    pub source: SourceDigest,
    /// The decoder revision of the selection.
    pub codec: String,
    /// The selected element's file byte.
    pub offset: Option<u64>,
    /// Native emission index and hash of the complete finding.
    pub finding: Option<(usize, String)>,
    /// Location of a completed native read.
    pub(crate) sample: Option<SampleLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operation: Option<Box<crate::analysis::SavedOperation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<Box<ScopeLocation>>,
}

/// Coordinates for a fresh read of a visible plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleLocation {
    /// Zero-based output ordinal.
    pub output: u64,
    /// Plane and zero-based sample coordinates.
    pub point: SamplePoint,
    /// Film grain policy.
    pub grain: GrainPolicy,
    /// Operating point of the output.
    pub selection: LayerDecodeSelection,
}

impl Locator {
    pub(crate) fn replayable_operation(&self) -> Option<&crate::analysis::SavedOperation> {
        self.operation
            .as_deref()
            .filter(|op| op.compatible(Some(&self.codec)))
    }

    pub(crate) fn same_target(&self, other: &Self, action: Visit) -> bool {
        self.source == other.source
            && self.codec == other.codec
            && match action {
                Visit::Relink => true,
                Visit::Finding => self.finding == other.finding,
                Visit::Element => {
                    self.offset == other.offset
                        && self.replayable_operation() == other.replayable_operation()
                }
                Visit::Sample => self.sample == other.sample,
                Visit::Scope => self.scope == other.scope,
            }
    }

    fn check(&self) -> Result<(), FileError> {
        if !file::valid_digest(&self.source)
            || !task_result::valid_revision(&self.codec)
            || self
                .scope
                .as_ref()
                .is_some_and(|scope| !scope.valid(self.source.bytes))
            || self.operation.as_ref().is_some_and(|op| {
                op.codec != self.codec || self.offset.is_none_or(|o| !op.valid(o))
            })
            || self
                .offset
                .is_some_and(|offset| offset >= self.source.bytes)
            || self.finding.as_ref().is_some_and(|(_, hash)| {
                hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(FileError::Limit("an invalid evidence locator"));
        }
        Ok(())
    }

    /// Check the full finding again before selecting its emission index.
    #[must_use]
    pub fn matches_finding(&self, index: usize, finding: &Finding) -> bool {
        self.finding.as_ref().is_some_and(|(saved, hash)| {
            *saved == index
                && serde_json::to_vec(finding).is_ok_and(|bytes| sha256(&bytes) == *hash)
        })
    }
}

/// Read-only report data. An unsupported schema retains only human notes.
#[derive(Debug)]
pub struct Opened {
    /// Redacted notes, separate from the current investigation.
    pub notes: String,
    /// Report schema.
    pub schema: u32,
    locator: Option<Locator>,
}

impl Opened {
    /// The identity to check against a local file.
    #[must_use]
    pub fn source(&self) -> Option<&SourceDigest> {
        self.locator.as_ref().map(|locator| &locator.source)
    }

    /// Match the source identity only. All positions are requests for fresh reads.
    ///
    /// # Errors
    /// Explains why the selection is unavailable. The notes remain readable.
    pub fn for_source(
        &self,
        source: Option<&SourceDigest>,
        codec: Option<&str>,
    ) -> Result<&Locator, &'static str> {
        if !(1..=SCHEMA).contains(&self.schema) {
            return Err("Studio cannot use this report schema. Only the notes are available.");
        }
        let locator = self
            .locator
            .as_ref()
            .ok_or("The report has no verified Analyze selection.")?;
        if Some(locator.codec.as_str()) != codec {
            return Err(
                "The codec is unknown or differs from the report. Studio cannot select the evidence.",
            );
        }
        if source != Some(&locator.source) {
            return Err(
                "Open the matching stream in Analyze. Studio must verify its length and SHA-256.",
            );
        }
        Ok(locator)
    }

    /// Return coordinates only after the viewer reads this exact sample.
    /// The inspector checks the output and plane bounds before it reads.
    #[must_use]
    pub fn verified_sample(
        &self,
        doc: &crate::analysis::Document,
        preview: &Preview,
        codec: Option<&str>,
    ) -> Option<SampleLocation> {
        let request = self.for_source(doc.digest(), codec).ok()?.sample?;
        let (output, point, grain, _, _) = preview.report_sample(doc)?;
        (request.output == output
            && request.point == point
            && request.grain == grain
            && request.selection == doc.layer_decode_selection())
        .then_some(request)
    }
}

#[derive(Deserialize)]
struct Header {
    schema: u32,
    notes: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    schema: u32,
    notes: String,
    locator: Option<Locator>,
    checksum: String,
}

/// An immutable snapshot for preview and publication.
#[derive(Debug)]
pub struct Report {
    pub(crate) crop: Option<crop::Crop>,
    pub(crate) html_fits: bool,
    pub(crate) crop_fits: bool,
    text: String,
    lines: Lines,
    notes: String,
    locator: Option<Locator>,
}

/// The lines of a report that the preview shows at once. A text field with all
/// lines of a long report makes the window slow.
const PAGE_LINES: usize = 500;

/// Finds the lines of a text again without another read of all of it.
#[derive(Debug, Default)]
struct Lines {
    total: usize,
    /// Where each page after the first one starts.
    pages: Vec<usize>,
}

impl Lines {
    fn new(text: &str) -> Self {
        let mut total = 0;
        let mut pages = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            if total > 0 && total % PAGE_LINES == 0 {
                pages.push(start);
            }
            total += 1;
            start += line.len();
        }
        Self { total, pages }
    }
}

impl Report {
    pub(crate) fn capture(
        mut text: String,
        record: &Record,
        analysis: &Analysis,
        preview: &Preview,
        codec: Option<&str>,
        mut locator: Option<Locator>,
    ) -> Result<Self, FileError> {
        let notes = redact_notes(&record.notes);
        if record.notes.chars().count() > MAX_NOTES || notes.chars().count() > MAX_NOTES {
            return Err(FileError::Limit("too many note characters"));
        }
        if locator.is_none()
            && let Some(doc) = analysis.shown()
        {
            let _ = writeln!(
                text,
                "Selected stream SHA-256: {}",
                doc.digest().map_or("unavailable", |d| &d.sha256)
            );
            let mut finding = None;
            if let Some((index, item)) = doc.evidence.selected_finding() {
                finding = Some((index, sha256(&serde_json::to_vec(item)?)));
            }
            let scope = scope::capture(&mut text, doc, preview)?;
            let sample = preview
                .report_sample(doc)
                .map(|(output, point, grain, depth, value)| {
                    let selection = doc.layer_decode_selection();
                    let _ = writeln!(
                        text,
                        "Native {depth}-bit sample. Output index {output} (from zero), {:?} ({}, {}) = {value}. \
                     Film grain {grain:?}. Layers {selection:?}.",
                        point.plane, point.x, point.y
                    );
                    SampleLocation {
                        output,
                        point,
                        grain,
                        selection,
                    }
                });
            if let Some(entropy) = crate::render::entropy::report_selection(analysis) {
                let _ = writeln!(text, "{entropy}");
            } else {
                text.push_str("Entropy: no current capture.\n");
            }
            if let Some(operation) = crate::render::stages::report_selection(doc) {
                let _ = writeln!(text, "{operation}");
            }
            let operation = doc.saved_operation();
            let offset = operation
                .as_ref()
                .map(|op| op.frame.coded_offset)
                .or_else(|| doc.place().map(|place| place.offset));
            let codec = operation.as_ref().map(|op| op.codec.as_str()).or(codec);
            if let Some(byte) = offset {
                let _ = writeln!(text, "Selected element at file byte {byte}.");
            }
            if let (Some(source), Some(codec)) = (doc.digest(), codec)
                && (offset.is_some() || sample.is_some() || finding.is_some() || scope.is_some())
            {
                locator = Some(Locator {
                    source: source.clone(),
                    codec: codec.to_owned(),
                    offset,
                    finding,
                    sample,
                    scope,
                    operation,
                });
            }
        }
        let _ = writeln!(
            text,
            "\nOffline report schema {}. Studio build {}.",
            report_schema(locator.as_ref()),
            crate::BUILD_COMMIT.unwrap_or("unrecorded")
        );
        if let Some(locator) = &locator {
            locator.check()?;
        }
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(FileError::SaveSize);
        }
        let crop = locator
            .as_ref()
            .and_then(|l| l.sample)
            .and_then(|s| crop::Crop::capture(preview, s));
        let mut report = Self {
            crop,
            lines: Lines::new(&text),
            text,
            notes,
            locator,
            html_fits: false,
            crop_fits: false,
        };
        report.check_size()?;
        Ok(report)
    }

    // The checksum always has 64 ASCII characters. Count the escaped body
    // without building a second copy of the report on the window thread.
    fn check_size(&mut self) -> Result<(), FileError> {
        let escaped: usize = self
            .text
            .bytes()
            .map(|b| match b {
                b'&' => 5,
                b'<' | b'>' => 4,
                _ => 1,
            })
            .sum();
        let size = HEADER.len()
            + escaped
            + "</pre>".len()
            + FOOTER.len()
            + self.footer("0".repeat(64))?.len()
            + END.len();
        self.html_fits = size as u64 <= MAX_FILE_BYTES;
        self.crop_fits = self.html_fits
            && self.crop.as_ref().is_some_and(|crop| {
                let mut figure = String::new();
                crop.append(&mut figure);
                (size + figure.len()) as u64 <= MAX_FILE_BYTES
            });
        Ok(())
    }

    /// All visible text before HTML escaping.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The page of the text that has `line`, or the last page, and its lines.
    pub(crate) fn page(&self, line: usize) -> (&str, Range<usize>) {
        let page = (line / PAGE_LINES).min(self.lines.pages.len());
        let start = page.checked_sub(1).map_or(0, |at| self.lines.pages[at]);
        let end = self.lines.pages.get(page).copied();
        let first = page * PAGE_LINES;
        (
            &self.text[start..end.unwrap_or(self.text.len())],
            first..self.lines.total.min(first + PAGE_LINES),
        )
    }

    pub(crate) const fn lines(&self) -> usize {
        self.lines.total
    }

    /// Write one self-contained HTML file. Never replace an existing file.
    ///
    /// # Errors
    /// Returns an error for an invalid path, a size limit or an output failure.
    pub fn save(
        &self,
        path: &Path,
        staging: Option<&crate::journal::Staging>,
    ) -> Result<Saved, FileError> {
        self.publish(path, staging, false)
    }

    /// Save the report with the specific crop that the user approved.
    ///
    /// # Errors
    /// Fails if no crop is available or the file cannot be published.
    pub fn save_with_crop(
        &self,
        path: &Path,
        staging: Option<&crate::journal::Staging>,
    ) -> Result<Saved, FileError> {
        self.publish(path, staging, true)
    }

    fn publish(
        &self,
        path: &Path,
        staging: Option<&crate::journal::Staging>,
        include_crop: bool,
    ) -> Result<Saved, FileError> {
        if !file::plain_local(path) {
            return Err(FileError::Limit("an invalid report destination"));
        }
        let mut html = String::from(HEADER);
        html.push_str(&escape(&self.text));
        html.push_str("</pre>");
        if include_crop {
            self.crop
                .as_ref()
                .ok_or(FileError::Limit("no current picture crop"))?
                .append(&mut html);
        }
        let checksum = checksum(&html, &self.notes, self.locator.as_ref())?;
        html.push_str(FOOTER);
        html.push_str(&self.footer(checksum)?);
        html.push_str(END);
        if html.len() as u64 > MAX_FILE_BYTES {
            return Err(FileError::SaveSize);
        }
        Ok(new_file(path, html.as_bytes(), staging)?)
    }
    fn footer(&self, checksum: String) -> Result<String, FileError> {
        let footer = Footer {
            schema: report_schema(self.locator.as_ref()),
            notes: self.notes.clone(),
            locator: self.locator.clone(),
            checksum,
        };
        Ok(serde_json::to_string(&footer)?
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e"))
    }
}

/// Read the footer without opening media or interpreting markup.
///
/// # Errors
/// Returns an error for an oversized, malformed or incomplete report.
pub fn load(path: &Path) -> Result<Opened, FileError> {
    let bytes = file::read_bounded(path, MAX_FILE_BYTES)?;
    parse(&bytes)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn is_report(bytes: &[u8]) -> bool {
    bytes.starts_with(b"<!doctype html>")
}

pub(super) fn parse(bytes: &[u8]) -> Result<Opened, FileError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FileError::Size);
    }
    let invalid = || FileError::Limit("an invalid offline report");
    let (body, json) = std::str::from_utf8(bytes)
        .ok()
        .filter(|html| html.starts_with(HEADER))
        .and_then(|html| html.strip_suffix(END))
        .and_then(|html| html.split_once(FOOTER))
        .ok_or_else(invalid)?;
    let Header { schema, notes } = serde_json::from_str(json)?;
    if notes.chars().count() > MAX_NOTES {
        return Err(FileError::Limit("too many note characters"));
    }
    let locator = if (1..=SCHEMA).contains(&schema) {
        let footer: Footer = serde_json::from_str(json)?;
        if schema < report_schema(footer.locator.as_ref()) {
            return Err(invalid());
        }
        if checksum(body, &notes, footer.locator.as_ref())? != footer.checksum {
            return Err(invalid());
        }
        if let Some(locator) = &footer.locator {
            locator.check()?;
        }
        footer.locator
    } else {
        None
    };
    Ok(Opened {
        notes: clean(&notes, MAX_NOTES, true),
        schema,
        locator,
    })
}

// Detect accidental edits to either part. A checksum cannot prove authorship.
fn checksum(body: &str, notes: &str, locator: Option<&Locator>) -> Result<String, FileError> {
    Ok(sha256(&serde_json::to_vec(&(body, notes, locator))?))
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(64);
    for byte in digest::digest(&digest::SHA256, bytes).as_ref() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

// A path can include spaces. Suppress the rest of that line rather than
// exposing a directory or a private file name after the first space.
pub(super) fn redact_notes(text: &str) -> String {
    redact(text, true)
}

pub(super) fn redact(text: &str, free_text: bool) -> String {
    let mut result = String::new();
    for line in text.split_inclusive('\n') {
        let path = line.char_indices().find(|&(i, c)| {
            c == '\\' || (c == '/' && (free_text || !line[..i].ends_with(char::is_alphanumeric)))
        });
        if let Some((i, _)) = path {
            let start = if free_text {
                line[..i].rfind(char::is_whitespace).map_or(0, |space| {
                    space + line[space..].chars().next().map_or(0, char::len_utf8)
                })
            } else {
                i
            };
            result.push_str(&line[..start]);
            result.push_str("[path]");
            if line.ends_with('\n') {
                result.push('\n');
            }
        } else {
            result.push_str(line);
        }
    }
    result
}

/// The format and consent of one report export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// A text file without a picture.
    Text,
    /// An offline report with an optional rendered crop.
    Html {
        /// Include only the reviewed crop.
        crop: bool,
    },
}

impl Format {
    /// Publish the snapshot on the file task thread.
    ///
    /// # Errors
    /// Returns an error when the destination or report is invalid or publication fails.
    pub fn save(
        self,
        report: &Report,
        path: &Path,
        staging: Option<&crate::journal::Staging>,
    ) -> Result<Saved, FileError> {
        match self {
            Self::Text => Ok(new_file(path, report.text().as_bytes(), staging)?),
            Self::Html { crop: false } => report.save(path, staging),
            Self::Html { crop: true } => report.save_with_crop(path, staging),
        }
    }
}

/// A user request to visit a report selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visit {
    /// Open the source in Analyze.
    Relink,
    /// Select an element by file offset.
    Element,
    /// Select a finding from a local validation.
    Finding,
    /// Request a new read of a native sample.
    Sample,
    /// Repeat a native measurement and compare its evidence.
    Scope,
}

/// A navigation request bound to the selected report evidence and the local path.
#[derive(Debug)]
pub struct Check {
    pub(crate) action: Visit,
    pub(crate) path: std::path::PathBuf,
    pub(crate) locator: Box<Locator>,
}

/// A request whose local file matched the expected SHA-256.
#[derive(Debug)]
pub struct Checked(Check);

impl Check {
    /// Check the entire file on a worker thread.
    ///
    /// # Errors
    /// Returns the reason the source is unavailable or different.
    pub fn run(self, cancel: &dyn Fn() -> bool) -> Result<Checked, super::RelinkError> {
        super::verify_source(&self.path, &self.locator.source, cancel)?;
        Ok(Checked(self))
    }
}

impl Checked {
    pub(crate) fn request(self) -> Check {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::Scratch;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn stable_footer_and_bounded_untrusted_input() -> TestResult {
        let dir = Scratch::new("c06-evidence-report");
        let path = dir.path("report.html");
        let source = SourceDigest {
            sha256: sha256(b"abc"),
            bytes: 3,
        };
        let report = Report {
            crop: None,
            html_fits: true,
            crop_fits: false,
            text: "<img src='https://invalid'> & </pre>".into(),
            lines: Lines::default(),
            notes: "my </template> note".into(),
            locator: Some(Locator {
                source: source.clone(),
                codec: "a".repeat(40),
                offset: Some(1),
                finding: None,
                sample: None,
                scope: None,
                operation: None,
            }),
        };
        report.save(&path, None)?;
        report.save(&dir.path("second.html"), None)?;
        let html = fs::read_to_string(&path)?;
        assert_eq!(html, fs::read_to_string(dir.path("second.html"))?);
        assert!(report.save(&path, None).is_err());
        assert_eq!(html, fs::read_to_string(&path)?);
        assert!(html.contains("&lt;img src='https://invalid'&gt; &amp; &lt;/pre&gt;"));
        assert_eq!(html.matches("</template>").count(), 1);
        assert_eq!(load(&path)?.notes, report.notes);
        let mut changed = source;
        changed.sha256 = sha256(b"xyz");
        assert!(
            load(&path)?
                .for_source(Some(&changed), Some(&"a".repeat(40)))
                .is_err()
        );
        let older = parse(html.as_bytes())?;
        assert_eq!(older.schema, 1);
        assert_eq!(older.source(), report.locator.as_ref().map(|l| &l.source));
        let newer = parse(html.replace("\"schema\":1", "\"schema\":4").as_bytes())?;
        assert_eq!(newer.notes, report.notes);
        assert!(newer.source().is_none());
        assert!(newer.for_source(None, None).is_err());
        for malformed in [
            html.replace("\"offset\":1", "\"offset\":3"),
            html.replace("\"offset\":1", "\"offset\":1,\"path\":\"../media\""),
            html.replace("my ", &"x".repeat(MAX_NOTES + 1)),
            html.replace("&lt;img", "<img"),
            html.replace(END, ""),
        ] {
            assert!(parse(malformed.as_bytes()).is_err());
        }
        assert!(report.save(&dir.path("../escape.html"), None).is_err());
        assert!(report.save(&dir.path("missing/report.html"), None).is_err());
        let huge = dir.path("huge.html");
        fs::File::create(&huge)?.set_len(MAX_FILE_BYTES + 1)?;
        assert!(matches!(load(&huge), Err(FileError::Size)));
        Ok(())
    }

    #[test]
    fn the_pages_of_a_preview_have_all_its_text() -> TestResult {
        for lines in [1, PAGE_LINES - 3, 3 * PAGE_LINES] {
            let report = Report::capture(
                "é\n".repeat(lines),
                &Record::default(),
                &Analysis::new(),
                &Preview::new(),
                None,
                None,
            )?;
            let mut text = String::new();
            let mut line = 0;
            while line < report.lines() {
                let (part, shown) = report.page(line);
                assert_eq!((shown.start, shown.len()), (line, part.lines().count()));
                assert_eq!(report.page(shown.end - 1).1, shown);
                text.push_str(part);
                line = shown.end;
            }
            assert_eq!(text, report.text());
            assert_eq!(report.page(usize::MAX).1.end, line);
        }
        Ok(())
    }

    #[test]
    fn preview_counts_escaping_the_footer_and_the_approved_figure() -> TestResult {
        // Each character takes five bytes in the HTML file.
        let fits = usize::try_from(MAX_FILE_BYTES)? / 5;
        let mut report = Report::capture(
            "&".repeat(fits),
            &Record::default(),
            &Analysis::new(),
            &Preview::new(),
            None,
            None,
        )?;
        assert!(!report.html_fits);
        report.text = "&".repeat(fits - 9_700);
        report.crop = Some(crop::Crop {
            rgb: vec![0; 32 * 32 * 3],
            width: 32,
            height: 32,
            caption: "RGB8".into(),
        });
        report.check_size()?;
        assert!(report.html_fits && !report.crop_fits);
        let dir = Scratch::new("c06-size");
        report.save(&dir.path("plain.html"), None)?;
        assert!(matches!(
            report.save_with_crop(&dir.path("crop.html"), None),
            Err(FileError::SaveSize)
        ));
        Ok(())
    }

    #[test]
    fn trusted_policy_urls_remain_inert_text() -> TestResult {
        let dir = Scratch::new("policy-references");
        let text = "    Method: https://doi.org/10.1109/TIP.2003.819861\n    Reference: https://github.com/utlive/ssim/".to_owned();
        let report = Report::capture(
            text.clone(),
            &Record::default(),
            &Analysis::new(),
            &Preview::new(),
            None,
            None,
        )?;
        let path = dir.path("method.html");
        report.save(&path, None)?;
        let html = fs::read_to_string(path)?;
        assert!(html.contains(&text));
        assert!(!html.contains("href="));
        Ok(())
    }

    #[test]
    fn redact_private_text_before_escaping() {
        for note in [
            r"C:\secret\a",
            r"\\server\secret",
            "x=/secret folder/a",
            "file:///secret",
            "../secret",
            "read secret/clip.ivf",
            "read </secret>",
        ] {
            assert!(!redact_notes(note).contains("secret"));
        }
    }
}
