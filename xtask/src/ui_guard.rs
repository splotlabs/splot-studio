// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Static off-system styling and accessibility-semantics guard for Splot Studio
//! Slint sources (DS05).
//!
//! Enforces five narrow, high-signal rules across `crates/studio-app/ui/` and
//! `crates/studio-app/examples/gallery/`:
//! 1. `chrome-color-literal`: zero raw hex/functional/named chrome colors
//!    outside `tokens.slint` and the DS02-approved data-overlay files
//!    (`block-overlay.slint`, `compare-pictures.slint`).
//! 2. `brand-wordmark-only`: `@linear-gradient`/`@radial-gradient` stay inside
//!    `tokens.slint`, and `Tokens.brand` stays inside `Wordmark`.
//! 3. `typography-token`: `font-size` and `font-weight` bindings use
//!    `Tokens.type-*` and `Tokens.weight-*`.
//! 4. `accessible-control-semantics`: exported shared primitives in
//!    `controls.slint` keep explicit root roles/labels/live-regions/non-color
//!    indicators, and every `IconButton` instantiation supplies `label:`.
//! 5. `raw-std-widget-import`: `Button`, `LineEdit`, and `CheckBox` from
//!    `"std-widgets.slint"` are blocked in all new/migrated files and locked to
//!    the shrinking pre-migration repair ledger (`#376`–`#379`).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::run::{capture, root};

const TOKENS_FILE: &str = "crates/studio-app/ui/tokens.slint";
const CONTROLS_FILE: &str = "crates/studio-app/ui/controls.slint";

/// Files explicitly permitted to use literal signal colors for bitstream/pixel
/// overlays under `DESIGN.md` §3 Rule 5 (approved in DS02 `#371`).
const DATA_OVERLAY_FILES: &[&str] = &[
    "crates/studio-app/ui/block-overlay.slint",
    "crates/studio-app/ui/compare-pictures.slint",
];

const COLOR_PROPERTIES: &[&str] = &[
    "color",
    "background",
    "border-color",
    "drop-shadow-color",
    "fill",
    "stroke",
];

const NAMED_COLORS: &[&str] = &[
    "white", "black", "red", "green", "blue", "yellow", "cyan", "magenta", "gray", "grey",
    "orange", "purple", "pink",
];

const RAW_STD_WIDGETS: &[&str] = &["Button", "LineEdit", "CheckBox"];

/// Pre-migration `std-widgets.slint` control imports with linked repair issues
/// (`#376`–`#379`). No new entries may be added without explicit maintainer
/// approval (`DESIGN.md` §9); entries must be removed as each file migrates.
const PRE_MIGRATION_STD_WIDGETS: &[(&str, &str, &str)] = &[
    ("crates/studio-app/ui/app-window.slint", "Button", "#376"),
    ("crates/studio-app/ui/app-window.slint", "CheckBox", "#376"),
    ("crates/studio-app/ui/jobs-panel.slint", "Button", "#376"),
    ("crates/studio-app/ui/investigation.slint", "Button", "#376"),
    (
        "crates/studio-app/ui/investigation.slint",
        "LineEdit",
        "#376",
    ),
    (
        "crates/studio-app/ui/validation-setup.slint",
        "Button",
        "#376",
    ),
    ("crates/studio-app/ui/export-setup.slint", "Button", "#376"),
    (
        "crates/studio-app/ui/export-setup.slint",
        "CheckBox",
        "#376",
    ),
    (
        "crates/studio-app/ui/export-setup.slint",
        "LineEdit",
        "#376",
    ),
    ("crates/studio-app/ui/encode.slint", "Button", "#377"),
    ("crates/studio-app/ui/advanced.slint", "Button", "#377"),
    ("crates/studio-app/ui/advanced.slint", "CheckBox", "#377"),
    ("crates/studio-app/ui/advanced.slint", "LineEdit", "#377"),
    ("crates/studio-app/ui/experiment.slint", "LineEdit", "#377"),
    ("crates/studio-app/ui/analyze.slint", "LineEdit", "#378"),
    (
        "crates/studio-app/ui/analyze-inspect.slint",
        "LineEdit",
        "#378",
    ),
    ("crates/studio-app/ui/entropy.slint", "LineEdit", "#378"),
    ("crates/studio-app/ui/timeline.slint", "LineEdit", "#378"),
    ("crates/studio-app/ui/decisions.slint", "Button", "#378"),
    ("crates/studio-app/ui/trace.slint", "CheckBox", "#378"),
    ("crates/studio-app/ui/trace.slint", "LineEdit", "#378"),
    ("crates/studio-app/ui/compare.slint", "CheckBox", "#379"),
    (
        "crates/studio-app/ui/compare-pictures.slint",
        "CheckBox",
        "#379",
    ),
];

