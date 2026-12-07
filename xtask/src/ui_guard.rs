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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::run::{capture, root};

const TOKENS_FILE: &str = "crates/studio-app/ui/tokens.slint";
const CONTROLS_FILE: &str = "crates/studio-app/ui/controls.slint";
const STAGE_FILE: &str = "crates/studio-app/ui/stage.slint";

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

/// A complete property binding or typed property declaration extracted across
/// line breaks and expression blocks within brace-delimited Slint scopes.
struct Binding {
    line: usize,
    byte_offset: usize,
    depth: usize,
    element_id: usize,
    element_name: String,
    is_component_root: bool,
    is_exported_component: bool,
    declared_type: Option<String>,
    lhs: String,
    rhs: String,
}

/// An opened brace-delimited scope inside a Slint file or component body.
#[derive(Clone)]
struct ParsedScope {
    id: usize,
    parent_id: Option<usize>,
    name: String,
    is_component_root: bool,
    is_exported_component: bool,
    is_repeater: bool,
}

type ExportedPropTypes = BTreeMap<(String, String), String>;

/// Runs the DS05 off-system styling and accessibility-semantics guard across
/// all tracked/unignored `.slint` files in `studio-app`.
pub fn check() -> Result<(), String> {
    println!("\n==> check: UI styling and accessibility semantics");
    let listing = capture(
        "git",
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "crates/studio-app/ui",
            "crates/studio-app/examples/gallery",
        ],
    )?;

    let mut files = Vec::new();
    for rel in listing.split('\0').filter(|s| !s.is_empty()) {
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

    // Pass 1: sanitize and parse every file so exported component `<color|brush>`
    // input property types resolve across file boundaries.
    let mut parsed_files = Vec::with_capacity(files.len());
    let mut exported_props: ExportedPropTypes = BTreeMap::new();
    for (rel, src) in files {
        let stripped = strip_comments_and_strings(src);
        let (bindings, _) = collect_bindings_and_scopes(&stripped);
        for binding in &bindings {
            if binding.is_exported_component
                && !binding.element_name.is_empty()
                && let Some(ty) = binding.declared_type.as_deref()
            {
                exported_props.insert(
                    (binding.element_name.clone(), binding.lhs.clone()),
                    ty.to_owned(),
                );
            }
        }
        parsed_files.push((rel.as_str(), src.as_str(), stripped, bindings));
    }

    // Pass 2: enforce every styling and accessibility-semantics rule.
    for (rel, raw_src, stripped, bindings) in &parsed_files {
        check_file(
            rel,
            raw_src,
            stripped,
            bindings,
            &exported_props,
            &mut seen_std_widgets,
            &mut violations,
        );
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
    raw_src: &str,
    stripped: &str,
    bindings: &[Binding],
    exported_props: &ExportedPropTypes,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let is_tokens = rel == TOKENS_FILE;
    let is_data_overlay = DATA_OVERLAY_FILES.contains(&rel);
    let is_controls = rel == CONTROLS_FILE;
    let import_aliases = collect_import_aliases(raw_src);

    if !is_tokens {
        check_brand_and_gradients(rel, stripped, is_controls, violations);
        check_typography(rel, stripped, bindings, is_controls, violations);
    }
    if !is_tokens && !is_data_overlay {
        check_chrome_colors(
            rel,
            stripped,
            bindings,
            exported_props,
            &import_aliases,
            violations,
        );
    }
    check_std_widget_imports(rel, raw_src, seen_std_widgets, violations);
    check_icon_button_labels(rel, stripped, violations);
    if is_controls {
        check_controls_semantics(rel, stripped, violations);
    }
    if rel == STAGE_FILE {
        check_stage_semantics(rel, stripped, violations);
    }
}

/// Skips a Slint nested `/* ... */` block comment starting at `open_idx`
/// (`/*`), preserving every embedded `\n` so diagnostic line numbers stay exact.
fn skip_block_comment(src: &str, open_idx: usize, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    let mut i = open_idx + 2;
    let mut depth = 1_usize;
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
    }
    i
}

/// Strips `//` and nested `/* ... */` comments while preserving string literals
/// and `\n` line counts (used to inspect `import ... from "...";`).
fn strip_comments_only(src: &str) -> String {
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
            i = skip_block_comment(src, i, &mut out);
        } else if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            while i < bytes.len() {
                let ch = src[i..].chars().next().unwrap_or(' ');
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < bytes.len() {
                    let next = src[i..].chars().next().unwrap_or(' ');
                    out.push(next);
                    i += next.len_utf8();
                } else if ch == '"' {
                    break;
                }
            }
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Replaces `//` comments, nested `/* ... */` comments, and ordinary `"..."`
/// string text while preserving `\n` line counts and exposing Slint `\{ ... }`
/// interpolated expressions so styling guards still scan expressions inside
/// string interpolations.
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
            i = skip_block_comment(src, i, &mut out);
        } else if bytes[i] == b'"' {
            i = sanitize_string_literal(src, i, &mut out);
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Extracts a balanced `{ ... }` expression starting at `open_brace_idx` inside
/// a raw Slint source string, skipping nested comments and strings.
fn extract_interpolation_expr(src: &str, open_brace_idx: usize) -> Option<(&str, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(open_brace_idx) != Some(&b'{') {
        return None;
    }
    let mut i = open_brace_idx;
    let mut depth = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut sink = String::new();
            i = skip_block_comment(src, i, &mut sink);
            continue;
        }
        if bytes[i] == b'"' {
            let mut sink = String::new();
            i = sanitize_string_literal(src, i, &mut sink);
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                let end = i + 1;
                return Some((&src[open_brace_idx..end], end));
            }
        }
        i += 1;
    }
    None
}

