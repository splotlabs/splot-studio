// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Source headers and dependency boundaries checked by `ci`.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::run::{capture, root};

const HEADER: [&str; 2] = [
    "// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0",
    "// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>",
];

/// Every `.rs` and `.slint` file under `crates/` and `xtask/` that is tracked
/// or not yet ignored must start with the two SPDX header lines.
pub fn headers() -> Result<(), String> {
    println!("\n==> check: SPDX headers");
    let listing = capture(
        "git",
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "crates",
            "xtask",
        ],
    )?;
    let mut checked = 0_usize;
    let mut bad = Vec::new();
    for path in listing.lines().filter(|p| is_source(p)) {
        let full = root().join(path);
        if !full.exists() {
            continue; // tracked but deleted in the working tree
        }
        let text = fs::read_to_string(&full).map_err(|e| format!("cannot read {path}: {e}"))?;
        let mut lines = text.lines();
        if lines.next() != Some(HEADER[0]) || lines.next() != Some(HEADER[1]) {
            bad.push(path);
        }
        checked += 1;
    }
    if checked == 0 {
        return Err("no .rs/.slint files found to check; is git listing the repository?".into());
    }
    if bad.is_empty() {
        println!("ok: {checked} files carry the SPDX header");
        Ok(())
    } else {
        Err(format!(
            "missing the two-line SPDX header: {}",
            bad.join(", ")
        ))
    }
}

fn is_source(path: &str) -> bool {
    let extension = Path::new(path).extension();
    extension.is_some_and(|e| e == "rs" || e == "slint")
}

/// The resolved package graph from `cargo metadata`.
struct Graph {
    /// package id -> name
    names: HashMap<String, String>,
    /// package id -> ids of its direct dependencies (all kinds, all targets)
    deps: HashMap<String, Vec<String>>,
}

impl Graph {
    fn parse(meta: &Value) -> Result<Self, String> {
        let strings =
            |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let mut names = HashMap::new();
        for package in meta
            .get("packages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(id), Some(name)) = (strings(package, "id"), strings(package, "name")) {
                names.insert(id, name);
            }
        }
        let mut deps = HashMap::new();
        let nodes = meta.pointer("/resolve/nodes").and_then(Value::as_array);
        for node in nodes.ok_or("cargo metadata has no resolve graph")? {
            let Some(id) = strings(node, "id") else {
                continue;
            };
            let children = node.get("dependencies").and_then(Value::as_array);
            let children = children.into_iter().flatten().filter_map(Value::as_str);
            deps.insert(id, children.map(str::to_owned).collect());
        }
        Ok(Self { names, deps })
    }

    fn id_of(&self, name: &str) -> Result<&String, String> {
        let mut found = self
            .names
            .iter()
            .filter(|(id, n)| *n == name && id.starts_with("path+"));
        found
            .next()
            .map(|(id, _)| id)
            .ok_or_else(|| format!("workspace package {name} not found"))
    }

    /// Names of every package reachable from `name`, excluding itself.
    fn closure(&self, name: &str) -> Result<BTreeSet<&str>, String> {
        let mut seen: BTreeSet<&String> = BTreeSet::new();
        let mut stack = vec![self.id_of(name)?];
        while let Some(id) = stack.pop() {
            for child in self.deps.get(id).into_iter().flatten() {
                if seen.insert(child) {
                    stack.push(child);
                }
            }
        }
        Ok(seen
            .into_iter()
            .filter_map(|id| self.names.get(id).map(String::as_str))
            .collect())
    }
}

/// Enforces the crate boundaries from AGENTS.md on the resolved graph.
pub fn dependency_direction(metadata: &Value) -> Result<(), String> {
    println!("\n==> check: dependency direction");
    let violations = violations(&Graph::parse(metadata)?)?;
    if violations.is_empty() {
        println!("ok: dependency direction holds");
        Ok(())
    } else {
        Err(format!(
            "dependency direction violated: {}",
            violations.join("; ")
        ))
    }
}