/// A complete `;`-terminated statement or property binding extracted across
/// line breaks within brace-delimited Slint blocks.
struct Binding {
    line: usize,
    depth: usize,
    lhs: String,
    rhs: String,
}

/// Runs the DS05 off-system styling and accessibility-semantics guard across
/// all tracked/unignored `.slint` files in `studio-app`.
pub fn check() -> Result<(), String> {
    println!("\n==> check: UI styling and accessibility semantics");
    let listing = capture(
        "git",
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "crates/studio-app/ui",
            "crates/studio-app/examples/gallery",
        ],
    )?;

    let mut files = Vec::new();
    for rel in listing.lines() {
        if Path::new(rel).extension().is_some_and(|ext| ext == "slint") {
            let full = root().join(rel);
            if !full.exists() {
                continue;
            }
            let src = fs::read_to_string(&full).map_err(|e| format!("cannot read {rel}: {e}"))?;
            files.push((rel.to_owned(), src));
        }
    }
    if files.is_empty() {
        return Err("no .slint files found under crates/studio-app".into());
    }

    let violations = check_sources(&files);
    if violations.is_empty() {
        println!(
            "ok: {} .slint files pass styling, token, and accessibility-semantics checks",
            files.len()
        );
        Ok(())
    } else {
        Err(format!(
            "UI styling/semantics guard failed ({} violation(s)):\n  {}",
            violations.len(),
            violations.join("\n  ")
        ))
    }
}

fn check_sources(files: &[(String, String)]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut seen_std_widgets: BTreeSet<(String, String)> = BTreeSet::new();

    for (rel, src) in files {
        let stripped = strip_comments_and_strings(src);
        check_file(rel, &stripped, &mut seen_std_widgets, &mut violations);
    }

    // Reject stale entries in PRE_MIGRATION_STD_WIDGETS once a file migrates,
    // only when checking the full repository set containing those files.
    let present_files: BTreeSet<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
    for &(file, widget, issue) in PRE_MIGRATION_STD_WIDGETS {
        if present_files.contains(file)
            && !seen_std_widgets.contains(&(file.to_owned(), widget.to_owned()))
        {
            violations.push(format!(
                "{file}:1: [raw-std-widget-import] stale pre-migration ledger entry for `{widget}` ({issue}). Recommended fix: remove ({file:?}, {widget:?}, {issue:?}) from PRE_MIGRATION_STD_WIDGETS in xtask/src/ui_guard.rs."
            ));
        }
    }

    violations
}

fn check_file(
    rel: &str,
    stripped: &str,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let is_tokens = rel == TOKENS_FILE;
    let is_data_overlay = DATA_OVERLAY_FILES.contains(&rel);
    let is_controls = rel == CONTROLS_FILE;
    let bindings = collect_bindings(stripped);

    if !is_tokens {
        check_brand_and_gradients(rel, stripped, is_controls, violations);
        check_typography(rel, stripped, &bindings, is_controls, violations);
    }
    if !is_tokens && !is_data_overlay {
        check_chrome_colors(rel, stripped, &bindings, violations);
    }
    check_std_widget_imports(rel, stripped, seen_std_widgets, violations);
    check_icon_button_labels(rel, stripped, violations);
    if is_controls {
        check_controls_semantics(rel, stripped, violations);
    }
}