fn sanitize_string_literal(src: &str, open_quote: usize, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    out.push('"');
    let mut i = open_quote + 1;
    let mut has_non_ws = false;
    while i < bytes.len() {
        let ch = src[i..].chars().next().unwrap_or(' ');
        if ch == '\\' {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            let esc = src[i..].chars().next().unwrap_or(' ');
            match esc {
                '{' => {
                    if let Some((block, end_idx)) = extract_interpolation_expr(src, i) {
                        if has_non_ws {
                            out.push('_');
                        }
                        out.push('"');
                        out.push_str(" + (");
                        let inner = &block[1..block.len() - 1];
                        out.push_str(&strip_comments_and_strings(inner));
                        out.push_str(") + \"");
                        has_non_ws = false;
                        i = end_idx;
                    } else {
                        has_non_ws = true;
                        i += 1;
                    }
                }
                '\n' => {
                    out.push('\n');
                    i += 1;
                }
                'n' | 'r' | 't' => {
                    i += 1;
                }
                'u' if bytes.get(i + 1) == Some(&b'{') => {
                    i += 2;
                    let hex_start = i;
                    while i < bytes.len() && bytes[i] != b'}' && bytes[i] != b'"' {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                    let hex = &src[hex_start..i];
                    if bytes.get(i) == Some(&b'}') {
                        i += 1;
                    }
                    let decoded = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                    if decoded.is_some_and(|c| !c.is_whitespace()) {
                        has_non_ws = true;
                    }
                }
                _ => {
                    if !esc.is_whitespace() {
                        has_non_ws = true;
                    }
                    i += esc.len_utf8();
                }
            }
            continue;
        }
        if ch == '"' {
            if has_non_ws {
                out.push('_');
            }
            out.push('"');
            return i + 1;
        }
        if ch == '\n' {
            out.push('\n');
        } else if !ch.is_whitespace() {
            has_non_ws = true;
        }
        i += ch.len_utf8();
    }
    if has_non_ws {
        out.push('_');
    }
    out.push('"');
    i
}

fn collect_bindings(stripped: &str) -> Vec<Binding> {
    collect_bindings_and_scopes(stripped).0
}

/// Parses complete property bindings (`prop: expr;`, `prop <=> expr;`,
/// `prop: { expr }`), typed property declarations (with or without
/// initializers), and opened element/component/repeater scopes.
fn collect_bindings_and_scopes(stripped: &str) -> (Vec<Binding>, Vec<ParsedScope>) {
    let mut bindings = Vec::new();
    let mut scopes = Vec::new();
    let mut scope_stack: Vec<ParsedScope> = Vec::new();
    let mut next_element_id = 1_usize;
    let mut line = 1_usize;
    let mut current = String::new();
    let mut start_line = 1_usize;
    let mut start_offset = 0_usize;
    let bytes = stripped.as_bytes();
    let mut i = 0_usize;

    while i < bytes.len() {
        let ch = stripped[i..].chars().next().unwrap_or(' ');
        match ch {
            '\n' => {
                if !current.is_empty() {
                    current.push(' ');
                }
                line += 1;
                i += 1;
            }
            '{' => {
                if split_binding(current.trim()).is_some()
                    && let Some((block, end_idx)) = extract_braced_block(stripped, i)
                {
                    if current.is_empty() {
                        start_line = line;
                        start_offset = i;
                    }
                    append_block_text(&mut current, &mut line, block);
                    i = end_idx;
                    if !block_binding_continues(&stripped[i..]) {
                        push_binding(
                            &mut bindings,
                            &scope_stack,
                            start_line,
                            start_offset,
                            &current,
                        );
                        current.clear();
                    }
                    continue;
                }
                let (name, is_component_root, is_exported_component, is_repeater) =
                    extract_scope_header(current.trim());
                let scope = ParsedScope {
                    id: next_element_id,
                    parent_id: scope_stack.last().map(|s| s.id),
                    name,
                    is_component_root,
                    is_exported_component,
                    is_repeater,
                };
                scopes.push(scope.clone());
                scope_stack.push(scope);
                next_element_id += 1;
                current.clear();
                i += 1;
            }
            '}' => {
                push_binding(
                    &mut bindings,
                    &scope_stack,
                    start_line,
                    start_offset,
                    &current,
                );
                current.clear();
                scope_stack.pop();
                i += 1;
            }
            ';' => {
                push_binding(
                    &mut bindings,
                    &scope_stack,
                    start_line,
                    start_offset,
                    &current,
                );
                current.clear();
                i += 1;
            }
            _ => {
                if current.is_empty() {
                    if ch.is_whitespace() {
                        i += ch.len_utf8();
                        continue;
                    }
                    start_line = line;
                    start_offset = i;
                }
                current.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (bindings, scopes)
}

fn append_block_text(current: &mut String, line: &mut usize, block: &str) {
    for bch in block.chars() {
        if bch == '\n' {
            current.push(' ');
            *line += 1;
        } else {
            current.push(bch);
        }
    }
}

fn block_binding_continues(rest: &str) -> bool {
    let rest_after = rest.trim_start();
    let continues_with_else = rest_after.starts_with("else")
        && rest_after
            .get(4..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !is_slint_ident_char(c));
    let continues_with_op = matches!(
        rest_after.as_bytes().first(),
        Some(
            b';' | b'?'
                | b':'
                | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'&'
                | b'|'
                | b'='
                | b'!'
                | b'<'
                | b'>'
                | b'.'
                | b'('
                | b'['
                | b','
        )
    );
    continues_with_else || continues_with_op
}

fn extract_scope_header(header: &str) -> (String, bool, bool, bool) {
    if header.is_empty() || header.contains("=>") {
        return (String::new(), false, false, false);
    }
    let is_repeater = header
        .strip_prefix("for")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_whitespace() || c == '(');
    let tokens: Vec<&str> = header
        .split(|c: char| c.is_whitespace() || c == ':' || c == '=')
        .filter(|t| !t.is_empty())
        .collect();
    if let Some(pos) = tokens.iter().position(|&t| t == "component")
        && let Some(&name) = tokens.get(pos + 1)
    {
        let is_exported = pos > 0 && tokens[pos - 1] == "export";
        return (name.to_owned(), true, is_exported, false);
    }
    let name = tokens.last().copied().unwrap_or_default();
    if !name.is_empty() && name.chars().all(is_slint_ident_char) {
        (name.to_owned(), false, false, is_repeater)
    } else {
        (String::new(), false, false, is_repeater)
    }
}

fn push_binding(
    bindings: &mut Vec<Binding>,
    scope_stack: &[ParsedScope],
    line: usize,
    byte_offset: usize,
    raw: &str,
) {
    let trimmed = raw.trim();
    let parsed = split_binding(trimmed).or_else(|| {
        // Also record uninitialized typed declarations (`in property <brush> tint;`).
        parse_property_decl(trimmed).map(|(ty, lhs)| (Some(ty), lhs, String::new()))
    });
    if let Some((declared_type, lhs, rhs)) = parsed {
        let (element_id, element_name, is_component_root, is_exported_component) = scope_stack
            .last()
            .map_or((0, String::new(), false, false), |s| {
                (
                    s.id,
                    s.name.clone(),
                    s.is_component_root,
                    s.is_exported_component,
                )
            });
        bindings.push(Binding {
            line,
            byte_offset,
            depth: scope_stack.len(),
            element_id,
            element_name,
            is_component_root,
            is_exported_component,
            declared_type,
            lhs: normalize_ident(&lhs),
            rhs,
        });
    }
}

/// Splits a Slint property binding (`prop: expr`, `prop <=> expr`) or typed
/// property declaration (`[in|out|in-out|private] property <Type> prop: expr`).
/// Rejects conditional/repeated element headers (`if ...:`, `for ...:`),
/// element declarations (`name := Element`), and callbacks (`cb => ...`).
fn split_binding(stmt: &str) -> Option<(Option<String>, String, String)> {
    let trimmed = stmt.trim();
    if trimmed.is_empty() || is_control_flow_header(trimmed) {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut angle_depth = 0_usize;
    let mut idx = 0_usize;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'<' {
            if angle_depth == 0 && bytes[idx..].starts_with(b"<=>") {
                let (ty, lhs) = parse_binding_lhs(trimmed[..idx].trim())?;
                return Some((ty, lhs, trimmed[idx + 3..].trim().to_owned()));
            }
            angle_depth += 1;
            idx += 1;
            continue;
        }
        if b == b'>' {
            angle_depth = angle_depth.saturating_sub(1);
            idx += 1;
            continue;
        }
        if angle_depth == 0 {
            if bytes[idx..].starts_with(b"=>") {
                return None;
            }
            if b == b':' {
                let next = bytes.get(idx + 1).copied();
                if next == Some(b'=') || next == Some(b':') {
                    return None;
                }
                let (ty, lhs) = parse_binding_lhs(trimmed[..idx].trim())?;
                return Some((ty, lhs, trimmed[idx + 1..].trim().to_owned()));
            }
        }
        idx += 1;
    }
    None
}

fn is_control_flow_header(stmt: &str) -> bool {
    for kw in ["if", "for"] {
        if let Some(rest) = stmt.strip_prefix(kw)
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || c == '(')
        {
            return true;
        }
    }
    false
}

fn parse_binding_lhs(lhs: &str) -> Option<(Option<String>, String)> {
    if !lhs.is_empty() && lhs.chars().all(is_slint_ident_char) {
        return Some((None, lhs.to_owned()));
    }
    parse_property_decl(lhs).map(|(ty, name)| (Some(ty), name))
}

/// Parses `[in|out|in-out|private|public] property <Type> <ident>`.
fn parse_property_decl(stmt: &str) -> Option<(String, String)> {
    let mut rest = stmt;
    for qual in ["in-out", "in", "out", "private", "public"] {
        if let Some(after) = rest.strip_prefix(qual)
            && after.chars().next().is_some_and(char::is_whitespace)
        {
            rest = after.trim_start();
            break;
        }
    }
    let after_prop = rest.strip_prefix("property")?;
    if !after_prop
        .chars()
        .next()
        .is_some_and(|c| c.is_whitespace() || c == '<')
    {
        return None;
    }
    let after_prop = after_prop.trim_start();
    if !after_prop.starts_with('<') {
        return None;
    }
    let mut depth = 0_usize;
    let mut close_idx = None;
    for (i, b) in after_prop.bytes().enumerate() {
        if b == b'<' {
            depth += 1;
        } else if b == b'>' {
            depth -= 1;
            if depth == 0 {
                close_idx = Some(i);
                break;
            }
        }
    }
    let close_idx = close_idx?;
    let ty = after_prop[1..close_idx].trim();
    let name = after_prop[close_idx + 1..].trim();
    if !ty.is_empty() && !name.is_empty() && name.chars().all(is_slint_ident_char) {
        Some((ty.to_owned(), name.to_owned()))
    } else {
        None
    }
}

fn normalize_ident(ident: &str) -> String {
    ident.replace('_', "-")
}

/// Strips matching outer delimiter pairs (`open`..`close`) only when the
/// opening delimiter matches the final closing delimiter at depth 0.
fn strip_outer_balanced(s: &str, open: u8, close: u8) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != open || bytes[bytes.len() - 1] != close {
        return None;
    }
    let mut depth = 0_usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return (idx == bytes.len() - 1).then_some(&s[1..bytes.len() - 1]);
            }
        }
    }
    None
}