/// Verifies that `DESIGN.md` and `crates/studio-app/ui/tokens.slint` stay in
/// exact 1:1 token-name parity and meet WCAG 2.1 AA contrast in Light and Dark.
pub fn design_contract() -> Result<(), String> {
    println!("\n==> check: design contract");
    let tokens_path = root().join("crates/studio-app/ui/tokens.slint");
    let design_path = root().join("DESIGN.md");
    let tokens_src = fs::read_to_string(&tokens_path)
        .map_err(|e| format!("cannot read {}: {e}", tokens_path.display()))?;
    let design_md = fs::read_to_string(&design_path)
        .map_err(|e| format!("cannot read {}: {e}", design_path.display()))?;
    let count = check_design_contract(&tokens_src, &design_md)?;
    println!("ok: {count} design tokens match DESIGN.md and pass WCAG 2.1 AA contrast");
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct Rgba {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Rgba {
    fn parse_hex(raw: &str) -> Result<Self, String> {
        let hex = raw
            .strip_prefix('#')
            .ok_or_else(|| format!("expected hex colour, found {raw:?}"))?;
        if hex.len() != 6 && hex.len() != 8 {
            return Err(format!("invalid hex colour length: {raw:?}"));
        }
        let byte = |range: std::ops::Range<usize>| -> Result<f64, String> {
            u8::from_str_radix(&hex[range], 16)
                .map(|v| f64::from(v) / 255.0)
                .map_err(|e| format!("invalid hex colour {raw:?}: {e}"))
        };
        let a = if hex.len() == 8 { byte(6..8)? } else { 1.0 };
        Ok(Self {
            r: byte(0..2)?,
            g: byte(2..4)?,
            b: byte(4..6)?,
            a,
        })
    }

    fn over(self, bg: Self) -> Self {
        let inv = 1.0 - self.a;
        Self {
            r: self.r * self.a + bg.r * inv,
            g: self.g * self.a + bg.g * inv,
            b: self.b * self.a + bg.b * inv,
            a: 1.0,
        }
    }

    /// Matches Slint's `Color::darker(factor)` (scales HSV value by `1 / (1 + factor)`).
    fn darker(self, factor: f64) -> Self {
        let scale = 1.0 / (1.0 + factor);
        Self {
            r: (self.r * scale).clamp(0.0, 1.0),
            g: (self.g * scale).clamp(0.0, 1.0),
            b: (self.b * scale).clamp(0.0, 1.0),
            a: self.a,
        }
    }

    fn luminance(self) -> f64 {
        let lin = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    fn contrast(self, bg: Self) -> f64 {
        let fg = self.over(bg);
        let l1 = fg.luminance();
        let l2 = bg.luminance();
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }
}

struct ParsedTokens {
    names: BTreeSet<String>,
    /// Token name -> (light, dark) colours.
    colors: HashMap<String, (Rgba, Rgba)>,
}

fn parse_tokens_slint(src: &str) -> Result<ParsedTokens, String> {
    let mut in_tokens = false;
    let mut depth = 0_usize;
    let mut stmt = String::new();
    let mut names = BTreeSet::new();
    let mut colors = HashMap::new();

    for raw_line in src.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if !in_tokens {
            if let Some(after) = line.strip_prefix("export global Tokens")
                && after.contains('{')
            {
                in_tokens = true;
                depth = 1;
            }
            continue;
        }
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        if depth == 0 {
            break;
        }
        if stmt.is_empty() && !line.starts_with("out property") {
            continue;
        }
        if !stmt.is_empty() {
            stmt.push(' ');
        }
        stmt.push_str(line);
        if let Some(done) = stmt.strip_suffix(';') {
            record_token_decl(done.trim(), &mut names, &mut colors)?;
            stmt.clear();
        }
    }
    if !stmt.is_empty() {
        return Err(format!("unterminated token declaration: {stmt}"));
    }
    if names.is_empty() {
        return Err("no properties found inside `export global Tokens`".into());
    }
    Ok(ParsedTokens { names, colors })
}

fn record_token_decl(
    decl: &str,
    names: &mut BTreeSet<String>,
    colors: &mut HashMap<String, (Rgba, Rgba)>,
) -> Result<(), String> {
    let rest = decl
        .strip_prefix("out property")
        .ok_or_else(|| format!("unexpected declaration in Tokens: {decl}"))?
        .trim_start();
    let rest = rest
        .strip_prefix('<')
        .ok_or_else(|| format!("missing type angle bracket in {decl}"))?;
    let (ty, rest) = rest
        .split_once('>')
        .ok_or_else(|| format!("unclosed type angle bracket in {decl}"))?;
    let (name, expr) = rest
        .split_once(':')
        .ok_or_else(|| format!("missing `:` in {decl}"))?;
    let name = name.trim();
    let expr = expr.trim();
    if !names.insert(name.to_owned()) {
        return Err(format!("duplicate token property `Tokens.{name}`"));
    }
    if ty.trim() == "color" {
        let pair = parse_color_expr(name, expr)?;
        colors.insert(name.to_owned(), pair);
    }
    Ok(())
}

fn parse_color_expr(name: &str, expr: &str) -> Result<(Rgba, Rgba), String> {
    if let Some(after_cond) = expr.strip_prefix("dark") {
        let after_cond = after_cond.trim_start();
        let rest = after_cond
            .strip_prefix('?')
            .ok_or_else(|| format!("cannot parse conditional colour for Tokens.{name}: {expr}"))?;
        let (dark_raw, light_raw) = rest
            .split_once(':')
            .ok_or_else(|| format!("missing `:` in colour for Tokens.{name}: {expr}"))?;
        let dark = Rgba::parse_hex(dark_raw.trim())?;
        let light = Rgba::parse_hex(light_raw.trim())?;
        Ok((light, dark))
    } else {
        let color = Rgba::parse_hex(expr)?;
        Ok((color, color))
    }
}

struct DesignDocTokens {
    /// Tokens documented with an inventory table row (`| Tokens.<name> | ...`).
    table: BTreeSet<String>,
    /// All concrete `Tokens.<name>` references in inline code spans (including recipes).
    referenced: BTreeSet<String>,
}

fn parse_design_md_tokens(design_md: &str) -> DesignDocTokens {
    let mut table = BTreeSet::new();
    for line in design_md.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("| `Tokens.")
            && let Some((name, after)) = rest.split_once("` |")
            && !after.trim().is_empty()
            && is_token_ident(name)
        {
            table.insert(name.to_owned());
        }
    }

    let mut referenced = BTreeSet::new();
    let mut segments = design_md.split('`');
    // Odd segments are inline backtick spans; scan every `Tokens.<ident>` inside them.
    while let (Some(_prose), Some(code)) = (segments.next(), segments.next()) {
        extract_code_span_tokens(code, &mut referenced);
    }
    DesignDocTokens { table, referenced }
}

fn is_token_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn extract_code_span_tokens(code: &str, out: &mut BTreeSet<String>) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while let Some(pos) = code[i..].find("Tokens.") {
        let start = i + pos + "Tokens.".len();
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_lowercase()
                || bytes[end].is_ascii_digit()
                || bytes[end] == b'-')
        {
            end += 1;
        }
        // Skip wildcard patterns such as `Tokens.*` or `Tokens.type-*`.
        let is_wildcard = end < bytes.len() && bytes[end] == b'*';
        if !is_wildcard && end > start {
            out.insert(code[start..end].to_owned());
        }
        i = end.max(start);
    }
}