/// Replaces `//` comments, `/* ... */` comments, and `"..."` string contents
/// with spaces while preserving `\n` so line numbers stay exact.
fn strip_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'\\' && i + 1 < bytes.len() {
                    if bytes[i + 1] == b'\n' {
                        out.push('\n');
                    }
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    out.push('"');
                    i += 1;
                    break;
                }
                if b == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Parses complete `;`-delimited property bindings across line breaks while
/// resetting at `{` / `}` boundaries so component headers never merge into the
/// first property binding and multiline bindings preserve their starting line.
fn collect_bindings(stripped: &str) -> Vec<Binding> {
    let mut bindings = Vec::new();
    let mut depth = 0_usize;
    let mut line = 1_usize;
    let mut current = String::new();
    let mut start_line = 1_usize;

    for ch in stripped.chars() {
        match ch {
            '\n' => {
                if !current.is_empty() {
                    current.push(' ');
                }
                line += 1;
            }
            '{' => {
                current.clear();
                depth += 1;
            }
            '}' => {
                current.clear();
                depth = depth.saturating_sub(1);
            }
            ';' => {
                let trimmed = current.trim();
                if let Some((lhs, rhs)) = split_binding(trimmed) {
                    bindings.push(Binding {
                        line: start_line,
                        depth,
                        lhs: lhs.to_owned(),
                        rhs: rhs.to_owned(),
                    });
                }
                current.clear();
            }
            _ => {
                if current.is_empty() {
                    if ch.is_whitespace() {
                        continue;
                    }
                    start_line = line;
                }
                current.push(ch);
            }
        }
    }
    bindings
}

/// Splits `prop: expr` on a single `:` (ignoring `:=` element names and `=>` callbacks).
fn split_binding(stmt: &str) -> Option<(&str, &str)> {
    let bytes = stmt.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            let next = bytes.get(idx + 1).copied();
            if next == Some(b'=') || next == Some(b':') {
                return None;
            }
            let lhs = stmt[..idx].trim();
            let rhs = stmt[idx + 1..].trim();
            if !lhs.is_empty() && lhs.bytes().all(is_ident_char) {
                return Some((lhs, rhs));
            }
            return None;
        }
        if !is_ident_char(b) && !b.is_ascii_whitespace() {
            return None;
        }
    }
    None
}

fn check_chrome_colors(
    rel: &str,
    stripped: &str,
    bindings: &[Binding],
    violations: &mut Vec<String>,
) {
    for (idx, line) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        if let Some(hex) = find_hex_color(line) {
            violations.push(format!(
                "{rel}:{line_no}: [chrome-color-literal] raw hex color `{hex}` outside tokens/data-overlay boundary. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`."
            ));
        }
        if let Some(func) = find_color_constructor(line) {
            violations.push(format!(
                "{rel}:{line_no}: [chrome-color-literal] raw color constructor `{func}` outside tokens/data-overlay boundary. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`."
            ));
        }
    }
    for binding in bindings {
        if COLOR_PROPERTIES.contains(&binding.lhs.as_str()) {
            for &color in NAMED_COLORS {
                if contains_word(&binding.rhs, color) {
                    violations.push(format!(
                        "{rel}:{}: [chrome-color-literal] raw named color `{color}` in `{}:`. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`.",
                        binding.line, binding.lhs
                    ));
                }
            }
        }
    }
}