/// Strips matching outer `{ ... }` code-block wrappers and `( ... )` grouping
/// parentheses around a single simple literal/identifier expression.
fn unwrap_single_literal(rhs: &str) -> &str {
    let mut s = rhs.trim();
    loop {
        if let Some(inner) = strip_outer_balanced(s, b'{', b'}') {
            let candidate = inner.trim().trim_end_matches(';').trim();
            if candidate.contains(';') {
                break;
            }
            s = candidate;
        } else if let Some(inner) = strip_outer_balanced(s, b'(', b')') {
            s = inner.trim();
        } else {
            break;
        }
    }
    s.trim_end_matches(';').trim()
}

fn normalize_role(rhs: &str) -> String {
    let inner = unwrap_single_literal(rhs);
    let stripped = inner.strip_prefix("AccessibleRole.").unwrap_or(inner);
    normalize_ident(stripped)
}

fn is_non_empty_label_expr(rhs: &str) -> bool {
    let s = unwrap_single_literal(rhs);
    if s.is_empty() {
        return false;
    }
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        return !s[1..s.len() - 1].trim().is_empty();
    }
    true
}

fn check_chrome_colors(
    rel: &str,
    stripped: &str,
    bindings: &[Binding],
    exported_props: &ExportedPropTypes,
    import_aliases: &BTreeMap<String, String>,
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
    // Track declared property types scoped to their owning element, local
    // component, and imported exported component.
    let mut element_prop_types: BTreeMap<(usize, &str), &str> = BTreeMap::new();
    let mut component_prop_types: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for binding in bindings {
        if let Some(ty) = binding.declared_type.as_deref() {
            element_prop_types.insert((binding.element_id, binding.lhs.as_str()), ty);
            if binding.is_component_root && !binding.element_name.is_empty() {
                component_prop_types
                    .insert((binding.element_name.as_str(), binding.lhs.as_str()), ty);
            }
        }
    }
    for binding in bindings {
        if binding.rhs.is_empty() {
            continue;
        }
        let resolved_name = import_aliases
            .get(&binding.element_name)
            .map_or(binding.element_name.as_str(), String::as_str);
        let is_color_binding = match binding.declared_type.as_deref() {
            Some("color" | "brush") => true,
            Some(_) => false,
            None => element_prop_types
                .get(&(binding.element_id, binding.lhs.as_str()))
                .copied()
                .or_else(|| {
                    component_prop_types
                        .get(&(binding.element_name.as_str(), binding.lhs.as_str()))
                        .copied()
                })
                .or_else(|| {
                    exported_props
                        .get(&(resolved_name.to_owned(), binding.lhs.clone()))
                        .map(String::as_str)
                })
                .map_or_else(
                    || COLOR_PROPERTIES.contains(&binding.lhs.as_str()),
                    |ty| matches!(ty, "color" | "brush"),
                ),
        };
        if is_color_binding {
            for &color in NAMED_COLORS {
                if contains_named_color(&binding.rhs, color) {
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

/// Returns starting byte offsets of `Tokens . <member>` references (allowing
/// arbitrary whitespace around `.` and normalizing `_` to `-`).
fn find_tokens_member_offsets(text: &str, member_target: &str, exact: bool) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut scan = 0_usize;
    while let Some(pos) = text[scan..].find("Tokens") {
        let abs = scan + pos;
        let before_ok = abs == 0
            || text[..abs]
                .chars()
                .next_back()
                .is_none_or(|c| !is_slint_ident_char(c));
        let after_tokens = abs + "Tokens".len();
        let after_ok = text[after_tokens..]
            .chars()
            .next()
            .is_none_or(|c| !is_slint_ident_char(c));
        scan = after_tokens;
        if !(before_ok && after_ok) {
            continue;
        }
        let after_ws = text[after_tokens..].trim_start();
        let Some(after_dot) = after_ws.strip_prefix('.') else {
            continue;
        };
        let member_rest = after_dot.trim_start();
        let member_len = member_rest
            .char_indices()
            .take_while(|&(_, c)| is_slint_ident_char(c))
            .last()
            .map_or(0, |(idx, c)| idx + c.len_utf8());
        if member_len == 0 {
            continue;
        }
        let member = normalize_ident(&member_rest[..member_len]);
        let matched = if exact {
            member == member_target
        } else {
            member.starts_with(member_target)
        };
        if matched {
            offsets.push(abs);
        }
    }
    offsets
}

fn check_brand_and_gradients(
    rel: &str,
    stripped: &str,
    is_controls: bool,
    violations: &mut Vec<String>,
) {
    let wordmark_span = if is_controls {
        find_component_byte_span(stripped, "Wordmark")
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
    }

    for abs in find_tokens_member_offsets(stripped, "brand", true) {
        let in_wordmark = wordmark_span.is_some_and(|(start, end)| abs >= start && abs < end);
        if !in_wordmark {
            let line_no = 1 + stripped[..abs].bytes().filter(|&b| b == b'\n').count();
            violations.push(format!(
                "{rel}:{line_no}: [brand-wordmark-only] `Tokens.brand` used outside `Wordmark` in `{CONTROLS_FILE}`. Recommended fix: use `Tokens.accent` for interactive highlights or `Tokens.surface` for chrome."
            ));
        }
    }
}

fn has_raw_font_dimension_literal(expr: &str) -> bool {
    let bytes = expr.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if !prev_ok {
                continue;
            }
            let num = &expr[start..i];
            let rest = &expr[i..];
            for unit in ["px", "pt", "rem"] {
                if rest.starts_with(unit)
                    && rest[unit.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !is_slint_ident_char(c))
                {
                    if unit != "rem" || (num != "1" && num != "1.0") {
                        return true;
                    }
                    i += unit.len();
                    break;
                }
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Splits top-level ternary (`cond ? a : b`) into `(then_branch, else_branch)`.
fn split_top_level_ternary(expr: &str) -> Option<(&str, &str)> {
    let bytes = expr.as_bytes();
    let mut paren = 0_usize;
    let mut brace = 0_usize;
    let mut q_idx = None;
    let mut ternary_depth = 0_usize;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'?' if paren == 0 && brace == 0 => {
                if q_idx.is_none() {
                    q_idx = Some(idx);
                } else {
                    ternary_depth += 1;
                }
            }
            b':' if paren == 0 && brace == 0 && q_idx.is_some() => {
                if ternary_depth == 0 {
                    let q = q_idx?;
                    return Some((expr[q + 1..idx].trim(), expr[idx + 1..].trim()));
                }
                ternary_depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// Splits top-level `if cond { then } else { alt }` (or `else if ...`).
fn split_top_level_if_else(expr: &str) -> Option<(&str, &str)> {
    let rest = expr.strip_prefix("if")?;
    if !rest
        .chars()
        .next()
        .is_some_and(|c| c.is_whitespace() || c == '(')
    {
        return None;
    }
    let open = expr.find('{')?;
    let (then_block, after_then) = extract_braced_block(expr, open)?;
    let tail = expr[after_then..].trim_start();
    let after_else = tail.strip_prefix("else")?;
    if after_else.chars().next().is_none_or(is_slint_ident_char) {
        return None;
    }
    Some((then_block.trim(), after_else.trim()))
}

fn is_wordmark_size_ref(expr: &str) -> bool {
    let s = unwrap_single_literal(expr);
    let Some(after_root) = s.strip_prefix("root") else {
        return false;
    };
    let Some(after_dot) = after_root.trim_start().strip_prefix('.') else {
        return false;
    };
    after_dot.trim() == "size"
}

fn expr_all_branches_use_token(expr: &str, token_prefix: &str, allow_wordmark_size: bool) -> bool {
    let s = unwrap_single_literal(expr);
    if s.is_empty() {
        return false;
    }
    if token_prefix == "type-" && has_raw_font_dimension_literal(s) {
        return false;
    }
    if let Some((then_branch, else_branch)) = split_top_level_ternary(s) {
        return expr_all_branches_use_token(then_branch, token_prefix, allow_wordmark_size)
            && expr_all_branches_use_token(else_branch, token_prefix, allow_wordmark_size);
    }
    if let Some((then_branch, else_branch)) = split_top_level_if_else(s) {
        return expr_all_branches_use_token(then_branch, token_prefix, allow_wordmark_size)
            && expr_all_branches_use_token(else_branch, token_prefix, allow_wordmark_size);
    }
    // Check parenthesized conditionals inside products like `(cond ? a : b) * 1rem`.
    if let Some(open) = s.find('(') {
        let mut depth = 0_usize;
        for (offset, b) in s.as_bytes()[open..].iter().enumerate() {
            if *b == b'(' {
                depth += 1;
            } else if *b == b')' {
                depth -= 1;
                if depth == 0 {
                    let inner = &s[open + 1..open + offset];
                    if (split_top_level_ternary(inner).is_some()
                        || split_top_level_if_else(inner).is_some())
                        && !expr_all_branches_use_token(inner, token_prefix, allow_wordmark_size)
                    {
                        return false;
                    }
                    break;
                }
            }
        }
    }
    !find_tokens_member_offsets(s, token_prefix, false).is_empty()
        || (allow_wordmark_size && is_wordmark_size_ref(s))
}

fn check_typography(
    rel: &str,
    stripped: &str,
    bindings: &[Binding],
    is_controls: bool,
    violations: &mut Vec<String>,
) {
    let wordmark_span = if is_controls {
        find_component_byte_span(stripped, "Wordmark")
    } else {
        None
    };
    for binding in bindings {
        if binding.lhs == "font-size" {
            let in_wordmark = wordmark_span.is_some_and(|(start, end)| {
                binding.byte_offset >= start && binding.byte_offset < end
            });
            if !expr_all_branches_use_token(&binding.rhs, "type-", in_wordmark) {
                violations.push(format!(
                    "{rel}:{}: [typography-token] untokenized `font-size: {}`. Recommended fix: bind `Tokens.type-* * 1rem` from `{TOKENS_FILE}`.",
                    binding.line, binding.rhs
                ));
            }
        } else if binding.lhs == "font-weight"
            && !expr_all_branches_use_token(&binding.rhs, "weight-", false)
        {
            violations.push(format!(
                "{rel}:{}: [typography-token] untokenized `font-weight: {}`. Recommended fix: bind `Tokens.weight-regular`, `Tokens.weight-semibold`, or `Tokens.weight-bold` from `{TOKENS_FILE}`.",
                binding.line, binding.rhs
            ));
        }
    }
}

/// Collects `import { Orig as Alias }` local-to-exported component name mappings.
fn collect_import_aliases(raw_src: &str) -> BTreeMap<String, String> {
    let mut aliases = BTreeMap::new();
    for (_, stmt) in collect_import_statements(&strip_comments_only(raw_src)) {
        let Some(open) = stmt.find('{') else {
            continue;
        };
        let Some(close_rel) = stmt[open..].find('}') else {
            continue;
        };
        for item in stmt[open + 1..open + close_rel].split(',') {
            let parts: Vec<&str> = item.split_whitespace().collect();
            if parts.len() == 3 && parts[1] == "as" {
                aliases.insert(parts[2].to_owned(), parts[0].to_owned());
            }
        }
    }
    aliases
}

fn collect_import_statements(no_comments: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut line = 1_usize;
    let mut stmt = String::new();
    let mut start_line = 1_usize;
    let mut in_import = false;

    let bytes = no_comments.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        let ch = no_comments[i..].chars().next().unwrap_or(' ');
        if ch == '\n' {
            line += 1;
            if in_import {
                stmt.push(' ');
            }
            i += 1;
            continue;
        }
        if !in_import {
            let rest = &no_comments[i..];
            let prev_ok = i == 0
                || no_comments[..i]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_slint_ident_char(c));
            if prev_ok
                && rest.starts_with("import")
                && rest
                    .get("import".len()..)
                    .and_then(|s| s.chars().next())
                    .is_some_and(|c| !is_slint_ident_char(c))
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
            out.push((start_line, std::mem::take(&mut stmt)));
            in_import = false;
        } else {
            stmt.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

/// Scans complete top-level `import { ... } from "std-widgets.slint";`
/// statements (including compact `import{`) across line breaks while checking
/// the actual module specifier so local modules exporting a `Button` are never
/// misclassified.
fn check_std_widget_imports(
    rel: &str,
    raw_src: &str,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let no_comments = strip_comments_only(raw_src);
    for (start_line, stmt) in collect_import_statements(&no_comments) {
        inspect_import_stmt(rel, start_line, &stmt, seen_std_widgets, violations);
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
    let Some(close_rel) = stmt[open..].find('}') else {
        return;
    };
    let after_brace = &stmt[open + close_rel + 1..];
    let Some(q1) = after_brace.find('"') else {
        return;
    };
    let Some(q2_rel) = after_brace[q1 + 1..].find('"') else {
        return;
    };
    let module_path = &after_brace[q1 + 1..q1 + 1 + q2_rel];
    if module_path != "std-widgets.slint" {
        return;
    }
    let list = &stmt[open + 1..open + close_rel];
    for item in list.split(',') {
        let widget = item.split_whitespace().next().unwrap_or("");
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
/// character stream (including same-line and nested instances) and requires a
/// root-level non-empty `label:` binding on each one.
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
        let prev_ok = i == 0
            || stripped[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !is_slint_ident_char(c));
        if prev_ok && rest.starts_with("IconButton") {
            let after_name = i + "IconButton".len();
            let after_ok = after_name == bytes.len()
                || stripped[after_name..]
                    .chars()
                    .next()
                    .is_none_or(|c| !is_slint_ident_char(c));
            let is_definition = stripped[..i].trim_end().ends_with("component");
            if after_ok && !is_definition {
                let mut scan = after_name;
                while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
                    scan += 1;
                }
                if scan < bytes.len()
                    && bytes[scan] == b'{'
                    && let Some((body, _)) = extract_braced_block(stripped, scan)
                {
                    let root_bindings = collect_bindings(body);
                    let has_label = root_bindings.iter().any(|b| {
                        b.depth == 1 && b.lhs == "label" && is_non_empty_label_expr(&b.rhs)
                    });
                    if !has_label {
                        violations.push(format!(
                            "{rel}:{line}: [accessible-control-semantics] `IconButton` instantiation is missing a non-empty `label:`. Recommended fix: set an explicit non-empty `label:` string so `accessible-label` is never empty."
                        ));
                    }
                    // Continue scanning inside the outer body so nested IconButton
                    // instantiations are also validated.
                    line += stripped[i..=scan].bytes().filter(|&b| b == b'\n').count();
                    i = scan + 1;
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

/// Shared primitives in `controls.slint` whose root element (`depth == 1`) must
/// declare a non-`none` `accessible-role`, a non-empty `accessible-label`, and
/// the listed accessible state/value bindings.
const ROOT_SEMANTIC_SPECS: &[(&str, &[&str])] = &[
    ("ActionButton", &["accessible-enabled"]),
    ("PrimaryButton", &["accessible-enabled"]),
    ("LinkButton", &["accessible-enabled"]),
    ("IconButton", &["accessible-enabled"]),
    (
        "ToggleChip",
        &[
            "accessible-enabled",
            "accessible-checkable",
            "accessible-checked",
        ],
    ),
    (
        "CheckField",
        &[
            "accessible-enabled",
            "accessible-checkable",
            "accessible-checked",
        ],
    ),
    (
        "TextField",
        &[
            "accessible-enabled",
            "accessible-read-only",
            "accessible-value",
        ],
    ),
    ("WorkspaceSwitch", &[]),
    ("Segmented", &["accessible-enabled"]),
    ("InspectorTabs", &[]),
    ("FactRow", &[]),
    (
        "Bar",
        &[
            "accessible-value",
            "accessible-value-minimum",
            "accessible-value-maximum",
        ],
    ),
    ("StatusBadge", &[]),
];

fn check_controls_semantics(rel: &str, stripped: &str, violations: &mut Vec<String>) {
    for &(component, required_root_props) in ROOT_SEMANTIC_SPECS {
        let Some((start, _, _, _, body)) = find_component_block(stripped, component) else {
            violations.push(format!(
                "{rel}:1: [accessible-control-semantics] expected exported component `{component}` in `{CONTROLS_FILE}`. Recommended fix: restore `{component}` with explicit root `accessible-role` and `accessible-label`."
            ));
            continue;
        };
        let bindings = collect_bindings(body);
        let has_root_role = bindings.iter().any(|b| {
            b.depth == 1 && b.lhs == "accessible-role" && normalize_role(&b.rhs) != "none"
        });
        let has_root_label = bindings.iter().any(|b| {
            b.depth == 1 && b.lhs == "accessible-label" && is_non_empty_label_expr(&b.rhs)
        });
        if !has_root_role || !has_root_label {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `{component}` root must declare non-`none` `accessible-role:` and non-empty `accessible-label:`. Recommended fix: bind semantic role and non-empty label on the component root in `{CONTROLS_FILE}`."
            ));
        }
        for &prop in required_root_props {
            let ok = bindings.iter().any(|b| {
                b.depth == 1
                    && b.lhs == prop
                    && if prop == "accessible-checkable" {
                        unwrap_single_literal(&b.rhs) == "true"
                    } else {
                        !unwrap_single_literal(&b.rhs).is_empty()
                    }
            });
            if !ok {
                violations.push(format!(
                    "{rel}:{start}: [accessible-control-semantics] `{component}` root is missing state/value binding `{prop}:`. Recommended fix: preserve `{prop}` on the component root in `{CONTROLS_FILE}`."
                ));
            }
        }
    }

    check_compound_item_semantics(
        rel,
        stripped,
        "Segmented",
        "radio-button",
        &[
            ("accessible-checkable", Some("true")),
            ("accessible-checked", None),
            ("accessible-enabled", None),
        ],
        violations,
    );
    for tab_component in ["WorkspaceSwitch", "InspectorTabs"] {
        check_compound_item_semantics(
            rel,
            stripped,
            tab_component,
            "tab",
            &[
                ("accessible-item-selectable", Some("true")),
                ("accessible-item-selected", None),
            ],
            violations,
        );
    }
    check_dialog_and_status_semantics(rel, stripped, violations);
}

fn renders_unhidden_root_text(bindings: &[Binding], scopes: &[ParsedScope]) -> bool {
    let parent_of: BTreeMap<usize, Option<usize>> =
        scopes.iter().map(|s| (s.id, s.parent_id)).collect();
    let hidden_ids: BTreeSet<usize> = bindings
        .iter()
        .filter(|b| b.lhs == "visible" && unwrap_single_literal(&b.rhs) == "false")
        .map(|b| b.element_id)
        .collect();
    let is_hidden = |mut id: usize| -> bool {
        loop {
            if hidden_ids.contains(&id) {
                return true;
            }
            match parent_of.get(&id).copied().flatten() {
                Some(p) => id = p,
                None => return false,
            }
        }
    };
    bindings.iter().any(|b| {
        b.element_name == "Text"
            && b.lhs == "text"
            && b.rhs.contains("root.text")
            && !is_hidden(b.element_id)
    })
}

fn check_dialog_and_status_semantics(rel: &str, stripped: &str, violations: &mut Vec<String>) {
    // DialogCard wraps an inner card Rectangle (depth 2) inside a transparent
    // centering wrapper (depth 1); require non-`none` role and non-empty label
    // on the inner card element itself (`depth == 2`).
    if let Some((start, _, _, _, body)) = find_component_block(stripped, "DialogCard") {
        let bindings = collect_bindings(body);
        let mut by_inner_card: BTreeMap<usize, Vec<&Binding>> = BTreeMap::new();
        for b in bindings.iter().filter(|b| b.depth == 2) {
            by_inner_card.entry(b.element_id).or_default().push(b);
        }
        let has_labeled_group = by_inner_card.values().any(|eb| {
            let has_role = eb
                .iter()
                .any(|b| b.lhs == "accessible-role" && normalize_role(&b.rhs) != "none");
            let has_label = eb
                .iter()
                .any(|b| b.lhs == "accessible-label" && is_non_empty_label_expr(&b.rhs));
            has_role && has_label
        });
        if !has_labeled_group {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `DialogCard` inner card must declare non-`none` `accessible-role:` and non-empty `accessible-label:` on the same card element. Recommended fix: preserve `accessible-role: groupbox` and `accessible-label: root.title` on the inner card."
            ));
        }
    } else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `DialogCard` in `{CONTROLS_FILE}`. Recommended fix: restore `DialogCard`."
        ));
    }

    // Verify status surfaces convey meaning via visible text + indicator, never color alone.
    if let Some((start, _, _, _, body)) = find_component_block(stripped, "InlineNotice") {
        let (bindings, scopes) = collect_bindings_and_scopes(body);
        let has_dot = scopes.iter().any(|s| s.name == "StatusDot");
        let has_visible_text = renders_unhidden_root_text(&bindings, &scopes);
        let has_live = bindings.iter().any(|b| {
            if b.lhs != "accessible-live-region" {
                return false;
            }
            let lit = unwrap_single_literal(&b.rhs);
            lit.strip_prefix("AccessibleLiveRegion.").unwrap_or(lit) == "polite"
        });
        if !has_dot || !has_visible_text || !has_live {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `InlineNotice` must pair `StatusDot` + visible `Text` bound to `root.text` and `accessible-live-region: polite`. Recommended fix: preserve non-color indicator, visible message text, and polite live announcement."
            ));
        }
    }
    if let Some((start, _, _, _, body)) = find_component_block(stripped, "StatusBadge") {
        let (bindings, scopes) = collect_bindings_and_scopes(body);
        if !renders_unhidden_root_text(&bindings, &scopes) {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `StatusBadge` must render an unhidden `Text` element whose `text:` binds `root.text` alongside its dot. Recommended fix: never communicate status by color alone."
            ));
        }
    }
}

fn check_compound_item_semantics(
    rel: &str,
    stripped: &str,
    component: &str,
    expected_item_role: &str,
    required_props: &[(&str, Option<&str>)],
    violations: &mut Vec<String>,
) {
    let Some((start, _, _, _, body)) = find_component_block(stripped, component) else {
        return;
    };
    let (bindings, scopes) = collect_bindings_and_scopes(body);
    let repeater_ids: Vec<usize> = scopes
        .iter()
        .filter(|s| s.is_repeater)
        .map(|s| s.id)
        .collect();
    let mut by_element: BTreeMap<usize, Vec<&Binding>> = BTreeMap::new();
    for b in &bindings {
        by_element.entry(b.element_id).or_default().push(b);
    }
    let all_repeaters_complete = !repeater_ids.is_empty()
        && repeater_ids.iter().all(|id| {
            let Some(eb) = by_element.get(id) else {
                return false;
            };
            let has_role = eb.iter().any(|b| {
                b.lhs == "accessible-role" && normalize_role(&b.rhs) == expected_item_role
            });
            let has_label = eb
                .iter()
                .any(|b| b.lhs == "accessible-label" && is_non_empty_label_expr(&b.rhs));
            let has_all_props = required_props.iter().all(|&(prop, expected_val)| {
                eb.iter().any(|b| {
                    b.lhs == prop
                        && match expected_val {
                            Some(v) => unwrap_single_literal(&b.rhs) == v,
                            None => !unwrap_single_literal(&b.rhs).is_empty(),
                        }
                })
            });
            has_role && has_label && has_all_props
        });
    if !all_repeaters_complete {
        let prop_names: Vec<&str> = required_props.iter().map(|&(p, _)| p).collect();
        violations.push(format!(
            "{rel}:{start}: [accessible-control-semantics] every `{component}` repeated item template must declare `accessible-role: {expected_item_role}`, non-empty `accessible-label:`, and {} on the item element itself. Recommended fix: preserve item role, label, and state bindings on every repeated item in `{CONTROLS_FILE}`.",
            prop_names.join(", ")
        ));
    }
}

fn check_stage_semantics(rel: &str, stripped: &str, violations: &mut Vec<String>) {
    let Some((start, _, _, _, body)) = find_component_block(stripped, "Scrubber") else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `Scrubber` in `{STAGE_FILE}`. Recommended fix: restore `Scrubber` with slider role, label, and value semantics."
        ));
        return;
    };
    let bindings = collect_bindings(body);
    let has_role = bindings
        .iter()
        .any(|b| b.depth == 1 && b.lhs == "accessible-role" && normalize_role(&b.rhs) == "slider");
    let has_label = bindings
        .iter()
        .any(|b| b.depth == 1 && b.lhs == "accessible-label" && is_non_empty_label_expr(&b.rhs));
    if !has_role || !has_label {
        violations.push(format!(
            "{rel}:{start}: [accessible-control-semantics] `Scrubber` root must declare `accessible-role: slider` and non-empty `accessible-label:`. Recommended fix: preserve slider role and label in `{STAGE_FILE}`."
        ));
    }
    for prop in [
        "accessible-enabled",
        "accessible-value",
        "accessible-value-minimum",
        "accessible-value-maximum",
        "accessible-value-step",
    ] {
        let ok = bindings
            .iter()
            .any(|b| b.depth == 1 && b.lhs == prop && !unwrap_single_literal(&b.rhs).is_empty());
        if !ok {
            violations.push(format!(
                "{rel}:{start}: [accessible-control-semantics] `Scrubber` root is missing state/value binding `{prop}:`. Recommended fix: preserve `{prop}` on `Scrubber` in `{STAGE_FILE}`."
            ));
        }
    }
}