fn check_design_contract(tokens_src: &str, design_md: &str) -> Result<usize, String> {
    let parsed = parse_tokens_slint(tokens_src)?;
    let doc = parse_design_md_tokens(design_md);

    let missing: Vec<&str> = parsed
        .names
        .difference(&doc.table)
        .map(String::as_str)
        .collect();
    let stale: Vec<&str> = doc
        .referenced
        .difference(&parsed.names)
        .map(String::as_str)
        .collect();
    let mut errors = Vec::new();
    if !missing.is_empty() {
        errors.push(format!(
            "tokens in tokens.slint missing from DESIGN.md inventory tables: {}",
            missing.join(", ")
        ));
    }
    if !stale.is_empty() {
        errors.push(format!(
            "stale Tokens.* references in DESIGN.md not in tokens.slint: {}",
            stale.join(", ")
        ));
    }
    check_contrast_matrix(&parsed.colors, &mut errors);
    if errors.is_empty() {
        Ok(parsed.names.len())
    } else {
        Err(errors.join("; "))
    }
}

fn check_contrast(
    mode: &str,
    fg_label: &str,
    fg: Rgba,
    bg_label: &str,
    bg: Rgba,
    min: f64,
    errors: &mut Vec<String>,
) {
    let ratio = fg.contrast(bg);
    if ratio < min {
        errors.push(format!(
            "{mode} contrast failure: {fg_label} on {bg_label} is {ratio:.2}:1 (minimum {min:.1}:1)"
        ));
    }
}