fn find_hex_color(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let start = i;
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let digits = end - (start + 1);
            let boundary_ok = end == bytes.len() || !is_ident_char(bytes[end]);
            if matches!(digits, 3 | 4 | 6 | 8) && boundary_ok {
                return Some(&line[start..end]);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn find_color_constructor(line: &str) -> Option<&'static str> {
    for needle in ["rgb(", "rgba(", "hsv(", "hsva(", "Colors."] {
        let mut offset = 0_usize;
        while let Some(pos) = line[offset..].find(needle) {
            let abs = offset + pos;
            let prev_ok = abs == 0 || !is_ident_char(line.as_bytes()[abs - 1]);
            if prev_ok {
                return Some(needle);
            }
            offset = abs + needle.len();
        }
    }
    None
}

fn check_brand_and_gradients(
    rel: &str,
    stripped: &str,
    is_controls: bool,
    violations: &mut Vec<String>,
) {
    let wordmark_range = if is_controls {
        find_component_line_range(stripped, "Wordmark")
    } else {
        None
    };

    for (idx, line) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("@linear-gradient") || line.contains("@radial-gradient") {
            violations.push(format!(
                "{rel}:{line_no}: [brand-wordmark-only] raw gradient outside `{TOKENS_FILE}`. Recommended fix: remove decorative gradients; only `Wordmark` uses `Tokens.brand`."
            ));
        }
        if contains_word(line, "Tokens.brand") {
            let in_wordmark =
                wordmark_range.is_some_and(|(start, end)| line_no >= start && line_no <= end);
            if !in_wordmark {
                violations.push(format!(
                    "{rel}:{line_no}: [brand-wordmark-only] `Tokens.brand` used outside `Wordmark` in `{CONTROLS_FILE}`. Recommended fix: use `Tokens.accent` for interactive highlights or `Tokens.surface` for chrome."
                ));
            }
        }
    }
}

fn check_typography(
    rel: &str,
    stripped: &str,
    bindings: &[Binding],
    is_controls: bool,
    violations: &mut Vec<String>,
) {
    let wordmark_range = if is_controls {
        find_component_line_range(stripped, "Wordmark")
    } else {
        None
    };
    for binding in bindings {
        if binding.lhs == "font-size" {
            let in_wordmark = wordmark_range
                .is_some_and(|(start, end)| binding.line >= start && binding.line <= end);
            let ok =
                binding.rhs.contains("Tokens.type-") || (in_wordmark && binding.rhs == "root.size");
            if !ok {
                violations.push(format!(
                    "{rel}:{}: [typography-token] untokenized `font-size: {}`. Recommended fix: bind `Tokens.type-* * 1rem` from `{TOKENS_FILE}`.",
                    binding.line, binding.rhs
                ));
            }
        } else if binding.lhs == "font-weight" && !binding.rhs.contains("Tokens.weight-") {
            violations.push(format!(
                "{rel}:{}: [typography-token] untokenized `font-weight: {}`. Recommended fix: bind `Tokens.weight-regular`, `Tokens.weight-semibold`, or `Tokens.weight-bold` from `{TOKENS_FILE}`.",
                binding.line, binding.rhs
            ));
        }
    }
}

/// Scans complete top-level `import { ... } from ...;` statements across line
/// breaks so multiline imports cannot bypass the raw-std-widget-import check.
fn check_std_widget_imports(
    rel: &str,
    stripped: &str,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let mut line = 1_usize;
    let mut stmt = String::new();
    let mut start_line = 1_usize;
    let mut in_import = false;

    let bytes = stripped.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        let ch = stripped[i..].chars().next().unwrap_or(' ');
        if ch == '\n' {
            line += 1;
            if in_import {
                stmt.push(' ');
            }
            i += 1;
            continue;
        }
        if !in_import {
            let rest = &stripped[i..];
            let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            if prev_ok
                && rest.starts_with("import")
                && rest
                    .as_bytes()
                    .get("import".len())
                    .is_some_and(u8::is_ascii_whitespace)
            {
                in_import = true;
                start_line = line;
                stmt.clear();
                stmt.push_str("import");
                i += "import".len();
                continue;
            }
            i += ch.len_utf8();
            continue;
        }
        if ch == ';' {
            inspect_import_stmt(rel, start_line, &stmt, seen_std_widgets, violations);
            in_import = false;
            stmt.clear();
        } else {
            stmt.push(ch);
        }
        i += ch.len_utf8();
    }
}