/// Locates `export <ws> component <ws> <name> ... { ... }` across arbitrary
/// whitespace and line breaks, returning `(start_line, decl_start, open_brace, end_idx, block)`.
fn find_component_block<'a>(
    text: &'a str,
    name: &str,
) -> Option<(usize, usize, usize, usize, &'a str)> {
    let mut scan = 0_usize;
    while let Some(pos) = text[scan..].find("export") {
        let abs = scan + pos;
        let before_ok = abs == 0
            || text[..abs]
                .chars()
                .next_back()
                .is_none_or(|c| !is_slint_ident_char(c));
        let after_export = abs + "export".len();
        scan = after_export;
        if !before_ok {
            continue;
        }
        let ws1 = text[after_export..].trim_start();
        if ws1.len() == text[after_export..].len() {
            continue;
        }
        let Some(after_comp) = ws1.strip_prefix("component") else {
            continue;
        };
        let ws2 = after_comp.trim_start();
        if ws2.len() == after_comp.len() {
            continue;
        }
        let Some(after_name) = ws2.strip_prefix(name) else {
            continue;
        };
        let after_name_ok = after_name
            .chars()
            .next()
            .is_none_or(|c| !is_slint_ident_char(c));
        if !after_name_ok {
            continue;
        }
        let after_name_offset = text.len() - after_name.len();
        let open = text[after_name_offset..].find('{')? + after_name_offset;
        let (block, end_idx) = extract_braced_block(text, open)?;
        let start_line = 1 + text[..abs].bytes().filter(|&b| b == b'\n').count();
        return Some((start_line, abs, open, end_idx, block));
    }
    None
}