fn check_contrast_matrix(colors: &HashMap<String, (Rgba, Rgba)>, errors: &mut Vec<String>) {
    const UI_SURFACES: &[&str] = &[
        "background",
        "chrome",
        "surface",
        "raised",
        "track",
        "control-bg",
        "selected",
        "row-selected",
        "row-hover",
        "zebra",
    ];
    const TINTED_SURFACES: &[&str] = &[
        "accent-subtle",
        "warning-subtle",
        "error-subtle",
        "success-subtle",
    ];
    const ACCENT_SURFACES: &[&str] =
        &["background", "chrome", "surface", "raised", "accent-subtle"];
    const STATUS_GROUPS: &[(&str, &str)] = &[
        ("warning", "warning-subtle"),
        ("error", "error-subtle"),
        ("success", "success-subtle"),
    ];

    for (mode, dark) in [("light", false), ("dark", true)] {
        let color = |name: &str| -> Option<Rgba> {
            colors.get(name).map(|(l, d)| if dark { *d } else { *l })
        };
        let mut check_pair = |fg_name: &str, bg_name: &str, min_ratio: f64| {
            let (Some(fg), Some(bg)) = (color(fg_name), color(bg_name)) else {
                errors.push(format!(
                    "missing required colour token for contrast check: {fg_name} on {bg_name}"
                ));
                return;
            };
            check_contrast(
                mode,
                &format!("Tokens.{fg_name}"),
                fg,
                &format!("Tokens.{bg_name}"),
                bg,
                min_ratio,
                errors,
            );
        };

        for fg in ["text", "text-secondary"] {
            for bg in UI_SURFACES {
                check_pair(fg, bg, 4.5);
            }
        }
        for bg in TINTED_SURFACES {
            check_pair("text", bg, 4.5);
        }
        check_pair("on-accent", "accent", 4.5);
        check_pair("on-accent", "accent-hover", 4.5);
        for fg in ["accent", "accent-hover"] {
            for bg in ACCENT_SURFACES {
                check_pair(fg, bg, 4.5);
            }
        }
        check_pair("on-accent", "error", 4.5);
        for fg in ["on-stage", "on-stage-secondary", "keyframe"] {
            check_pair(fg, "stage", 4.5);
        }
        for (status, subtle) in STATUS_GROUPS {
            for bg in ["surface", "raised", *subtle, "track", "row-selected"] {
                check_pair(status, bg, 4.5);
            }
        }
        for bg in UI_SURFACES.iter().chain(TINTED_SURFACES.iter()) {
            check_pair("focus-ring", bg, 3.0);
        }
        check_derived_contrast(mode, &color, errors);
    }
}

/// Checks pressed-button (`darker(0.1)`) and composited stage-badge surfaces.
fn check_derived_contrast(
    mode: &str,
    color: &impl Fn(&str) -> Option<Rgba>,
    errors: &mut Vec<String>,
) {
    if let (Some(on_accent), Some(accent)) = (color("on-accent"), color("accent")) {
        check_contrast(
            mode,
            "Tokens.on-accent",
            on_accent,
            "Tokens.accent.darker(0.1)",
            accent.darker(0.1),
            4.5,
            errors,
        );
    }
    if let (Some(on_accent), Some(error)) = (color("on-accent"), color("error")) {
        check_contrast(
            mode,
            "Tokens.on-accent",
            on_accent,
            "Tokens.error.darker(0.1)",
            error.darker(0.1),
            4.5,
            errors,
        );
    }
    if let (Some(stage), Some(badge)) = (color("stage"), color("badge")) {
        let badge_on_stage = badge.over(stage);
        for fg_name in ["on-stage", "keyframe"] {
            if let Some(fg) = color(fg_name) {
                check_contrast(
                    mode,
                    &format!("Tokens.{fg_name}"),
                    fg,
                    "Tokens.badge/stage",
                    badge_on_stage,
                    4.5,
                    errors,
                );
            }
        }
    } else {
        errors.push("missing stage/badge colour tokens for stage contrast check".into());
    }
}