fn inspect_import_stmt(
    rel: &str,
    line_no: usize,
    stmt: &str,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let Some(open) = stmt.find('{') else {
        return;
    };
    let Some(close) = stmt[open..].find('}') else {
        return;
    };
    let list = &stmt[open + 1..open + close];
    for item in list.split(',') {
        let widget = item.trim();
        if !RAW_STD_WIDGETS.contains(&widget) {
            continue;
        }
        seen_std_widgets.insert((rel.to_owned(), widget.to_owned()));
        let allowed = PRE_MIGRATION_STD_WIDGETS
            .iter()
            .any(|&(f, w, _)| f == rel && w == widget);
        if !allowed {
            let replacement = match widget {
                "Button" => "`ActionButton` or `PrimaryButton`",
                "LineEdit" => "`TextField`",
                _ => "`CheckField`",
            };
            violations.push(format!(
                "{rel}:{line_no}: [raw-std-widget-import] raw `std-widgets` `{widget}` import outside pre-migration repair ledger. Recommended fix: use {replacement} from `{CONTROLS_FILE}`."
            ));
        }
    }
}

/// Scans every `IconButton { ... }` instantiation independently across the
/// character stream (including multiple instances on the same line) and
/// requires a root-level `label:` binding on each one.
fn check_icon_button_labels(rel: &str, stripped: &str, violations: &mut Vec<String>) {
    let bytes = stripped.as_bytes();
    let mut i = 0_usize;
    let mut line = 1_usize;

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        let rest = &stripped[i..];
        let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
        if prev_ok && rest.starts_with("IconButton") {
            let after_name = i + "IconButton".len();
            let after_ok = after_name == bytes.len() || !is_ident_char(bytes[after_name]);
            let is_definition = stripped[..i].trim_end().ends_with("component");
            if after_ok && !is_definition {
                let mut scan = after_name;
                while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
                    scan += 1;
                }
                if scan < bytes.len()
                    && bytes[scan] == b'{'
                    && let Some((body, end_idx)) = extract_braced_block(stripped, scan)
                {
                    let root_bindings = collect_bindings(body);
                    let has_label = root_bindings
                        .iter()
                        .any(|b| b.depth == 1 && b.lhs == "label");
                    if !has_label {
                        violations.push(format!(
                            "{rel}:{line}: [accessible-control-semantics] `IconButton` instantiation is missing `label:`. Recommended fix: set an explicit `label:` string so `accessible-label` is never empty."
                        ));
                    }
                    line += stripped[i..end_idx].bytes().filter(|&b| b == b'\n').count();
                    i = end_idx;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
}

fn extract_braced_block(text: &str, open_brace_idx: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(open_brace_idx) != Some(&b'{') {
        return None;
    }
    let mut depth = 0_usize;
    for (offset, &b) in bytes[open_brace_idx..].iter().enumerate() {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                let end = open_brace_idx + offset + 1;
                return Some((&text[open_brace_idx..end], end));
            }
        }
    }
    None
}