fn find_component_byte_span(stripped: &str, name: &str) -> Option<(usize, usize)> {
    let (_, start, _, end, _) = find_component_block(stripped, name)?;
    Some((start, end))
}

fn contains_named_color(haystack: &str, word: &str) -> bool {
    let mut offset = 0_usize;
    while let Some(pos) = haystack[offset..].find(word) {
        let abs = offset + pos;
        let prev_char = haystack[..abs].chars().next_back();
        let prev_non_ws = haystack[..abs].trim_end().chars().next_back();
        let before_ok =
            prev_char.is_none_or(|c| !is_slint_ident_char(c)) && prev_non_ws != Some('.');
        let after = abs + word.len();
        let after_ok = haystack[after..]
            .chars()
            .next()
            .is_none_or(|c| !is_slint_ident_char(c));
        if before_ok && after_ok {
            return true;
        }
        offset = after;
    }
    false
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_slint_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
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
                /* Outer /* nested comment */ #123456 and Tokens.brand and font-size: 9px; */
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
                    Text {
                        text: "block";
                        color: Tokens.text;
                        font-size: { Tokens.type-caption * 1rem }
                        font-weight: { Tokens.weight-regular };
                    }
                    property <string> café: "Ready";
                    IconButton { label: "Previous"; icon: "M 0 0"; } IconButton { label: { "Next" } icon: "M 1 1"; }
                    IconButton { label: "Say \"Go\""; icon: "M 2 2"; }
                }
                import { Button } from "./local-controls.slint";
                component ColorOwner inherits Rectangle {
                    in property <color> tint: Tokens.surface;
                    in property <brush> red: Tokens.surface;
                    background: root . red;
                }
                component StringOwner inherits Rectangle {
                    in property <string> red: "ok";
                    property <string> tint: root.red;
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
    fn wordmark_byte_span_allows_multiline_header_and_blocks_same_line_sibling() {
        // Controlled fixture breaking across `export`, `component`, `Wordmark`, and `{`.
        let allowed_fixture = r#"
export
    component
    Wordmark
    inherits HorizontalLayout
{
    in property <length> size: Tokens.type-subtitle * 1rem;
    Text {
        text: "splot";
        color: Tokens.brand;
        font-size: root.size;
        font-weight: Tokens.weight-bold;
    }
}
"#;
        let stripped = strip_comments_and_strings(allowed_fixture);
        let bindings = collect_bindings(&stripped);
        let mut violations = Vec::new();
        check_brand_and_gradients(CONTROLS_FILE, &stripped, true, &mut violations);
        check_typography(CONTROLS_FILE, &stripped, &bindings, true, &mut violations);
        assert!(
            violations.is_empty(),
            "multiline Wordmark header must remain inside permitted brand/font-size span, got: {violations:#?}"
        );

        // Sibling component starting on the same line as Wordmark's closing brace is NOT exempt.
        let sibling_same_line = format!(
            "{} export component Sibling inherits Rectangle {{ background: Tokens.brand; }}\n",
            allowed_fixture.trim_end()
        );
        let stripped_sib = strip_comments_and_strings(&sibling_same_line);
        let mut sib_violations = Vec::new();
        check_brand_and_gradients(CONTROLS_FILE, &stripped_sib, true, &mut sib_violations);
        assert!(
            sib_violations
                .iter()
                .any(|v| v.contains("brand-wordmark-only")),
            "Tokens.brand on the same line after Wordmark's closing brace must fail, got: {sib_violations:#?}"
        );
    }

    #[test]
    fn failing_fixtures_catch_raw_chrome_colors_brand_typography_and_std_widgets() {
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
                "crates/studio-app/ui/bad-custom-color-prop.slint",
                "export component Bad inherits Rectangle { property <color> bad-tint: red; background: root.bad-tint; }",
                "chrome-color-literal",
            ),
            (
                "crates/studio-app/ui/bad-uninit-brush-input.slint",
                "component Chip inherits Rectangle { in property <brush> tint; background: root.tint; }\nexport component Bad inherits Rectangle { Chip { tint: yellow; } }",
                "chrome-color-literal",
            ),
            (
                "crates/studio-app/ui/bad-brand.slint",
                "export component Bad inherits Rectangle { background: Tokens.brand; }",
                "brand-wordmark-only",
            ),
            (
                "crates/studio-app/ui/bad-spaced-brand.slint",
                "export component Bad inherits Rectangle { background: Tokens . brand; }",
                "brand-wordmark-only",
            ),
            (
                "crates/studio-app/ui/bad-interpolated-brand.slint",
                "export component Bad inherits Text { text: \"\\{root.describe(Tokens.brand)}\"; }",
                "brand-wordmark-only",
            ),
            (
                "crates/studio-app/ui/bad-inline-font-size.slint",
                "export component Bad inherits Text { font-size: 14px; }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-block-font-size.slint",
                "export component Bad inherits Text { font-size: { 14px } }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-conditional-font-size.slint",
                "export component Bad inherits Text { font-size: root.compact ? 14px : Tokens.type-body * 1rem; }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-font-weight.slint",
                "export component Bad inherits Text { font-weight: 700; }",
                "typography-token",
            ),
            (
                "crates/studio-app/ui/bad-widget.slint",
                "import { Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
                "raw-std-widget-import",
            ),
            (
                "crates/studio-app/ui/bad-compact-import.slint",
                "import{ Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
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
    fn cross_file_imported_brush_input_catches_raw_named_color() {
        let files = vec![
            (
                "crates/studio-app/ui/chip.slint".to_owned(),
                "export component Chip inherits Rectangle { in property <brush> tint; background: root.tint; }".to_owned(),
            ),
            (
                "crates/studio-app/ui/consumer.slint".to_owned(),
                "import { Chip } from \"chip.slint\";\nexport component Consumer inherits Rectangle { Chip { tint: yellow; } }".to_owned(),
            ),
        ];
        let violations = check_sources(&files);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("consumer.slint") && v.contains("chrome-color-literal")),
            "cross-file imported Chip.tint: yellow must fail chrome-color-literal, got: {violations:#?}"
        );
    }

    #[test]
    fn failing_icon_button_fixtures_catch_missing_blank_escaped_unicode_and_nested_labels() {
        let cases = [
            (
                "crates/studio-app/ui/bad-icon.slint",
                "export component Bad inherits Rectangle { IconButton { icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-empty-icon-label.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"\"; icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-paren-empty-icon-label.slint",
                "export component Bad inherits Rectangle { IconButton { label: (\"\"); icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-escaped-ws-icon-label.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"\\n\\t\"; icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-unicode-ws-icon-label.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"\u{00A0}\"; icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-whitespace-block-icon-label.slint",
                "export component Bad inherits Rectangle { IconButton { label: { \"   \" } icon: \"M 0 0\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-second-icon-same-line.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"Ok\"; icon: \"M 0 0\"; } IconButton { icon: \"M 1 1\"; } }",
            ),
            (
                "crates/studio-app/ui/bad-nested-icon.slint",
                "export component Bad inherits Rectangle { IconButton { label: \"Outer\"; IconButton { icon: \"M 1 1\"; } } }",
            ),
        ];

        for (file, src) in cases {
            let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
            assert!(
                violations.iter().any(|v| v.contains(file)
                    && v.contains("accessible-control-semantics")
                    && v.contains("Recommended fix:")),
                "fixture {file} should fail accessible-control-semantics, got: {violations:#?}"
            );
        }
    }

    /// Replaces the first occurrence of `needle` strictly inside the body of the
    /// named exported component, locating the component by tokens rather than exact header whitespace.
    fn replace_in_component(src: &str, component: &str, needle: &str, replacement: &str) -> String {
        let (_, _, open, end, _) = find_component_block(src, component)
            .unwrap_or_else(|| unreachable!("component missing: {component}"));
        let body = &src[open..end];
        let rel = body
            .find(needle)
            .unwrap_or_else(|| unreachable!("needle missing in {component}: {needle}"));
        let mut out = String::with_capacity(src.len() + replacement.len());
        out.push_str(&src[..open + rel]);
        out.push_str(replacement);
        out.push_str(&src[open + rel + needle.len()..]);
        assert_ne!(out, src, "mutation in {component} must modify source");
        out
    }

    #[test]
    fn controls_root_semantics_reject_missing_roles_blank_labels_and_state_value_regressions() {
        let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
            .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

        // Removing IconButton root role fails even when child Path declares `accessible-role: none;`.
        let missing_role = replace_in_component(
            &real_controls,
            "IconButton",
            "    accessible-role: button;\n",
            "",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), missing_role)])
                .iter()
                .any(|v| v.contains("`IconButton` root must declare non-`none`")),
            "removing IconButton root accessible-role must fail"
        );

        // Code-block `{ none }` role is rejected, while root `{ true }` checkable on CheckField passes.
        let braced_none_role = replace_in_component(
            &real_controls,
            "ActionButton",
            "    accessible-role: button;",
            "    accessible-role: { none };",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), braced_none_role)])
                .iter()
                .any(|v| v.contains("`ActionButton` root must declare non-`none`")),
            "code-block accessible-role: {{ none }} must fail"
        );
        let braced_checkable = replace_in_component(
            &real_controls,
            "CheckField",
            "    accessible-checkable: true;",
            "    accessible-checkable: { true };",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), braced_checkable)]).is_empty(),
            "root code-block accessible-checkable: {{ true }} on CheckField must pass"
        );

        // Blank accessible-label on a shared primitive fails.
        let blank_label = replace_in_component(
            &real_controls,
            "WorkspaceSwitch",
            "    accessible-label: \"Workspace\";",
            "    accessible-label: \"\";",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), blank_label)])
                .iter()
                .any(|v| v.contains("`WorkspaceSwitch` root must declare")),
            "blank accessible-label on WorkspaceSwitch must fail"
        );

        // Removing CheckField state binding (`accessible-checked`) fails.
        let missing_checked = replace_in_component(
            &real_controls,
            "CheckField",
            "    accessible-checked: root.checked;\n",
            "",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), missing_checked)])
                .iter()
                .any(|v| v.contains(
                    "`CheckField` root is missing state/value binding `accessible-checked:`"
                )),
            "removing CheckField accessible-checked must fail"
        );

        // Removing TextField value binding (`accessible-value <=> root.text;`) fails.
        let missing_value = replace_in_component(
            &real_controls,
            "TextField",
            "    accessible-value <=> root.text;\n",
            "",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), missing_value)])
                .iter()
                .any(|v| v.contains(
                    "`TextField` root is missing state/value binding `accessible-value:`"
                )),
            "removing TextField accessible-value must fail"
        );
    }

    #[test]
    fn status_badge_inline_notice_and_dialog_card_require_visible_inner_semantics() {
        let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
            .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

        // StatusBadge changing visible Text to `""` OR hiding Text with `visible: false` fails.
        let empty_badge_text = replace_in_component(
            &real_controls,
            "StatusBadge",
            "        Text {\n            text: root.text;",
            "        Text {\n            text: \"\";",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), empty_badge_text)])
                .iter()
                .any(|v| v.contains("`StatusBadge` must render an unhidden `Text`")),
            "StatusBadge with empty visible Text must fail"
        );
        let hidden_badge_text = replace_in_component(
            &real_controls,
            "StatusBadge",
            "        Text {\n            text: root.text;",
            "        Text {\n            visible: false;\n            text: root.text;",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), hidden_badge_text)])
                .iter()
                .any(|v| v.contains("`StatusBadge` must render an unhidden `Text`")),
            "StatusBadge with visible: false Text must fail"
        );

        // InlineNotice blanking its Text message fails even with StatusDot + polite live region.
        let empty_notice_text = replace_in_component(
            &real_controls,
            "InlineNotice",
            "text: root.text;",
            "text: \"\";",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), empty_notice_text)])
                .iter()
                .any(|v| v.contains("`InlineNotice` must pair")),
            "InlineNotice with blank Text must fail"
        );

        // DialogCard moving both role and label to the outer wrapper (leaving inner card unlabeled) fails.
        let wrapper_only_dialog = replace_in_component(
            &replace_in_component(
                &replace_in_component(
                    &real_controls,
                    "DialogCard",
                    "    background: transparent;\n",
                    "    background: transparent;\n    accessible-role: groupbox;\n    accessible-label: root.title;\n",
                ),
                "DialogCard",
                "        accessible-role: groupbox;\n",
                "",
            ),
            "DialogCard",
            "        accessible-label: root.title;\n",
            "",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), wrapper_only_dialog)])
                .iter()
                .any(|v| v.contains("`DialogCard` inner card must declare")),
            "DialogCard with role/label only on outer wrapper must fail"
        );
    }

    #[test]
    fn compound_repeaters_and_stage_scrubber_semantics_hold_per_element() {
        let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
            .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

        // Segmented moving accessible-label from repeated item onto nested Text fails.
        let split_segmented = replace_in_component(
            &replace_in_component(
                &real_controls,
                "Segmented",
                "                accessible-label: option;\n",
                "",
            ),
            "Segmented",
            "                Text {\n                    text: option;",
            "                Text {\n                    text: option;\n                    accessible-label: option;",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), split_segmented)])
                .iter()
                .any(|v| v.contains("every `Segmented` repeated item template must declare")),
            "Segmented label on child Text instead of radio-button item must fail"
        );

        // Adding a second unlabeled repeater to Segmented fails (all repeaters must be complete).
        let second_unlabeled_repeater = replace_in_component(
            &real_controls,
            "Segmented",
            "        HorizontalLayout {",
            "        HorizontalLayout {\n            for extra in root.options: Rectangle { accessible-role: radio-button; }",
        );
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), second_unlabeled_repeater)])
                .iter()
                .any(|v| v.contains("every `Segmented` repeated item template must declare")),
            "adding an unlabeled second repeater in Segmented must fail"
        );

        // Scrubber accepts qualified `AccessibleRole.slider` and underscore `accessible_value_step`,
        // while rejecting missing `accessible-value`.
        let real_stage = fs::read_to_string(root().join(STAGE_FILE))
            .unwrap_or_else(|e| unreachable!("cannot read stage.slint: {e}"));
        let alt_scrubber = replace_in_component(
            &replace_in_component(
                &real_stage,
                "Scrubber",
                "    accessible-role: slider;",
                "    accessible-role: AccessibleRole.slider;",
            ),
            "Scrubber",
            "    accessible-value-step: root.step;",
            "    accessible_value_step: root.step;",
        );
        assert!(
            check_sources(&[(STAGE_FILE.to_owned(), alt_scrubber)]).is_empty(),
            "Scrubber with AccessibleRole.slider and accessible_value_step must pass"
        );

        let missing_scrubber_val = replace_in_component(
            &real_stage,
            "Scrubber",
            "    accessible-value: root.value-text;\n",
            "",
        );
        assert!(
            check_sources(&[(STAGE_FILE.to_owned(), missing_scrubber_val)])
                .iter()
                .any(|v| v.contains(
                    "`Scrubber` root is missing state/value binding `accessible-value:`"
                )),
            "removing Scrubber accessible-value must fail"
        );
    }
}