fn violations(graph: &Graph) -> Result<Vec<String>, String> {
    let mut violations = Vec::new();
    for lib in ["studio-domain", "studio-engine"] {
        for dep in graph.closure(lib)? {
            if dep == "slint" || dep.starts_with("slint-") {
                violations.push(format!("{lib} depends on {dep}"));
            }
        }
    }
    for dep in graph.closure("studio-app")? {
        if dep.starts_with("splot-") || dep.contains("ffmpeg") || dep == "rsmpeg" {
            violations.push(format!("studio-app depends on {dep}"));
        }
    }
    let app = graph.id_of("studio-app")?;
    for (id, children) in &graph.deps {
        if id != app && children.contains(app) {
            let name = graph.names.get(id).map_or(id.as_str(), String::as_str);
            violations.push(format!("{name} depends on studio-app"));
        }
    }
    violations.sort();
    Ok(violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace package `id` named `name` with the given direct dependencies.
    fn graph(edges: &[(&str, &[&str])]) -> Graph {
        let pkg = |name: &str| {
            let source = if name.starts_with("studio") {
                "path+file:///w"
            } else {
                "registry+x"
            };
            format!("{source}#{name}@1")
        };
        let mut names = HashMap::new();
        let mut deps = HashMap::new();
        for (name, children) in edges {
            names.insert(pkg(name), (*name).to_owned());
            deps.insert(pkg(name), children.iter().map(|c| pkg(c)).collect());
            for child in *children {
                names.insert(pkg(child), (*child).to_owned());
            }
        }
        Graph { names, deps }
    }

    #[test]
    fn allowed_graph_has_no_violations() {
        let g = graph(&[
            ("studio-domain", &["serde"]),
            ("studio-engine", &["studio-domain"]),
            ("studio-app", &["studio-domain", "slint"]),
        ]);
        assert_eq!(violations(&g), Ok(vec![]));
    }

    #[test]
    fn forbidden_edges_are_reported_transitively() {
        let g = graph(&[
            ("studio-domain", &["helper"]),
            ("helper", &["slint-build"]),
            ("studio-engine", &["studio-app"]),
            ("studio-app", &["glue"]),
            ("glue", &["splot-encode"]),
        ]);
        assert_eq!(
            violations(&g),
            Ok(vec![
                "studio-app depends on splot-encode".to_owned(),
                "studio-domain depends on slint-build".to_owned(),
                "studio-engine depends on studio-app".to_owned(),
            ])
        );
    }

    #[test]
    fn a_missing_package_is_an_error_not_a_pass() {
        assert!(violations(&graph(&[("studio-domain", &[])])).is_err());
    }

    #[test]
    fn design_contract_holds_for_repository_files() {
        let tokens_src = fs::read_to_string(root().join("crates/studio-app/ui/tokens.slint"))
            .unwrap_or_else(|e| unreachable!("tokens.slint missing: {e}"));
        let design_md = fs::read_to_string(root().join("DESIGN.md"))
            .unwrap_or_else(|e| unreachable!("DESIGN.md missing: {e}"));
        let count = check_design_contract(&tokens_src, &design_md)
            .unwrap_or_else(|e| unreachable!("design contract failed: {e}"));
        assert!(count >= 60, "expected full token inventory, found {count}");
    }

    #[test]
    fn design_contract_rejects_undocumented_or_stale_tokens() {
        let tokens_src = fs::read_to_string(root().join("crates/studio-app/ui/tokens.slint"))
            .unwrap_or_else(|e| unreachable!("tokens.slint missing: {e}"));
        let design_md = fs::read_to_string(root().join("DESIGN.md"))
            .unwrap_or_else(|e| unreachable!("DESIGN.md missing: {e}"));

        let with_stale_recipe =
            format!("{design_md}\n`InlineNotice {{ background: Tokens.does-not-exist; }}`\n");
        let stale_err = check_design_contract(&tokens_src, &with_stale_recipe)
            .err()
            .unwrap_or_default();
        assert!(stale_err.contains("does-not-exist"), "{stale_err}");

        // Removing the inventory table row must fail even when prose mentions `Tokens.scrim`.
        let without_scrim_row: String = design_md
            .lines()
            .filter(|line| !line.trim_start().starts_with("| `Tokens.scrim` |"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(without_scrim_row.contains("`Tokens.scrim`"));
        let missing_err = check_design_contract(&tokens_src, &without_scrim_row)
            .err()
            .unwrap_or_default();
        assert!(missing_err.contains("scrim"), "{missing_err}");
    }

    #[test]
    fn design_contract_rejects_low_contrast_pair() {
        let tokens_src = fs::read_to_string(root().join("crates/studio-app/ui/tokens.slint"))
            .unwrap_or_else(|e| unreachable!("tokens.slint missing: {e}"));
        let design_md = fs::read_to_string(root().join("DESIGN.md"))
            .unwrap_or_else(|e| unreachable!("DESIGN.md missing: {e}"));

        // Regression test for the DS01 Light warning (#9a5b00) on row-selected (#e9e4fb) = 4.38:1.
        let low_contrast = tokens_src.replace("#945700", "#9a5b00");
        let err = check_design_contract(&low_contrast, &design_md)
            .err()
            .unwrap_or_default();
        assert!(
            err.contains("light contrast failure: Tokens.warning on Tokens.row-selected"),
            "{err}"
        );
    }
}