fn check_controls_semantics(rel: &str, stripped: &str, violations: &mut Vec<String>) {
    // Components whose root element itself must declare a non-`none`
    // `accessible-role` and an `accessible-label`.
    let root_semantic_components = [
        "ActionButton",
        "PrimaryButton",
        "LinkButton",
        "IconButton",
        "ToggleChip",
        "TextField",
        "CheckField",
        "WorkspaceSwitch",
        "Segmented",
        "InspectorTabs",
        "FactRow",
        "Bar",
        "StatusBadge",
    ];

    for component in root_semantic_components {
        let Some((start, body)) = find_component_block(stripped, component) else {
            violations.push(format!(
                "{rel}:1: [accessible-control-semantics] expected exported component `{component}` in `{CONTROLS_FILE}`. Recommended fix: restore `{component}` with explicit root `accessible-role` and `accessible-label`."
            ));
            continue;
        };
        let bindings = collect_bindings(body);
        let has_root_role = bindings
            .iter()
            .any(|b| b.depth == 1 && b.lhs == "accessible-role" && b.rhs != "none");
        let has_root_label = bindings
            .iter()
            .any(|b| b.depth == 1 && b.lhs == "accessible-label");
        if !has_root_role || !has_root_label {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `{component}` root must declare non-`none` `accessible-role:` and `accessible-label:`. Recommended fix: bind semantic role and non-empty label on the component root in `{CONTROLS_FILE}`."
            ));
        }
    }

    // DialogCard wraps an inner card Rectangle (depth 2) inside a transparent
    // centering wrapper; require non-`none` role (`groupbox`) and label on it.
    if let Some((start, body)) = find_component_block(stripped, "DialogCard") {
        let bindings = collect_bindings(body);
        let has_role = bindings
            .iter()
            .any(|b| b.depth <= 2 && b.lhs == "accessible-role" && b.rhs != "none");
        let has_label = bindings
            .iter()
            .any(|b| b.depth <= 2 && b.lhs == "accessible-label");
        if !has_role || !has_label {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `DialogCard` must declare non-`none` `accessible-role:` and `accessible-label:`. Recommended fix: preserve `accessible-role: groupbox` and `accessible-label: root.title`."
            ));
        }
    } else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `DialogCard` in `{CONTROLS_FILE}`. Recommended fix: restore `DialogCard`."
        ));
    }

    // Verify status surfaces convey meaning via text + indicator, never color alone.
    if let Some((start, body)) = find_component_block(stripped, "InlineNotice") {
        let bindings = collect_bindings(body);
        let has_live = bindings
            .iter()
            .any(|b| b.lhs == "accessible-live-region" && b.rhs == "polite");
        if !body.contains("StatusDot") || !body.contains("Text") || !has_live {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `InlineNotice` must pair `StatusDot` + `Text` and `accessible-live-region: polite`. Recommended fix: preserve non-color indicator, visible text, and polite live announcement."
            ));
        }
    }
    if let Some((start, body)) = find_component_block(stripped, "StatusBadge")
        && (!body.contains("Text") || !body.contains("root.text"))
    {
        violations.push(format!(
            "{rel}:{start}: [accessible-control-semantics] `StatusBadge` must render visible `Text` bound to `root.text` alongside its dot. Recommended fix: never communicate status by color alone."
        ));
    }
}

fn find_component_block<'a>(stripped: &'a str, name: &str) -> Option<(usize, &'a str)> {
    let header = format!("export component {name}");
    let bytes = stripped.as_bytes();
    let mut offset = 0_usize;
    while let Some(pos) = stripped[offset..].find(&header) {
        let abs = offset + pos;
        let prev_ok = abs == 0 || bytes[abs - 1] == b'\n' || bytes[abs - 1].is_ascii_whitespace();
        let after = abs + header.len();
        let after_ok = bytes
            .get(after)
            .is_none_or(|b| b.is_ascii_whitespace() || *b == b'{');
        if prev_ok && after_ok {
            let line = 1 + stripped[..abs].bytes().filter(|&b| b == b'\n').count();
            let open = stripped[after..].find('{')? + after;
            let (block, _) = extract_braced_block(stripped, open)?;
            return Some((line, block));
        }
        offset = after;
    }
    None
}

fn find_component_line_range(stripped: &str, name: &str) -> Option<(usize, usize)> {
    let (start, block) = find_component_block(stripped, name)?;
    let extra_lines = block.bytes().filter(|&b| b == b'\n').count();
    Some((start, start + extra_lines))
}

fn contains_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0_usize;
    while let Some(pos) = haystack[offset..].find(word) {
        let abs = offset + pos;
        let before_ok = abs == 0 || !is_ident_char(bytes[abs - 1]);
        let after = abs + word.len();
        let after_ok = after == bytes.len() || !is_ident_char(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        offset = abs + word.len();
    }
    false
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_slint_tree_passes_ui_guard() {
        check().unwrap_or_else(|e| unreachable!("repository UI guard failed: {e}"));
    }

    #[test]
    fn passing_fixtures_allow_comments_strings_multiline_tokens_and_data_overlays() {
        let files = vec![
            (
                "crates/studio-app/ui/example-panel.slint".to_owned(),
                r#"
                // Raw hex inside comment #ff00aa and red should be ignored.
                /* Block comment with #123456 and Tokens.brand and font-size: 9px; */
                export component ExamplePanel inherits Rectangle {
                    background: Tokens.surface;
                    border-width: 1px;
                    Rectangle { background: transparent; height: 1px; }
                    Text {
                        text: "hash #deadbeef rgb(1, 2, 3) red";
                        color: Tokens.text;
                        font-size:
                            Tokens.type-body * 1rem;
                        font-weight:
                            Tokens.weight-semibold;
                    }
                    IconButton { label: "Previous"; icon: "M 0 0"; } IconButton { label: "Next"; icon: "M 1 1"; }
                }
                "#
                .to_owned(),
            ),
            (
                "crates/studio-app/ui/block-overlay.slint".to_owned(),
                r"
                export component BlockOverlayFixture inherits Rectangle {
                    background: #10101578;
                    border-color: white;
                    Text {
                        color: #f5b94a;
                        font-size: Tokens.type-micro * 1rem;
                        font-weight: Tokens.weight-semibold;
                    }
                }
                "
                .to_owned(),
            ),
        ];
        let violations = check_sources(&files);
        assert!(
            violations.is_empty(),
            "expected passing fixtures to have zero violations, got: {violations:#?}"
        );
    }

    #[test]
    fn failing_fixtures_catch_raw_chrome_colors_brand_typography_a11y_and_std_widgets() {
        let cases = [
            (
                "crates/studio-app/ui/bad-hex.slint",
                "export component Bad inherits Rectangle { background: #ff0055; }",
                "chrome-color-literal",
            ),
            (
                "crates/studio-app/ui/bad-named.slint",
                "export component Bad inherits Rectangle { color: red; }",
                "chrome-color-literal",
            ),
            (
                "crates/studio-app/ui/bad-multiline-named.slint",
                "export component Bad inherits Rectangle {\n    background:\n        red;\n}",
                "chrome-color-literal",
            ),
            (
                "crates/studio-app/ui/bad-brand.slint",
                "export component Bad inherits Rectangle { background: Tokens.brand; }",
                "brand-wordmark-only",
            ),
            (
                "crates/studio-app/ui/bad-inline-font-size.slint",
                "export component Bad inherits Text { font-size: 14px; }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-font-weight.slint",
                "export component Bad inherits Text { font-weight: 700; }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-icon.slint",
                "export component Bad inherits Rectangle { IconButton { icon: \"M 0 0\"; } }",
                "accessible-control-semantics",
            ),
            (
                "crates/studio-app/ui/bad-second-icon-same-line.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"Ok\"; icon: \"M 0 0\"; } IconButton { icon: \"M 1 1\"; } }",
                "accessible-control-semantics",
            ),
            (
                "crates/studio-app/ui/bad-widget.slint",
                "import { Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
                "raw-std-widget-import",
            ),
            (
                "crates/studio-app/ui/bad-multiline-widget.slint",
                "import {\n    ScrollView,\n    Button,\n} from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
                "raw-std-widget-import",
            ),
        ];

        for (file, src, expected_rule) in cases {
            let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
            assert!(
                violations.iter().any(|v| v.contains(file)
                    && v.contains(expected_rule)
                    && v.contains("Recommended fix:")),
                "fixture {file} should fail rule {expected_rule} with file + fix, got: {violations:#?}"
            );
        }
    }

    #[test]
    fn controls_root_semantics_rejects_child_none_role_masking_missing_root_role() {
        let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
            .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
        // Remove IconButton's root `accessible-role: button;` while its child Path still has `accessible-role: none;`.
        let needle = "export component IconButton inherits KeyboardFocus {";
        let idx = real_controls
            .find(needle)
            .unwrap_or_else(|| unreachable!("IconButton missing"));
        let role_needle = "    accessible-role: button;\n";
        let rel_role = real_controls[idx..]
            .find(role_needle)
            .unwrap_or_else(|| unreachable!("IconButton root accessible-role missing"));
        let mut mutated = String::with_capacity(real_controls.len());
        mutated.push_str(&real_controls[..idx + rel_role]);
        mutated.push_str(&real_controls[idx + rel_role + role_needle.len()..]);

        let violations = check_sources(&[(CONTROLS_FILE.to_owned(), mutated)]);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("`IconButton` root must declare non-`none`")),
            "removing IconButton root accessible-role must fail even when child Path has accessible-role: none, got: {violations:#?}"
        );
    }
}
