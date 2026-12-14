// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Static off-system styling and accessibility-semantics guard for Splot Studio
//! Slint sources (DS05), backed by `i-slint-compiler` 1.19.1's real CST and
//! type-resolved object tree.
//!
//! Enforces six narrow, high-signal rules across `crates/studio-app/ui/` and
//! `crates/studio-app/examples/gallery/`:
//! 1. `chrome-color-literal`: zero raw hex/functional/named chrome colors or
//!    direct `Palette.*` color accesses outside `tokens.slint` and the
//!    DS02-approved data-overlay files (`block-overlay.slint`,
//!    `compare-pictures.slint`). `transparent` remains permitted.
//! 2. `brand-wordmark-only`: `@linear-gradient`, `@radial-gradient`, and
//!    `@conic-gradient` stay inside `tokens.slint`, and `Tokens.brand` stays
//!    inside the exported `Wordmark` component in `controls.slint`.
//! 3. `typography-token`: `font-size` and `font-weight` bindings use
//!    `Tokens.type-*` and `Tokens.weight-*` (with `Wordmark` allowed to bind
//!    `root.size`).
//! 4. `motion-token`: every `animate` block's `duration` uses
//!    `Tokens.motion-short` / `Tokens.motion-medium`, gates explicitly on
//!    `Motion.freeze` / `root.freeze-motion` -> `0ms`, or sits inside an
//!    ancestor conditionally gated on `!Motion.freeze` / `!root.freeze-motion`.
//! 5. `accessible-control-semantics`: exported shared primitives in
//!    `controls.slint` and `Scrubber` in `stage.slint` keep explicit root
//!    roles/labels/states/live-regions/non-color indicators, and every
//!    `IconButton` instantiation supplies a non-empty `label:`.
//! 6. `raw-std-widget-import`: `Button`, `LineEdit`, `CheckBox`, `ComboBox`,
//!    `SpinBox`, and `TextEdit` from `"std-widgets.slint"` are blocked in all
//!    app views, and raw `ScrollView` is forbidden outside `controls.slint`
//!    (replaced by Splot-tokenized primitives in `controls.slint`).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use i_slint_compiler::builtin_functions::BuiltinFunction;
use i_slint_compiler::diagnostics::{
    BuildDiagnostics, ByteFormat, DiagnosticLevel, SourceLocation, Spanned,
};
use i_slint_compiler::element_type::ElementType;
use i_slint_compiler::expression_tree::{BindingExpression, Callable, Expression, TwoWayBinding};
use i_slint_compiler::expression_types::Unit;
use i_slint_compiler::generator::OutputFormat;
use i_slint_compiler::langtype::Type;
use i_slint_compiler::namedreference::NamedReference;
use i_slint_compiler::object_tree::{
    self, Component, Document, ElementRc, ExportedName, PropertyAnimation,
};
use i_slint_compiler::parser::SyntaxKind;
use i_slint_compiler::source_path::SourcePath;
use i_slint_compiler::typeloader::{ImportKind, ImportedName, TypeLoader};
use i_slint_compiler::{CompilerConfiguration, EmbedResourcesKind};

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

const RAW_STD_WIDGETS: &[&str] = &[
    "Button", "LineEdit", "CheckBox", "ComboBox", "SpinBox", "TextEdit",
];

/// Pre-migration `std-widgets.slint` control imports with linked repair issues
/// (`#376`–`#379`). All studio `.slint` files have completed migration; no new
/// entries may be added without explicit maintainer approval (`DESIGN.md` §9).
const PRE_MIGRATION_STD_WIDGETS: &[(&str, &str, &str)] = &[];

/// Shared primitives in `controls.slint` whose root element must declare a
/// non-`none` `accessible-role`, a non-empty `accessible-label`, and the listed
/// accessible state/value bindings.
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
    (
        "SelectField",
        &[
            "accessible-enabled",
            "accessible-value",
            "accessible-expandable",
            "accessible-expanded",
        ],
    ),
    (
        "NumberStepper",
        &[
            "accessible-enabled",
            "accessible-value",
            "accessible-value-minimum",
            "accessible-value-maximum",
            "accessible-value-step",
        ],
    ),
    (
        "MultilineTextField",
        &[
            "accessible-enabled",
            "accessible-read-only",
            "accessible-value",
        ],
    ),
    ("SegmentedStepper", &[]),
    ("DrawerSheet", &[]),
];

/// Polls a synchronous `i-slint-compiler` future to completion using the
/// standard-library noop waker (no async runtime crate required).
fn spin_on<F: Future>(future: F) -> F::Output {
    let mut fut = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
        std::hint::spin_loop();
    }
}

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
        if Path::new(rel)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("slint"))
        {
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

fn source_path_for(rel: &str) -> SourcePath {
    SourcePath::new(root().join(rel))
}

fn check_sources(files: &[(String, String)]) -> Vec<String> {
    let mut overlay_map = HashMap::with_capacity(files.len());
    let mut paths = Vec::with_capacity(files.len());
    for (rel, src) in files {
        let sp = source_path_for(rel);
        overlay_map.insert(sp.clone(), src.clone());
        paths.push((rel.as_str(), sp, src.as_str()));
    }
    let overlay = Rc::new(overlay_map);

    let mut config = CompilerConfiguration::new(OutputFormat::Interpreter);
    config.style = Some("fluent".into());
    config.inline_all_elements = false;
    config.embed_resources = EmbedResourcesKind::Nothing;
    config.accessibility = true;
    config.open_import_callback = Some(Rc::new(move |path: SourcePath| {
        let content = overlay.get(&path).cloned().map(Ok);
        Box::pin(std::future::ready(content))
    }));

    let mut diag = BuildDiagnostics::default();
    let mut loader = TypeLoader::new(config, &mut diag);
    for &(_, ref sp, src) in &paths {
        if loader.get_document(sp).is_none() {
            spin_on(loader.load_file(sp, src.to_owned(), false, &mut diag));
        }
    }

    let mut violations = Vec::new();
    if diag.has_errors() {
        let repo_root = root();
        for d in diag.iter() {
            if d.level() != DiagnosticLevel::Error {
                continue;
            }
            let (file, line) = Spanned::source_file(d).map_or_else(
                || ("<unknown>".to_owned(), 1_usize),
                |sf| {
                    let display = sf
                        .path()
                        .to_string()
                        .strip_prefix(&format!("{}/", repo_root.display()))
                        .map_or_else(|| sf.path().to_string(), str::to_owned);
                    let line = sf.line_column(d.span().offset, ByteFormat::Utf8).0.max(1);
                    (display, line)
                },
            );
            violations.push(format!(
                "{file}:{line}: [slint-compile-error] {}. Recommended fix: resolve the Slint syntax or type error.",
                d.message()
            ));
        }
        return violations;
    }

    let mut seen_std_widgets: BTreeSet<(String, String)> = BTreeSet::new();
    for &(rel, ref sp, _) in &paths {
        let Some(doc) = loader.get_document(sp) else {
            violations.push(format!(
                "{rel}:1: [slint-compile-error] compiled document missing from TypeLoader. Recommended fix: verify file parses cleanly."
            ));
            continue;
        };
        check_document(rel, doc, &mut seen_std_widgets, &mut violations);
    }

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

fn check_document(
    rel: &str,
    doc: &Document,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    let is_tokens = rel == TOKENS_FILE;
    let is_data_overlay = DATA_OVERLAY_FILES.contains(&rel);
    let is_controls = rel == CONTROLS_FILE;

    if !is_tokens {
        check_brand_and_gradients(rel, doc, is_controls, violations);
        check_typography(rel, doc, is_controls, violations);
        check_animations(rel, doc, violations);
    }
    if !is_tokens && !is_data_overlay {
        check_chrome_colors(rel, doc, violations);
    }
    check_std_widget_imports(rel, doc, is_controls, seen_std_widgets, violations);
    if !is_controls {
        check_raw_scroll_views(rel, doc, violations);
    }
    check_icon_button_labels(rel, doc, violations);
    if is_controls {
        check_controls_semantics(rel, doc, violations);
    }
    if rel == STAGE_FILE {
        check_stage_semantics(rel, doc, violations);
    }
}

fn line_of_location(loc: Option<&SourceLocation>, fallback: &dyn Spanned) -> usize {
    if let Some(loc) = loc
        && let Some(sf) = loc.source_file()
    {
        let line = sf.line_column(loc.span().offset, ByteFormat::Utf8).0;
        if line > 0 {
            return line;
        }
    }
    fallback.source_file().map_or(1, |sf| {
        sf.line_column(fallback.span().offset, ByteFormat::Utf8)
            .0
            .max(1)
    })
}

fn is_source_binding(binding: &BindingExpression) -> bool {
    binding.has_binding() && binding.from_source && binding.priority != i32::MAX
}

fn is_exported_wordmark(doc: &Document, comp: &Rc<Component>, is_controls: bool) -> bool {
    is_controls && comp.id == "Wordmark" && doc.export_names(comp).iter().any(|n| n == "Wordmark")
}

fn visit_animation_element(
    anim_elem: &ElementRc,
    fallback_loc: Option<&SourceLocation>,
    visit: &mut impl FnMut(&ElementRc, Option<&str>, &Expression, Option<&SourceLocation>),
) {
    let aborrow = anim_elem.borrow();
    for (aprop, acell) in aborrow.real_bindings() {
        let ab = acell.borrow();
        if is_source_binding(&ab) && !matches!(ab.expression, Expression::Invalid) {
            visit(
                anim_elem,
                Some(aprop.as_str()),
                &ab.expression,
                ab.span.as_ref().or(fallback_loc),
            );
        }
    }
}

/// Visits every source-written top-level expression inside `comp`, skipping
/// compiler-synthesized builtin defaults (`!from_source` / `priority == i32::MAX`).
fn visit_component_source_exprs(
    comp: &Rc<Component>,
    mut visit: impl FnMut(&ElementRc, Option<&str>, &Expression, Option<&SourceLocation>),
) {
    object_tree::recurse_elem(&comp.root_element, &(), &mut |elem, ()| {
        let borrow = elem.borrow();
        if let Some(rep) = &borrow.repeated {
            visit(elem, None, &rep.model, rep.model_location.as_ref());
        }
        for (prop, cell) in borrow.real_bindings() {
            let b = cell.borrow();
            if is_source_binding(&b) && !matches!(b.expression, Expression::Invalid) {
                visit(elem, Some(prop.as_str()), &b.expression, b.span.as_ref());
            }
            if !b.two_way_bindings.is_empty() {
                let decl_loc = b.span.clone().or_else(|| {
                    borrow
                        .property_declarations
                        .get(prop.as_str())
                        .and_then(|d| d.node.as_ref().map(Spanned::to_source_location))
                });
                for twb in &b.two_way_bindings {
                    if let TwoWayBinding::Property { property, .. } = twb {
                        let alias_expr = Expression::PropertyReference(property.clone());
                        visit(elem, Some(prop.as_str()), &alias_expr, decl_loc.as_ref());
                    }
                }
            }
            if let Some(anim) = &b.animation {
                match anim {
                    PropertyAnimation::Static(anim_elem) => {
                        visit_animation_element(anim_elem, b.span.as_ref(), &mut visit);
                    }
                    PropertyAnimation::Transition {
                        state_ref,
                        animations,
                    } => {
                        visit(elem, None, state_ref, b.span.as_ref());
                        for tpa in animations {
                            visit_animation_element(&tpa.animation, b.span.as_ref(), &mut visit);
                        }
                    }
                }
            }
        }
        for tr in &borrow.transitions {
            for (_, loc, anim_elem) in &tr.property_animations {
                visit_animation_element(anim_elem, Some(loc), &mut visit);
            }
            if let Some((loc, anim_elem)) = &tr.catch_all_property_animation {
                visit_animation_element(anim_elem, Some(loc), &mut visit);
            }
        }
        for state in &borrow.states {
            if let Some(cond) = &state.condition {
                visit(elem, None, cond, None);
            }
            for (nr, expr, change_node) in &state.property_changes {
                let name = nr.declared_name();
                let loc = change_node.to_source_location();
                visit(elem, Some(name.as_str()), expr, Some(&loc));
            }
        }
        for cb_cell in borrow.change_callbacks.values() {
            for expr in &*cb_cell.borrow() {
                visit(elem, None, expr, None);
            }
        }
    });
}

fn is_global_named(nr: &NamedReference, global_id: &str) -> bool {
    nr.element()
        .borrow()
        .enclosing_component
        .upgrade()
        .is_some_and(|c| c.is_global() && c.id == global_id)
}

fn is_tokens_prop(nr: &NamedReference, target: &str, exact: bool) -> bool {
    if !is_global_named(nr, "Tokens") {
        return false;
    }
    let name = nr.declared_name();
    if exact {
        name.as_str() == target
    } else {
        name.starts_with(target)
    }
}

fn expr_is_global_prop(expr: &Expression, global_id: &str, prop_name: &str) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            is_global_named(nr, global_id) && nr.declared_name() == prop_name
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_global_prop(from, global_id, prop_name)
        }
        Expression::CodeBlock(stmts) => stmts
            .last()
            .is_some_and(|e| expr_is_global_prop(e, global_id, prop_name)),
        _ => false,
    }
}

fn as_number_literal(expr: &Expression) -> Option<(f64, Unit)> {
    match expr {
        Expression::NumberLiteral(v, u) => Some((*v, *u)),
        Expression::UnaryOp { sub, op: '-' } => as_number_literal(sub).map(|(v, u)| (-v, u)),
        Expression::UnaryOp { sub, op: '+' } => as_number_literal(sub),
        _ => None,
    }
}

fn is_zero_hex_color_token(text: &str) -> bool {
    let Some(hex) = text.strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 4 | 8) && hex.bytes().all(|b| b == b'0')
}

fn check_chrome_colors(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    // Transparent hex literals (`#0000`, `#00000000`) compile to `0x00000000`
    // just like `transparent`; catch them directly from Slint's real lexer tokens.
    if let Some(doc_node) = &doc.node {
        for element in doc_node.descendants_with_tokens() {
            if let Some(tok) = element.into_token()
                && tok.kind() == SyntaxKind::ColorLiteral
                && is_zero_hex_color_token(tok.text())
            {
                let line = doc_node
                    .source_file
                    .line_column(usize::from(tok.text_range().start()), ByteFormat::Utf8)
                    .0
                    .max(1);
                violations.push(format!(
                    "{rel}:{line}: [chrome-color-literal] raw hex color `{}` outside tokens/data-overlay boundary. Recommended fix: use `transparent` or a semantic `Tokens.*` color from `{TOKENS_FILE}`.",
                    tok.text()
                ));
            }
        }
    }

    for comp in &doc.inner_components {
        visit_component_source_exprs(comp, |elem, prop, expr, loc| {
            let line = line_of_location(loc, &*elem.borrow());
            let prop_desc = prop.unwrap_or("<expr>");
            expr.visit_recursive(&mut |sub| match sub {
                Expression::Cast {
                    from,
                    to: Type::Color,
                } if as_number_literal(from)
                    .is_some_and(|(v, u)| u == Unit::None && v != 0.0) =>
                {
                    violations.push(format!(
                        "{rel}:{line}: [chrome-color-literal] raw color literal in `{prop_desc}` outside tokens/data-overlay boundary. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`."
                    ));
                }
                Expression::FunctionCall {
                    function:
                        Callable::Builtin(
                            BuiltinFunction::Rgb | BuiltinFunction::Hsv | BuiltinFunction::Oklch,
                        ),
                    source_location,
                    ..
                } => {
                    let call_line = line_of_location(source_location.as_ref().or(loc), &*elem.borrow());
                    violations.push(format!(
                        "{rel}:{call_line}: [chrome-color-literal] raw color constructor in `{prop_desc}` outside tokens/data-overlay boundary. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`."
                    ));
                }
                Expression::PropertyReference(nr)
                    if is_global_named(nr, "Palette")
                        && matches!(nr.ty(), Type::Color | Type::Brush) =>
                {
                    violations.push(format!(
                        "{rel}:{line}: [chrome-color-literal] direct `Palette.{}` color in `{prop_desc}` outside `{TOKENS_FILE}`. Recommended fix: replace with a semantic `Tokens.*` color from `{TOKENS_FILE}`.",
                        nr.declared_name()
                    ));
                }
                _ => {}
            });
        });
    }
}

fn check_brand_and_gradients(
    rel: &str,
    doc: &Document,
    is_controls: bool,
    violations: &mut Vec<String>,
) {
    for comp in &doc.inner_components {
        let allow_brand = is_exported_wordmark(doc, comp, is_controls);
        visit_component_source_exprs(comp, |elem, _, expr, loc| {
            let line = line_of_location(loc, &*elem.borrow());
            expr.visit_recursive(&mut |sub| match sub {
                Expression::LinearGradient { .. }
                | Expression::RadialGradient { .. }
                | Expression::ConicGradient { .. } => {
                    violations.push(format!(
                        "{rel}:{line}: [brand-wordmark-only] raw gradient outside `{TOKENS_FILE}`. Recommended fix: remove decorative gradients; only `Wordmark` uses `Tokens.brand`."
                    ));
                }
                Expression::PropertyReference(nr)
                    if !allow_brand && is_tokens_prop(nr, "brand", true) =>
                {
                    violations.push(format!(
                        "{rel}:{line}: [brand-wordmark-only] `Tokens.brand` used outside `Wordmark` in `{CONTROLS_FILE}`. Recommended fix: use `Tokens.accent` for interactive highlights or `Tokens.surface` for chrome."
                    ));
                }
                _ => {}
            });
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstBoolOutcome {
    Unreachable,
    Known(bool),
    Unknown,
}

#[derive(Clone, Copy)]
struct ConstBoolPaths {
    fallthrough: ConstBoolOutcome,
    returns: ConstBoolOutcome,
}

fn merge_const_bool_outcome(a: ConstBoolOutcome, b: ConstBoolOutcome) -> ConstBoolOutcome {
    match (a, b) {
        (ConstBoolOutcome::Unreachable, x) | (x, ConstBoolOutcome::Unreachable) => x,
        (ConstBoolOutcome::Known(x), ConstBoolOutcome::Known(y)) if x == y => {
            ConstBoolOutcome::Known(x)
        }
        (ConstBoolOutcome::Known(_) | ConstBoolOutcome::Unknown, _) => ConstBoolOutcome::Unknown,
    }
}

fn eval_const_bool_paths(expr: &Expression) -> ConstBoolPaths {
    match expr {
        Expression::ReturnStatement(Some(sub)) => {
            let s = eval_const_bool_paths(sub);
            ConstBoolPaths {
                fallthrough: ConstBoolOutcome::Unreachable,
                returns: merge_const_bool_outcome(s.fallthrough, s.returns),
            }
        }
        Expression::ReturnStatement(None) => ConstBoolPaths {
            fallthrough: ConstBoolOutcome::Unreachable,
            returns: ConstBoolOutcome::Unknown,
        },
        Expression::Cast { from, .. } => eval_const_bool_paths(from),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let c = eval_const_bool_paths(condition);
            if c.fallthrough == ConstBoolOutcome::Unreachable {
                return c;
            }
            let branch = match eval_const_bool(condition) {
                Some(true) => eval_const_bool_paths(true_expr),
                Some(false) => eval_const_bool_paths(false_expr),
                None => {
                    let t = eval_const_bool_paths(true_expr);
                    let f = eval_const_bool_paths(false_expr);
                    ConstBoolPaths {
                        fallthrough: merge_const_bool_outcome(t.fallthrough, f.fallthrough),
                        returns: merge_const_bool_outcome(t.returns, f.returns),
                    }
                }
            };
            ConstBoolPaths {
                fallthrough: branch.fallthrough,
                returns: merge_const_bool_outcome(c.returns, branch.returns),
            }
        }
        Expression::CodeBlock(stmts) => {
            if stmts.is_empty() {
                return ConstBoolPaths {
                    fallthrough: ConstBoolOutcome::Unknown,
                    returns: ConstBoolOutcome::Unreachable,
                };
            }
            let mut returns = ConstBoolOutcome::Unreachable;
            for (idx, stmt) in stmts.iter().enumerate() {
                let s = eval_const_bool_paths(stmt);
                returns = merge_const_bool_outcome(returns, s.returns);
                if s.fallthrough == ConstBoolOutcome::Unreachable {
                    return ConstBoolPaths {
                        fallthrough: ConstBoolOutcome::Unreachable,
                        returns,
                    };
                }
                if idx + 1 == stmts.len() {
                    return ConstBoolPaths {
                        fallthrough: s.fallthrough,
                        returns,
                    };
                }
            }
            ConstBoolPaths {
                fallthrough: ConstBoolOutcome::Unknown,
                returns,
            }
        }
        _ => {
            let mut returns = ConstBoolOutcome::Unreachable;
            expr.visit(|sub: &Expression| {
                let s = eval_const_bool_paths(sub);
                returns = merge_const_bool_outcome(returns, s.returns);
            });
            ConstBoolPaths {
                fallthrough: eval_const_bool_direct(expr)
                    .map_or(ConstBoolOutcome::Unknown, ConstBoolOutcome::Known),
                returns,
            }
        }
    }
}

fn eval_const_bool_direct(expr: &Expression) -> Option<bool> {
    match expr {
        Expression::BoolLiteral(b) => Some(*b),
        Expression::UnaryOp { sub, op: '!' } => eval_const_bool(sub).map(|b| !b),
        Expression::BinaryExpression {
            lhs, rhs, op: '&', ..
        } => match (eval_const_bool(lhs), eval_const_bool(rhs)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        Expression::BinaryExpression {
            lhs, rhs, op: '|', ..
        } => match (eval_const_bool(lhs), eval_const_bool(rhs)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn eval_const_bool(expr: &Expression) -> Option<bool> {
    let paths = eval_const_bool_paths(expr);
    match merge_const_bool_outcome(paths.fallthrough, paths.returns) {
        ConstBoolOutcome::Known(b) => Some(b),
        ConstBoolOutcome::Unreachable | ConstBoolOutcome::Unknown => None,
    }
}

fn eval_const_number(expr: &Expression) -> Option<(f64, Unit)> {
    match expr {
        Expression::NumberLiteral(v, u) => Some((*v, *u)),
        Expression::UnaryOp { sub, op: '-' } => eval_const_number(sub).map(|(v, u)| (-v, u)),
        Expression::UnaryOp { sub, op: '+' }
        | Expression::Cast { from: sub, .. }
        | Expression::ReturnStatement(Some(sub)) => eval_const_number(sub),
        Expression::CodeBlock(stmts) => stmts.last().and_then(eval_const_number),
        _ => None,
    }
}

fn is_zero_literal(expr: &Expression) -> bool {
    eval_const_number(expr).is_some_and(|(v, _)| v == 0.0)
}

#[derive(Clone, Copy)]
struct LocalTypographyClass {
    uses_token: bool,
    is_neutral_scale: bool,
    token_array_len: Option<usize>,
    /// Upper bound for an expression provably evaluating to a non-negative
    /// integer index across all reachable branches.
    max_valid_index: Option<usize>,
}

type LocalTypographyMap = BTreeMap<String, LocalTypographyClass>;

/// Returns `Some(max_idx)` when every reachable evaluation of `expr` is a
/// non-negative integer `<= max_idx`, or `None` if any branch could be
/// negative, non-integer, or statically unbounded.
fn eval_max_valid_index(expr: &Expression, locals: &LocalTypographyMap) -> Option<usize> {
    match expr {
        Expression::ReadLocalVariable { name, .. } => {
            locals.get(name.as_str()).and_then(|c| c.max_valid_index)
        }
        Expression::Cast { from, .. }
        | Expression::ReturnStatement(Some(from))
        | Expression::UnaryOp { sub: from, op: '+' } => eval_max_valid_index(from, locals),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => eval_max_valid_index(true_expr, locals),
            Some(false) => eval_max_valid_index(false_expr, locals),
            None => match (
                eval_max_valid_index(true_expr, locals),
                eval_max_valid_index(false_expr, locals),
            ) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            },
        },
        Expression::CodeBlock(stmts) => {
            let (last, prefix) = stmts.split_last()?;
            let mut inner = locals.clone();
            let max_ret: Cell<Option<usize>> = Cell::new(None);
            let record_ret = |val: &Expression, l: &LocalTypographyMap| {
                if let Some(m) = eval_max_valid_index(val, l) {
                    max_ret.set(Some(max_ret.get().map_or(m, |cur| cur.max(m))));
                    true
                } else {
                    false
                }
            };
            for stmt in prefix {
                let (ok, def_ret) = check_reachable_returns(stmt, "", None, &inner, &record_ret);
                if !ok {
                    return None;
                }
                if def_ret {
                    return max_ret.get();
                }
                if let Expression::StoreLocalVariable { name, value } = stmt {
                    let class = classify_local(value, "", None, &inner);
                    inner.insert(name.to_string(), class);
                }
            }
            let (ok, def_ret) = check_reachable_returns(last, "", None, &inner, &record_ret);
            if !ok {
                return None;
            }
            if def_ret {
                return max_ret.get();
            }
            let fallthrough = eval_max_valid_index(last, &inner)?;
            Some(max_ret.get().map_or(fallthrough, |m| m.max(fallthrough)))
        }
        _ => {
            let (v, u) = eval_const_number(expr)?;
            if u != Unit::None || v < 0.0 || v.fract() != 0.0 {
                return None;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let idx = v as usize;
            Some(idx)
        }
    }
}

fn expr_index_within_bounds(expr: &Expression, len: usize, locals: &LocalTypographyMap) -> bool {
    eval_max_valid_index(expr, locals).is_some_and(|max_idx| max_idx < len)
}

fn classify_local(
    value: &Expression,
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    locals: &LocalTypographyMap,
) -> LocalTypographyClass {
    LocalTypographyClass {
        uses_token: expr_uses_typography_token(value, token_prefix, wordmark_root, locals),
        is_neutral_scale: expr_is_neutral_scale(value, token_prefix, wordmark_root, locals),
        token_array_len: expr_token_array_len(value, token_prefix, wordmark_root, locals),
        max_valid_index: eval_max_valid_index(value, locals),
    }
}

/// Checks whether every reachable early `ReturnStatement` inside `expr` passes
/// `check_val`, and reports whether `expr` definitely returns on all paths.
fn check_reachable_returns(
    expr: &Expression,
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    locals: &LocalTypographyMap,
    check_val: &impl Fn(&Expression, &LocalTypographyMap) -> bool,
) -> (bool, bool) {
    match expr {
        Expression::ReturnStatement(Some(val)) => (check_val(val, locals), true),
        Expression::ReturnStatement(None) => (false, true),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let (cond_ok, cond_ret) =
                check_reachable_returns(condition, token_prefix, wordmark_root, locals, check_val);
            if !cond_ok || cond_ret {
                return (cond_ok, cond_ret);
            }
            match eval_const_bool(condition) {
                Some(true) => check_reachable_returns(
                    true_expr,
                    token_prefix,
                    wordmark_root,
                    locals,
                    check_val,
                ),
                Some(false) => check_reachable_returns(
                    false_expr,
                    token_prefix,
                    wordmark_root,
                    locals,
                    check_val,
                ),
                None => {
                    let (ok_t, ret_t) = check_reachable_returns(
                        true_expr,
                        token_prefix,
                        wordmark_root,
                        locals,
                        check_val,
                    );
                    let (ok_f, ret_f) = check_reachable_returns(
                        false_expr,
                        token_prefix,
                        wordmark_root,
                        locals,
                        check_val,
                    );
                    (ok_t && ok_f, ret_t && ret_f)
                }
            }
        }
        Expression::CodeBlock(stmts) => {
            let mut inner = locals.clone();
            for stmt in stmts {
                let (ok, def_ret) =
                    check_reachable_returns(stmt, token_prefix, wordmark_root, &inner, check_val);
                if !ok {
                    return (false, def_ret);
                }
                if def_ret {
                    return (true, true);
                }
                if let Expression::StoreLocalVariable { name, value } = stmt {
                    let class = classify_local(value, token_prefix, wordmark_root, &inner);
                    inner.insert(name.to_string(), class);
                }
            }
            (true, false)
        }
        Expression::StoreLocalVariable { value, .. } => {
            check_reachable_returns(value, token_prefix, wordmark_root, locals, check_val)
        }
        _ => {
            let mut all_ok = true;
            expr.visit(|sub| {
                if all_ok {
                    let (ok, _) = check_reachable_returns(
                        sub,
                        token_prefix,
                        wordmark_root,
                        locals,
                        check_val,
                    );
                    if !ok {
                        all_ok = false;
                    }
                }
            });
            (all_ok, false)
        }
    }
}

fn eval_codeblock(
    stmts: &[Expression],
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    outer: &LocalTypographyMap,
    check_val: impl Fn(&Expression, &LocalTypographyMap) -> bool,
) -> bool {
    let Some((last, prefix)) = stmts.split_last() else {
        return false;
    };
    let mut locals = outer.clone();
    for stmt in prefix {
        let (ok, def_ret) =
            check_reachable_returns(stmt, token_prefix, wordmark_root, &locals, &check_val);
        if !ok {
            return false;
        }
        if def_ret {
            return true;
        }
        if let Expression::StoreLocalVariable { name, value } = stmt {
            let class = classify_local(value, token_prefix, wordmark_root, &locals);
            locals.insert(name.to_string(), class);
        }
    }
    let (ok, def_ret) =
        check_reachable_returns(last, token_prefix, wordmark_root, &locals, &check_val);
    if !ok {
        return false;
    }
    if def_ret {
        return true;
    }
    check_val(last, &locals)
}

fn expr_is_neutral_scale(
    expr: &Expression,
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    locals: &LocalTypographyMap,
) -> bool {
    match expr {
        Expression::NumberLiteral(_, Unit::None) => true,
        Expression::NumberLiteral(v, Unit::Rem) => {
            token_prefix == "type-" && (*v - 1.0).abs() < 1e-9
        }
        Expression::FunctionCall {
            function: Callable::Builtin(BuiltinFunction::GetWindowDefaultFontSize),
            ..
        } => token_prefix == "type-",
        Expression::UnaryOp { sub, op: '+' | '-' }
        | Expression::Cast { from: sub, .. }
        | Expression::ReturnStatement(Some(sub)) => {
            expr_is_neutral_scale(sub, token_prefix, wordmark_root, locals)
        }
        Expression::CodeBlock(stmts) => {
            eval_codeblock(stmts, token_prefix, wordmark_root, locals, |val, inner| {
                expr_is_neutral_scale(val, token_prefix, wordmark_root, inner)
            })
        }
        Expression::ReadLocalVariable { name, .. } => locals
            .get(name.as_str())
            .is_some_and(|c| c.is_neutral_scale),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => expr_is_neutral_scale(true_expr, token_prefix, wordmark_root, locals),
            Some(false) => expr_is_neutral_scale(false_expr, token_prefix, wordmark_root, locals),
            None => {
                expr_is_neutral_scale(true_expr, token_prefix, wordmark_root, locals)
                    && expr_is_neutral_scale(false_expr, token_prefix, wordmark_root, locals)
            }
        },
        Expression::BinaryExpression {
            lhs,
            rhs,
            op: '+' | '-' | '*' | '/',
            ..
        } => {
            expr_is_neutral_scale(lhs, token_prefix, wordmark_root, locals)
                && expr_is_neutral_scale(rhs, token_prefix, wordmark_root, locals)
        }
        Expression::PropertyReference(nr) => matches!(nr.ty(), Type::Float32 | Type::Int32),
        _ => false,
    }
}

fn expr_token_array_len(
    expr: &Expression,
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    locals: &LocalTypographyMap,
) -> Option<usize> {
    match expr {
        Expression::Array { values, .. } => {
            if !values.is_empty()
                && values
                    .iter()
                    .all(|v| expr_uses_typography_token(v, token_prefix, wordmark_root, locals))
            {
                Some(values.len())
            } else {
                None
            }
        }
        Expression::ReadLocalVariable { name, .. } => {
            locals.get(name.as_str()).and_then(|c| c.token_array_len)
        }
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => expr_token_array_len(true_expr, token_prefix, wordmark_root, locals),
            Some(false) => expr_token_array_len(false_expr, token_prefix, wordmark_root, locals),
            None => match (
                expr_token_array_len(true_expr, token_prefix, wordmark_root, locals),
                expr_token_array_len(false_expr, token_prefix, wordmark_root, locals),
            ) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            },
        },
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_token_array_len(from, token_prefix, wordmark_root, locals)
        }
        Expression::CodeBlock(stmts) => {
            let (last, prefix) = stmts.split_last()?;
            let mut inner = locals.clone();
            let min_ret_len: Cell<Option<usize>> = Cell::new(None);
            let record_ret = |val: &Expression, l: &LocalTypographyMap| {
                if let Some(n) = expr_token_array_len(val, token_prefix, wordmark_root, l) {
                    min_ret_len.set(Some(min_ret_len.get().map_or(n, |cur| cur.min(n))));
                    true
                } else {
                    false
                }
            };
            for stmt in prefix {
                let (ok, def_ret) =
                    check_reachable_returns(stmt, token_prefix, wordmark_root, &inner, &record_ret);
                if !ok {
                    return None;
                }
                if def_ret {
                    return min_ret_len.get();
                }
                if let Expression::StoreLocalVariable { name, value } = stmt {
                    let class = classify_local(value, token_prefix, wordmark_root, &inner);
                    inner.insert(name.to_string(), class);
                }
            }
            let (ok, def_ret) =
                check_reachable_returns(last, token_prefix, wordmark_root, &inner, &record_ret);
            if !ok {
                return None;
            }
            if def_ret {
                return min_ret_len.get();
            }
            let fallthrough = expr_token_array_len(last, token_prefix, wordmark_root, &inner)?;
            Some(
                min_ret_len
                    .get()
                    .map_or(fallthrough, |n| n.min(fallthrough)),
            )
        }
        _ => None,
    }
}

fn expr_uses_typography_token(
    expr: &Expression,
    token_prefix: &str,
    wordmark_root: Option<&ElementRc>,
    locals: &LocalTypographyMap,
) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            is_tokens_prop(nr, token_prefix, false)
                || wordmark_root.is_some_and(|root_el| {
                    Rc::ptr_eq(&nr.element(), root_el) && nr.declared_name() == "size"
                })
        }
        Expression::Cast { from, .. }
        | Expression::ReturnStatement(Some(from))
        | Expression::UnaryOp { sub: from, op: '+' } => {
            expr_uses_typography_token(from, token_prefix, wordmark_root, locals)
        }
        Expression::CodeBlock(stmts) => {
            eval_codeblock(stmts, token_prefix, wordmark_root, locals, |val, inner| {
                expr_uses_typography_token(val, token_prefix, wordmark_root, inner)
            })
        }
        Expression::ReadLocalVariable { name, .. } => {
            locals.get(name.as_str()).is_some_and(|c| c.uses_token)
        }
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => {
                expr_uses_typography_token(true_expr, token_prefix, wordmark_root, locals)
            }
            Some(false) => {
                expr_uses_typography_token(false_expr, token_prefix, wordmark_root, locals)
            }
            None => {
                expr_uses_typography_token(true_expr, token_prefix, wordmark_root, locals)
                    && expr_uses_typography_token(false_expr, token_prefix, wordmark_root, locals)
            }
        },
        Expression::ArrayIndex { array, index } => {
            expr_token_array_len(array, token_prefix, wordmark_root, locals)
                .is_some_and(|len| expr_index_within_bounds(index, len, locals))
        }
        Expression::BinaryExpression {
            lhs,
            rhs,
            op: '*' | '/',
            ..
        } => {
            (expr_uses_typography_token(lhs, token_prefix, wordmark_root, locals)
                && expr_is_neutral_scale(rhs, token_prefix, wordmark_root, locals))
                || (expr_uses_typography_token(rhs, token_prefix, wordmark_root, locals)
                    && expr_is_neutral_scale(lhs, token_prefix, wordmark_root, locals))
        }
        Expression::BinaryExpression {
            lhs,
            rhs,
            op: '+' | '-',
            ..
        } => {
            (is_zero_literal(lhs)
                && expr_uses_typography_token(rhs, token_prefix, wordmark_root, locals))
                || (is_zero_literal(rhs)
                    && expr_uses_typography_token(lhs, token_prefix, wordmark_root, locals))
                || (expr_uses_typography_token(lhs, token_prefix, wordmark_root, locals)
                    && expr_uses_typography_token(rhs, token_prefix, wordmark_root, locals))
        }
        _ => false,
    }
}

fn check_typography(rel: &str, doc: &Document, is_controls: bool, violations: &mut Vec<String>) {
    let empty_locals = BTreeMap::new();
    for comp in &doc.inner_components {
        let wordmark_root =
            is_exported_wordmark(doc, comp, is_controls).then_some(&comp.root_element);
        visit_component_source_exprs(comp, |elem, prop, expr, loc| {
            let line = line_of_location(loc, &*elem.borrow());
            if prop == Some("font-size")
                && !expr_uses_typography_token(expr, "type-", wordmark_root, &empty_locals)
            {
                violations.push(format!(
                    "{rel}:{line}: [typography-token] untokenized `font-size` binding. Recommended fix: bind `Tokens.type-* * 1rem` from `{TOKENS_FILE}`."
                ));
            } else if prop == Some("font-weight")
                && !expr_uses_typography_token(expr, "weight-", None, &empty_locals)
            {
                violations.push(format!(
                    "{rel}:{line}: [typography-token] untokenized `font-weight` binding. Recommended fix: bind `Tokens.weight-regular`, `Tokens.weight-semibold`, or `Tokens.weight-bold` from `{TOKENS_FILE}`."
                ));
            }
        });
    }
}

fn is_global_motion_freeze_prop(nr: &NamedReference) -> bool {
    is_global_named(nr, "Motion") && nr.declared_name() == "freeze"
}

fn expr_is_global_motion_freeze(expr: &Expression) -> bool {
    match expr {
        Expression::PropertyReference(nr) => is_global_motion_freeze_prop(nr),
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_global_motion_freeze(from)
        }
        Expression::CodeBlock(stmts) => stmts.last().is_some_and(expr_is_global_motion_freeze),
        _ => false,
    }
}

fn expr_preserves_motion_freeze(expr: &Expression) -> bool {
    match expr {
        Expression::PropertyReference(nr) => is_global_motion_freeze_prop(nr),
        Expression::BinaryExpression {
            lhs, rhs, op: '=', ..
        } => {
            (expr_is_global_motion_freeze(lhs) && eval_const_bool(rhs) == Some(true))
                || (expr_is_global_motion_freeze(rhs) && eval_const_bool(lhs) == Some(true))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '!', ..
        } => {
            (expr_is_global_motion_freeze(lhs) && eval_const_bool(rhs) == Some(false))
                || (expr_is_global_motion_freeze(rhs) && eval_const_bool(lhs) == Some(false))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '|', ..
        } => expr_preserves_motion_freeze(lhs) || expr_preserves_motion_freeze(rhs),
        Expression::BinaryExpression {
            lhs, rhs, op: '&', ..
        } => expr_preserves_motion_freeze(lhs) && expr_preserves_motion_freeze(rhs),
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_preserves_motion_freeze(from)
        }
        Expression::CodeBlock(stmts) => stmts.last().is_some_and(expr_preserves_motion_freeze),
        _ => false,
    }
}

fn root_preserves_motion_freeze(comp_root: &ElementRc) -> bool {
    let borrow = comp_root.borrow();
    borrow.binding("freeze-motion").is_some_and(|b| {
        is_source_binding(&b)
            && (expr_preserves_motion_freeze(&b.expression)
                || b.two_way_bindings.iter().any(|twb| {
                    matches!(twb, TwoWayBinding::Property { property, .. } if is_global_motion_freeze_prop(property))
                }))
    })
}

fn expr_is_exact_root_prop(expr: &Expression, comp_root: &ElementRc, prop_name: &str) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            Rc::ptr_eq(&nr.element(), comp_root) && nr.declared_name() == prop_name
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_exact_root_prop(from, comp_root, prop_name)
        }
        Expression::CodeBlock(stmts) => stmts
            .last()
            .is_some_and(|e| expr_is_exact_root_prop(e, comp_root, prop_name)),
        _ => false,
    }
}

fn expr_writes_motion_sync_vars(expr: &Expression, comp_root: &ElementRc) -> bool {
    let mut writes = false;
    expr.visit_recursive(&mut |sub| {
        if let Expression::SelfAssignment { lhs, .. } = sub
            && (expr_is_global_motion_freeze(lhs)
                || expr_is_exact_root_prop(lhs, comp_root, "freeze-motion"))
        {
            writes = true;
        }
    });
    writes
}

/// Evaluates whether every exit path through `expr` leaves `Motion.freeze`
/// equal to `root.freeze-motion`. Returns `(fallthrough_synced, all_returns_synced)`.
fn eval_motion_sync_expr(
    expr: &Expression,
    comp_root: &ElementRc,
    in_synced: bool,
) -> (Option<bool>, bool) {
    match expr {
        Expression::SelfAssignment { lhs, rhs, op, .. } if expr_is_global_motion_freeze(lhs) => {
            if expr_writes_motion_sync_vars(rhs, comp_root) {
                (Some(false), false)
            } else if *op == '=' && expr_is_exact_root_prop(rhs, comp_root, "freeze-motion") {
                (Some(true), true)
            } else if *op == '=' && expr_is_global_motion_freeze(rhs) {
                (Some(in_synced), true)
            } else {
                (Some(false), true)
            }
        }
        Expression::SelfAssignment { lhs, rhs, .. } => {
            if expr_writes_motion_sync_vars(rhs, comp_root) {
                (Some(false), false)
            } else if expr_is_exact_root_prop(lhs, comp_root, "freeze-motion") {
                (Some(false), true)
            } else {
                (Some(in_synced), true)
            }
        }
        Expression::ReturnStatement(Some(sub)) => {
            let (sub_out, sub_ret) = eval_motion_sync_expr(sub, comp_root, in_synced);
            (None, sub_ret && sub_out.unwrap_or(true))
        }
        Expression::ReturnStatement(None) => (None, in_synced),
        Expression::Cast { from, .. } => eval_motion_sync_expr(from, comp_root, in_synced),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let (c_out, c_ret) = eval_motion_sync_expr(condition, comp_root, in_synced);
            if !c_ret {
                return (None, false);
            }
            let Some(mid) = c_out else {
                return (None, true);
            };
            match eval_const_bool(condition) {
                Some(true) => eval_motion_sync_expr(true_expr, comp_root, mid),
                Some(false) => eval_motion_sync_expr(false_expr, comp_root, mid),
                None => {
                    let (t_out, t_ret) = eval_motion_sync_expr(true_expr, comp_root, mid);
                    let (f_out, f_ret) = eval_motion_sync_expr(false_expr, comp_root, mid);
                    let merged_out = match (t_out, f_out) {
                        (Some(a), Some(b)) => Some(a && b),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    (merged_out, t_ret && f_ret)
                }
            }
        }
        Expression::CodeBlock(stmts) => {
            let mut cur = in_synced;
            for stmt in stmts {
                let (s_out, s_ret) = eval_motion_sync_expr(stmt, comp_root, cur);
                if !s_ret {
                    return (None, false);
                }
                match s_out {
                    Some(next) => cur = next,
                    None => return (None, true),
                }
            }
            (Some(cur), true)
        }
        _ if expr_writes_motion_sync_vars(expr, comp_root) => (Some(false), false),
        _ => (Some(in_synced), true),
    }
}

fn expr_unconditionally_syncs_motion_freeze(expr: &Expression, comp_root: &ElementRc) -> bool {
    let (out_synced, returns_synced) = eval_motion_sync_expr(expr, comp_root, false);
    returns_synced && out_synced.unwrap_or(true)
}

fn root_syncs_freeze_motion_to_global(comp_root: &ElementRc) -> bool {
    let (has_changed_sync, has_binding_init_sync, enclosing_comp) = {
        let borrow = comp_root.borrow();
        let has_changed_sync =
            borrow
                .change_callbacks
                .get("freeze-motion")
                .is_some_and(|cb_cell| {
                    cb_cell
                        .borrow()
                        .iter()
                        .any(|expr| expr_unconditionally_syncs_motion_freeze(expr, comp_root))
                });
        let has_binding_init_sync = borrow.binding("init").is_some_and(|b| {
            is_source_binding(&b)
                && expr_unconditionally_syncs_motion_freeze(&b.expression, comp_root)
        });
        (
            has_changed_sync,
            has_binding_init_sync,
            borrow.enclosing_component.upgrade(),
        )
    };
    let has_init_sync = has_binding_init_sync
        || enclosing_comp.is_some_and(|comp| {
            comp.init_code
                .borrow()
                .iter()
                .any(|expr| expr_unconditionally_syncs_motion_freeze(expr, comp_root))
        });
    has_changed_sync && has_init_sync
}

fn is_motion_freeze_prop(
    nr: &NamedReference,
    comp_root: &ElementRc,
    allow_syncing_root: bool,
) -> bool {
    is_global_motion_freeze_prop(nr)
        || (Rc::ptr_eq(&nr.element(), comp_root)
            && nr.declared_name() == "freeze-motion"
            && (root_preserves_motion_freeze(comp_root)
                || (allow_syncing_root && root_syncs_freeze_motion_to_global(comp_root))))
}

fn expr_is_motion_freeze_flag(
    expr: &Expression,
    comp_root: &ElementRc,
    allow_syncing_root: bool,
) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            is_motion_freeze_prop(nr, comp_root, allow_syncing_root)
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_motion_freeze_flag(from, comp_root, allow_syncing_root)
        }
        Expression::CodeBlock(stmts) => stmts
            .last()
            .is_some_and(|e| expr_is_motion_freeze_flag(e, comp_root, allow_syncing_root)),
        _ => false,
    }
}

/// True when `expr == true` implies motion is NOT frozen (e.g. `!Motion.freeze`
/// or `!root.known && !root.freeze-motion`).
fn expr_guards_motion_freeze(expr: &Expression, comp_root: &ElementRc) -> bool {
    match expr {
        Expression::UnaryOp { sub, op: '!' } => expr_is_motion_freeze_flag(sub, comp_root, false),
        Expression::BinaryExpression {
            lhs, rhs, op: '=', ..
        } => {
            (expr_is_motion_freeze_flag(lhs, comp_root, false)
                && eval_const_bool(rhs) == Some(false))
                || (expr_is_motion_freeze_flag(rhs, comp_root, false)
                    && eval_const_bool(lhs) == Some(false))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '!', ..
        } => {
            (expr_is_motion_freeze_flag(lhs, comp_root, false)
                && eval_const_bool(rhs) == Some(true))
                || (expr_is_motion_freeze_flag(rhs, comp_root, false)
                    && eval_const_bool(lhs) == Some(true))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '&', ..
        } => expr_guards_motion_freeze(lhs, comp_root) || expr_guards_motion_freeze(rhs, comp_root),
        Expression::BinaryExpression {
            lhs, rhs, op: '|', ..
        } => expr_guards_motion_freeze(lhs, comp_root) && expr_guards_motion_freeze(rhs, comp_root),
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_guards_motion_freeze(from, comp_root)
        }
        Expression::CodeBlock(stmts) => stmts
            .last()
            .is_some_and(|e| expr_guards_motion_freeze(e, comp_root)),
        _ => false,
    }
}

/// True when `expr == true` when `Motion.freeze` / `root.freeze-motion` is true
/// (e.g. `Motion.freeze` or `root.freeze-motion`).
fn expr_enables_when_motion_frozen_with(
    expr: &Expression,
    comp_root: &ElementRc,
    allow_syncing_root: bool,
) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            is_motion_freeze_prop(nr, comp_root, allow_syncing_root)
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '=', ..
        } => {
            (expr_is_motion_freeze_flag(lhs, comp_root, allow_syncing_root)
                && eval_const_bool(rhs) == Some(true))
                || (expr_is_motion_freeze_flag(rhs, comp_root, allow_syncing_root)
                    && eval_const_bool(lhs) == Some(true))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '!', ..
        } => {
            (expr_is_motion_freeze_flag(lhs, comp_root, allow_syncing_root)
                && eval_const_bool(rhs) == Some(false))
                || (expr_is_motion_freeze_flag(rhs, comp_root, allow_syncing_root)
                    && eval_const_bool(lhs) == Some(false))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '|', ..
        } => {
            expr_enables_when_motion_frozen_with(lhs, comp_root, allow_syncing_root)
                || expr_enables_when_motion_frozen_with(rhs, comp_root, allow_syncing_root)
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '&', ..
        } => {
            expr_enables_when_motion_frozen_with(lhs, comp_root, allow_syncing_root)
                && expr_enables_when_motion_frozen_with(rhs, comp_root, allow_syncing_root)
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_enables_when_motion_frozen_with(from, comp_root, allow_syncing_root)
        }
        Expression::CodeBlock(stmts) => stmts.last().is_some_and(|e| {
            expr_enables_when_motion_frozen_with(e, comp_root, allow_syncing_root)
        }),
        _ => false,
    }
}

fn expr_enables_when_motion_frozen(expr: &Expression, comp_root: &ElementRc) -> bool {
    expr_enables_when_motion_frozen_with(expr, comp_root, false)
}

fn check_motion_codeblock_returns(expr: &Expression, comp_root: &ElementRc) -> (bool, bool) {
    match expr {
        Expression::ReturnStatement(Some(val)) => {
            (expr_is_valid_motion_duration(val, comp_root), true)
        }
        Expression::ReturnStatement(None) => (false, true),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let (cond_ok, cond_ret) = check_motion_codeblock_returns(condition, comp_root);
            if !cond_ok || cond_ret {
                return (cond_ok, cond_ret);
            }
            match eval_const_bool(condition) {
                Some(true) => check_motion_codeblock_returns(true_expr, comp_root),
                Some(false) => check_motion_codeblock_returns(false_expr, comp_root),
                None => {
                    let (ok_t, ret_t) = check_motion_codeblock_returns(true_expr, comp_root);
                    let (ok_f, ret_f) = check_motion_codeblock_returns(false_expr, comp_root);
                    (ok_t && ok_f, ret_t && ret_f)
                }
            }
        }
        Expression::CodeBlock(stmts) => {
            for stmt in stmts {
                let (ok, def_ret) = check_motion_codeblock_returns(stmt, comp_root);
                if !ok {
                    return (false, def_ret);
                }
                if def_ret {
                    return (true, true);
                }
            }
            (true, false)
        }
        _ => {
            let mut all_ok = true;
            expr.visit(|sub| {
                if all_ok {
                    let (ok, _) = check_motion_codeblock_returns(sub, comp_root);
                    if !ok {
                        all_ok = false;
                    }
                }
            });
            (all_ok, false)
        }
    }
}

fn expr_is_zero_duration_codeblock_returns(expr: &Expression) -> (bool, bool) {
    match expr {
        Expression::ReturnStatement(Some(val)) => (expr_is_zero_duration(val), true),
        Expression::ReturnStatement(None) => (false, true),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let (cond_ok, cond_ret) = expr_is_zero_duration_codeblock_returns(condition);
            if !cond_ok || cond_ret {
                return (cond_ok, cond_ret);
            }
            match eval_const_bool(condition) {
                Some(true) => expr_is_zero_duration_codeblock_returns(true_expr),
                Some(false) => expr_is_zero_duration_codeblock_returns(false_expr),
                None => {
                    let (ok_t, ret_t) = expr_is_zero_duration_codeblock_returns(true_expr);
                    let (ok_f, ret_f) = expr_is_zero_duration_codeblock_returns(false_expr);
                    (ok_t && ok_f, ret_t && ret_f)
                }
            }
        }
        Expression::CodeBlock(stmts) => {
            for stmt in stmts {
                let (ok, def_ret) = expr_is_zero_duration_codeblock_returns(stmt);
                if !ok {
                    return (false, def_ret);
                }
                if def_ret {
                    return (true, true);
                }
            }
            (true, false)
        }
        _ => {
            let mut all_ok = true;
            expr.visit(|sub| {
                if all_ok {
                    let (ok, _) = expr_is_zero_duration_codeblock_returns(sub);
                    if !ok {
                        all_ok = false;
                    }
                }
            });
            (all_ok, false)
        }
    }
}

fn expr_is_zero_duration(expr: &Expression) -> bool {
    match expr {
        Expression::NumberLiteral(v, _) => *v == 0.0,
        Expression::UnaryOp { sub, op: '-' | '+' }
        | Expression::Cast { from: sub, .. }
        | Expression::ReturnStatement(Some(sub)) => expr_is_zero_duration(sub),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => expr_is_zero_duration(true_expr),
            Some(false) => expr_is_zero_duration(false_expr),
            None => expr_is_zero_duration(true_expr) && expr_is_zero_duration(false_expr),
        },
        Expression::CodeBlock(stmts) => {
            let Some((last, prefix)) = stmts.split_last() else {
                return false;
            };
            for stmt in prefix {
                let (ok, def_ret) = expr_is_zero_duration_codeblock_returns(stmt);
                if !ok {
                    return false;
                }
                if def_ret {
                    return true;
                }
            }
            let (ok, def_ret) = expr_is_zero_duration_codeblock_returns(last);
            if !ok {
                return false;
            }
            def_ret || expr_is_zero_duration(last)
        }
        _ => false,
    }
}

fn expr_is_valid_motion_duration(expr: &Expression, comp_root: &ElementRc) -> bool {
    match expr {
        Expression::NumberLiteral(v, _) => *v == 0.0,
        Expression::UnaryOp { sub, op: '-' } => {
            eval_const_number(sub).is_some_and(|(v, _)| v == 0.0)
        }
        Expression::PropertyReference(nr) => {
            is_tokens_prop(nr, "motion-short", true) || is_tokens_prop(nr, "motion-medium", true)
        }
        Expression::Cast { from, .. }
        | Expression::ReturnStatement(Some(from))
        | Expression::UnaryOp { sub: from, op: '+' } => {
            expr_is_valid_motion_duration(from, comp_root)
        }
        Expression::CodeBlock(stmts) => {
            let Some((last, prefix)) = stmts.split_last() else {
                return false;
            };
            for stmt in prefix {
                let (ok, def_ret) = check_motion_codeblock_returns(stmt, comp_root);
                if !ok {
                    return false;
                }
                if def_ret {
                    return true;
                }
            }
            let (ok, def_ret) = check_motion_codeblock_returns(last, comp_root);
            if !ok {
                return false;
            }
            def_ret || expr_is_valid_motion_duration(last, comp_root)
        }
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            if expr_enables_when_motion_frozen(condition, comp_root)
                && expr_is_zero_duration(true_expr)
            {
                return true;
            }
            if expr_guards_motion_freeze(condition, comp_root) && expr_is_zero_duration(false_expr)
            {
                return true;
            }
            match eval_const_bool(condition) {
                Some(true) => expr_is_valid_motion_duration(true_expr, comp_root),
                Some(false) => expr_is_valid_motion_duration(false_expr, comp_root),
                None => {
                    expr_is_valid_motion_duration(true_expr, comp_root)
                        && expr_is_valid_motion_duration(false_expr, comp_root)
                }
            }
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '*', ..
        } => {
            (expr_is_valid_motion_duration(lhs, comp_root)
                && eval_const_number(rhs).is_some_and(|(_, u)| u == Unit::None))
                || (expr_is_valid_motion_duration(rhs, comp_root)
                    && eval_const_number(lhs).is_some_and(|(_, u)| u == Unit::None))
        }
        Expression::BinaryExpression {
            lhs, rhs, op: '/', ..
        } => {
            expr_is_valid_motion_duration(lhs, comp_root)
                && eval_const_number(rhs).is_some_and(|(v, u)| u == Unit::None && v != 0.0)
        }
        _ => false,
    }
}

fn check_anim_duration(
    rel: &str,
    comp_root: &ElementRc,
    anim_elem: &ElementRc,
    fallback_loc: Option<&SourceLocation>,
    motion_guarded: bool,
    violations: &mut Vec<String>,
) {
    if motion_guarded {
        return;
    }
    let aborrow = anim_elem.borrow();
    let duration_binding = aborrow
        .binding("duration")
        .filter(|b| is_source_binding(b) && !matches!(b.expression, Expression::Invalid));
    match duration_binding {
        None => {
            let line = line_of_location(fallback_loc, &*aborrow);
            violations.push(format!(
                "{rel}:{line}: [motion-token] `animate` block is missing an explicit `duration:`. Recommended fix: bind `duration: Tokens.motion-short` or `Tokens.motion-medium` from `{TOKENS_FILE}`, or guard the subtree under `if !Motion.freeze:`."
            ));
        }
        Some(binding) => {
            if !expr_is_valid_motion_duration(&binding.expression, comp_root) {
                let line = line_of_location(binding.span.as_ref().or(fallback_loc), &*aborrow);
                violations.push(format!(
                    "{rel}:{line}: [motion-token] unguarded animation `duration` outside `Tokens.motion-*` / `Motion.freeze`. Recommended fix: use `Tokens.motion-short` or `Tokens.motion-medium` from `{TOKENS_FILE}`, gate with `Motion.freeze ? 0ms : ...`, or place inside `if !Motion.freeze:`."
                ));
            }
        }
    }
}

fn check_freeze_motion_binding(
    rel: &str,
    comp_root: &ElementRc,
    elem: &ElementRc,
    violations: &mut Vec<String>,
) {
    let borrow = elem.borrow();
    if Rc::ptr_eq(elem, comp_root) {
        let declares_freeze = borrow.property_declarations.contains_key("freeze-motion");
        let overrides_freeze = borrow
            .binding("freeze-motion")
            .is_some_and(|b| is_source_binding(&b));
        if (declares_freeze || overrides_freeze)
            && !root_preserves_motion_freeze(comp_root)
            && !root_syncs_freeze_motion_to_global(comp_root)
        {
            let line = line_of_location(None, &*borrow);
            violations.push(format!(
                "{rel}:{line}: [motion-token] `freeze-motion` property must default to `Motion.freeze` (or propagate changes to `Motion.freeze`). Recommended fix: bind `in property <bool> freeze-motion: Motion.freeze;`."
            ));
        }
        return;
    }

    let Some(binding) = borrow.binding("freeze-motion") else {
        return;
    };
    if !is_source_binding(&binding) {
        return;
    }
    let root_forwards_motion =
        root_preserves_motion_freeze(comp_root) || root_syncs_freeze_motion_to_global(comp_root);
    let expr_ok = !matches!(binding.expression, Expression::Invalid)
        && (expr_preserves_motion_freeze(&binding.expression)
            || (root_forwards_motion
                && expr_enables_when_motion_frozen_with(&binding.expression, comp_root, true)));
    let twb_ok = binding.two_way_bindings.iter().any(|twb| {
        matches!(twb, TwoWayBinding::Property { property, .. }
            if is_global_motion_freeze_prop(property)
                || (root_forwards_motion
                    && Rc::ptr_eq(&property.element(), comp_root)
                    && property.declared_name() == "freeze-motion"))
    });
    if !expr_ok && !twb_ok {
        let line = line_of_location(binding.span.as_ref(), &*borrow);
        violations.push(format!(
            "{rel}:{line}: [motion-token] `freeze-motion:` binding must preserve `Motion.freeze` (or `root.freeze-motion`). Recommended fix: pass `Motion.freeze` or `root.freeze-motion`."
        ));
    }
}

fn check_animations(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    for comp in &doc.inner_components {
        object_tree::recurse_elem(&comp.root_element, &false, &mut |elem, &parent_guarded| {
            check_freeze_motion_binding(rel, &comp.root_element, elem, violations);
            let borrow = elem.borrow();
            let self_guarded = borrow.repeated.as_ref().is_some_and(|rep| {
                rep.is_conditional_element
                    && expr_guards_motion_freeze(&rep.model, &comp.root_element)
            });
            let motion_guarded = parent_guarded || self_guarded;

            for (_, cell) in borrow.real_bindings() {
                let b = cell.borrow();
                if let Some(anim) = &b.animation {
                    match anim {
                        PropertyAnimation::Static(anim_elem) => {
                            check_anim_duration(
                                rel,
                                &comp.root_element,
                                anim_elem,
                                b.span.as_ref(),
                                motion_guarded,
                                violations,
                            );
                        }
                        PropertyAnimation::Transition { animations, .. } => {
                            for tpa in animations {
                                check_anim_duration(
                                    rel,
                                    &comp.root_element,
                                    &tpa.animation,
                                    b.span.as_ref(),
                                    motion_guarded,
                                    violations,
                                );
                            }
                        }
                    }
                }
            }
            for tr in &borrow.transitions {
                for (_, loc, anim_elem) in &tr.property_animations {
                    check_anim_duration(
                        rel,
                        &comp.root_element,
                        anim_elem,
                        Some(loc),
                        motion_guarded,
                        violations,
                    );
                }
                if let Some((loc, anim_elem)) = &tr.catch_all_property_animation {
                    check_anim_duration(
                        rel,
                        &comp.root_element,
                        anim_elem,
                        Some(loc),
                        motion_guarded,
                        violations,
                    );
                }
            }

            motion_guarded
        });
    }
}

fn check_std_widget_imports(
    rel: &str,
    doc: &Document,
    is_controls: bool,
    seen_std_widgets: &mut BTreeSet<(String, String)>,
    violations: &mut Vec<String>,
) {
    for import in &doc.imports {
        if import.file != "std-widgets.slint" {
            continue;
        }
        let line_no = import
            .import_uri_token
            .source_file
            .line_column(import.import_uri_token.span().offset, ByteFormat::Utf8)
            .0
            .max(1);
        let widgets: Vec<String> = match &import.import_kind {
            ImportKind::ImportList(list) => ImportedName::extract_imported_names(list)
                .map(|n| n.external_name.to_string())
                .collect(),
            ImportKind::ModuleReexport(exports_list) => {
                if exports_list
                    .ExportModule()
                    .and_then(|m| m.child_token(SyntaxKind::Star))
                    .is_some()
                {
                    let mut all: Vec<String> =
                        RAW_STD_WIDGETS.iter().map(|s| (*s).to_owned()).collect();
                    if !is_controls {
                        all.push("ScrollView".to_owned());
                    }
                    all
                } else {
                    exports_list
                        .ExportSpecifier()
                        .map(|s| ExportedName::from_export_specifier(&s).0.to_string())
                        .collect()
                }
            }
            ImportKind::FileImport => Vec::new(),
        };
        for widget in widgets {
            let is_scroll_view = !is_controls && widget == "ScrollView";
            if !RAW_STD_WIDGETS.contains(&widget.as_str()) && !is_scroll_view {
                continue;
            }
            seen_std_widgets.insert((rel.to_owned(), widget.clone()));
            let allowed = PRE_MIGRATION_STD_WIDGETS
                .iter()
                .any(|&(f, w, _)| f == rel && w == widget);
            if !allowed {
                let replacement = match widget.as_str() {
                    "Button" => "`ActionButton` or `PrimaryButton`",
                    "LineEdit" => "`TextField`",
                    "ScrollView" => "`ScrollContainer` or `VirtualScrollContainer`",
                    _ => "`CheckField`",
                };
                violations.push(format!(
                    "{rel}:{line_no}: [raw-std-widget-import] raw `std-widgets` `{widget}` import outside pre-migration repair ledger. Recommended fix: use {replacement} from `{CONTROLS_FILE}`."
                ));
            }
        }
    }
}

fn comp_is_defined_in_controls(comp: &Component) -> bool {
    Spanned::source_file(&*comp.root_element.borrow()).is_some_and(|sf| {
        sf.path()
            .as_native_path()
            .is_some_and(|p| p.ends_with(CONTROLS_FILE))
    })
}

fn comp_is_std_widgets_scroll_view(comp: &Component) -> bool {
    comp.id == "ScrollView"
        && Spanned::source_file(&*comp.root_element.borrow())
            .is_some_and(|sf| sf.path().is_builtin())
}

fn element_uses_raw_scroll_view(elem: &ElementRc) -> bool {
    let borrow = elem.borrow();
    if borrow
        .builtin_type()
        .is_some_and(|bt| bt.name == "ScrollView")
    {
        return true;
    }
    let mut base = borrow.base_type.clone();
    drop(borrow);
    while let ElementType::Component(comp) = base {
        if comp_is_defined_in_controls(&comp) {
            return false;
        }
        if comp_is_std_widgets_scroll_view(&comp) {
            return true;
        }
        base = comp.root_element.borrow().base_type.clone();
    }
    false
}

fn check_raw_scroll_views(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    for comp in &doc.inner_components {
        object_tree::recurse_elem(&comp.root_element, &(), &mut |elem, ()| {
            if element_uses_raw_scroll_view(elem) {
                let line = line_of_location(None, &*elem.borrow());
                violations.push(format!(
                    "{rel}:{line}: [raw-std-widget-import] raw `ScrollView` used outside `{CONTROLS_FILE}`. Recommended fix: use `ScrollContainer` or `VirtualScrollContainer` from `{CONTROLS_FILE}`."
                ));
            }
        });
    }
}

fn expr_is_non_empty_string(expr: &Expression) -> bool {
    match expr {
        Expression::Invalid => false,
        Expression::StringLiteral(s) => !s.trim().is_empty(),
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_non_empty_string(from)
        }
        Expression::CodeBlock(stmts) => stmts.last().is_some_and(expr_is_non_empty_string),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => expr_is_non_empty_string(true_expr),
            Some(false) => expr_is_non_empty_string(false_expr),
            None => expr_is_non_empty_string(true_expr) && expr_is_non_empty_string(false_expr),
        },
        Expression::BinaryExpression {
            lhs, rhs, op: '+', ..
        } => expr_is_non_empty_string(lhs) || expr_is_non_empty_string(rhs),
        _ => true,
    }
}

fn binding_has_non_empty_string(binding: &BindingExpression) -> bool {
    if !is_source_binding(binding) {
        return false;
    }
    if !binding.two_way_bindings.is_empty() {
        return true;
    }
    expr_is_non_empty_string(&binding.expression)
}

fn extract_enum_value(expr: &Expression, enum_name: &str) -> Option<String> {
    match expr {
        Expression::EnumerationValue(ev) if ev.enumeration.name == enum_name => {
            ev.enumeration.values.get(ev.value).map(ToString::to_string)
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            extract_enum_value(from, enum_name)
        }
        Expression::CodeBlock(stmts) => stmts.last().and_then(|e| extract_enum_value(e, enum_name)),
        _ => None,
    }
}

fn binding_enum_value(binding: &BindingExpression, enum_name: &str) -> Option<String> {
    if !is_source_binding(binding) {
        return None;
    }
    extract_enum_value(&binding.expression, enum_name)
}

fn find_exported_component(doc: &Document, name: &str) -> Option<Rc<Component>> {
    doc.exports.find(name)?.left()
}

fn element_inherits_component(elem: &ElementRc, target_id: &str) -> bool {
    let mut base = elem.borrow().base_type.clone();
    while let ElementType::Component(comp) = base {
        if comp.id == target_id {
            return true;
        }
        base = comp.root_element.borrow().base_type.clone();
    }
    false
}

fn check_icon_button_labels(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    for comp in &doc.inner_components {
        object_tree::recurse_elem(&comp.root_element, &(), &mut |elem, ()| {
            if Rc::ptr_eq(elem, &comp.root_element) && comp.id == "IconButton" {
                return;
            }
            if !element_inherits_component(elem, "IconButton") {
                return;
            }
            let borrow = elem.borrow();
            let has_label = borrow
                .binding("label")
                .is_some_and(|b| binding_has_non_empty_string(&b));
            if !has_label {
                let line = line_of_location(None, &*borrow);
                violations.push(format!(
                    "{rel}:{line}: [accessible-control-semantics] `IconButton` instantiation is missing a non-empty `label:`. Recommended fix: set an explicit non-empty `label:` string so `accessible-label` is never empty."
                ));
            }
        });
    }
}

fn is_element_statically_hidden(elem: &ElementRc) -> bool {
    let borrow = elem.borrow();
    if let Some(rep) = &borrow.repeated
        && rep.is_conditional_element
        && eval_const_bool(&rep.model) == Some(false)
    {
        return true;
    }
    if borrow
        .binding("visible")
        .is_some_and(|b| is_source_binding(&b) && eval_const_bool(&b.expression) == Some(false))
    {
        return true;
    }
    if borrow.binding("opacity").is_some_and(|b| {
        is_source_binding(&b) && eval_const_number(&b.expression).is_some_and(|(v, _)| v <= 0.0)
    }) {
        return true;
    }
    for dim in ["width", "height"] {
        if borrow.binding(dim).is_some_and(|b| {
            is_source_binding(&b) && eval_const_number(&b.expression).is_some_and(|(v, _)| v <= 0.0)
        }) {
            return true;
        }
    }
    false
}

fn expr_displays_root_prop(expr: &Expression, comp_root: &ElementRc, prop_name: &str) -> bool {
    match expr {
        Expression::PropertyReference(nr) => {
            Rc::ptr_eq(&nr.element(), comp_root) && nr.declared_name() == prop_name
        }
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_displays_root_prop(from, comp_root, prop_name)
        }
        Expression::CodeBlock(stmts) => stmts
            .last()
            .is_some_and(|e| expr_displays_root_prop(e, comp_root, prop_name)),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => match eval_const_bool(condition) {
            Some(true) => expr_displays_root_prop(true_expr, comp_root, prop_name),
            Some(false) => expr_displays_root_prop(false_expr, comp_root, prop_name),
            None => {
                expr_displays_root_prop(true_expr, comp_root, prop_name)
                    && expr_displays_root_prop(false_expr, comp_root, prop_name)
            }
        },
        Expression::BinaryExpression {
            lhs, rhs, op: '+', ..
        } => {
            expr_displays_root_prop(lhs, comp_root, prop_name)
                || expr_displays_root_prop(rhs, comp_root, prop_name)
        }
        _ => false,
    }
}

fn binding_displays_root_prop(
    binding: &BindingExpression,
    comp_root: &ElementRc,
    prop_name: &str,
) -> bool {
    if !is_source_binding(binding) {
        return false;
    }
    if binding.two_way_bindings.iter().any(|tw| {
        tw.property().is_some_and(|nr| {
            Rc::ptr_eq(&nr.element(), comp_root) && nr.declared_name() == prop_name
        })
    }) {
        return true;
    }
    expr_displays_root_prop(&binding.expression, comp_root, prop_name)
}

fn expr_is_transparent_color(expr: &Expression) -> bool {
    match expr {
        Expression::Cast {
            from,
            to: Type::Color,
        } => as_number_literal(from).is_some_and(|(v, u)| u == Unit::None && v == 0.0),
        Expression::Cast { from, .. } | Expression::ReturnStatement(Some(from)) => {
            expr_is_transparent_color(from)
        }
        Expression::CodeBlock(stmts) => stmts.last().is_some_and(expr_is_transparent_color),
        _ => false,
    }
}

fn visit_unhidden_elements(elem: &ElementRc, f: &mut impl FnMut(&ElementRc)) {
    if is_element_statically_hidden(elem) {
        return;
    }
    f(elem);
    let children = elem.borrow().children.clone();
    for child in &children {
        visit_unhidden_elements(child, f);
    }
}

fn check_controls_semantics(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    for &(component, required_root_props) in ROOT_SEMANTIC_SPECS {
        let Some(comp) = find_exported_component(doc, component) else {
            violations.push(format!(
                "{rel}:1: [accessible-control-semantics] expected exported component `{component}` in `{CONTROLS_FILE}`. Recommended fix: restore `{component}` with explicit root `accessible-role` and `accessible-label`."
            ));
            continue;
        };
        let root_el = comp.root_element.borrow();
        let line = line_of_location(None, &*root_el);
        let has_root_role = root_el
            .binding("accessible-role")
            .is_some_and(|b| binding_enum_value(&b, "AccessibleRole").is_some_and(|r| r != "none"));
        let has_root_label = root_el
            .binding("accessible-label")
            .is_some_and(|b| binding_has_non_empty_string(&b));
        if !has_root_role || !has_root_label {
            violations.push(format!(
                "{rel}:{line}: [accessible-control-semantics] `{component}` root must declare non-`none` `accessible-role:` and non-empty `accessible-label:`. Recommended fix: bind semantic role and non-empty label on the component root in `{CONTROLS_FILE}`."
            ));
        }
        for &prop in required_root_props {
            let ok = root_el.binding(prop).is_some_and(|b| {
                is_source_binding(&b)
                    && if prop == "accessible-checkable" {
                        eval_const_bool(&b.expression) == Some(true)
                    } else {
                        true
                    }
            });
            if !ok {
                violations.push(format!(
                    "{rel}:{line}: [accessible-control-semantics] `{component}` root is missing state/value binding `{prop}:`. Recommended fix: preserve `{prop}` on the component root in `{CONTROLS_FILE}`."
                ));
            }
        }
    }

    check_compound_item_semantics(
        rel,
        doc,
        "Segmented",
        "radio-button",
        &[
            ("accessible-checkable", Some(true)),
            ("accessible-checked", None),
            ("accessible-enabled", None),
        ],
        violations,
    );
    for tab_component in ["WorkspaceSwitch", "InspectorTabs"] {
        check_compound_item_semantics(
            rel,
            doc,
            tab_component,
            "tab",
            &[
                ("accessible-item-selectable", Some(true)),
                ("accessible-item-selected", None),
            ],
            violations,
        );
    }
    check_dialog_and_status_semantics(rel, doc, violations);
}

fn check_inline_notice_subtree(
    elem: &ElementRc,
    notice_root: &ElementRc,
    ancestor_polite: bool,
    has_dot: &mut bool,
    has_polite_message: &mut bool,
) {
    if is_element_statically_hidden(elem) {
        return;
    }
    if element_inherits_component(elem, "StatusDot") {
        *has_dot = true;
    }
    let (ancestor_polite_here, text_is_visible_root_msg, text_self_polite, children) = {
        let b = elem.borrow();
        let is_text = b.builtin_type().is_some_and(|bt| bt.name == "Text");
        let explicit_role = b
            .binding("accessible-role")
            .and_then(|bind| binding_enum_value(&bind, "AccessibleRole"));
        let has_polite = b.binding("accessible-live-region").is_some_and(|bind| {
            binding_enum_value(&bind, "AccessibleLiveness").as_deref() == Some("polite")
        });
        let label_displays_root = b
            .binding("accessible-label")
            .is_some_and(|bind| binding_displays_root_prop(&bind, notice_root, "text"));
        let explicit_label_ok = b
            .binding("accessible-label")
            .is_none_or(|bind| binding_displays_root_prop(&bind, notice_root, "text"));
        let text_ok = is_text
            && b.binding("text")
                .is_some_and(|bind| binding_displays_root_prop(&bind, notice_root, "text"));
        let text_polite =
            text_ok && has_polite && explicit_role.as_deref() != Some("none") && explicit_label_ok;
        let container_polite = has_polite
            && explicit_role.as_deref().is_some_and(|r| r != "none")
            && label_displays_root;
        (container_polite, text_ok, text_polite, b.children.clone())
    };
    let next_ancestor_polite = ancestor_polite || ancestor_polite_here;
    if text_is_visible_root_msg && (text_self_polite || ancestor_polite) {
        *has_polite_message = true;
    }
    for child in &children {
        check_inline_notice_subtree(
            child,
            notice_root,
            next_ancestor_polite,
            has_dot,
            has_polite_message,
        );
    }
}

fn check_dialog_and_status_semantics(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    // DialogCard wraps an inner card Rectangle (direct child of root) inside a
    // transparent centering wrapper; require role + label on the inner card itself.
    if let Some(comp) = find_exported_component(doc, "DialogCard") {
        let root_el = comp.root_element.borrow();
        let line = line_of_location(None, &*root_el);
        let has_labeled_card = root_el.children.iter().any(|child| {
            if is_element_statically_hidden(child) {
                return false;
            }
            let cb = child.borrow();
            let has_role = cb.binding("accessible-role").is_some_and(|b| {
                binding_enum_value(&b, "AccessibleRole").is_some_and(|r| r != "none")
            });
            let has_label = cb
                .binding("accessible-label")
                .is_some_and(|b| binding_has_non_empty_string(&b));
            has_role && has_label
        });
        if !has_labeled_card {
            violations.push(format!(
                "{rel}:{line}: [accessible-control-semantics] `DialogCard` inner card must declare non-`none` `accessible-role:` and non-empty `accessible-label:` on the same card element. Recommended fix: preserve `accessible-role: groupbox` and `accessible-label: root.title` on the inner card."
            ));
        }
    } else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `DialogCard` in `{CONTROLS_FILE}`. Recommended fix: restore `DialogCard`."
        ));
    }

    if let Some(comp) = find_exported_component(doc, "InlineNotice") {
        let line = line_of_location(None, &*comp.root_element.borrow());
        let mut has_dot = false;
        let mut has_polite_message = false;
        check_inline_notice_subtree(
            &comp.root_element,
            &comp.root_element,
            false,
            &mut has_dot,
            &mut has_polite_message,
        );
        if !has_dot || !has_polite_message {
            violations.push(format!(
                "{rel}:{line}: [accessible-control-semantics] `InlineNotice` must pair `StatusDot` + visible `Text` bound to `root.text` and `accessible-live-region: polite` on the message element or an ancestor containing it. Recommended fix: preserve non-color indicator, visible message text, and polite live announcement."
            ));
        }
    }

    if let Some(comp) = find_exported_component(doc, "StatusBadge") {
        let line = line_of_location(None, &*comp.root_element.borrow());
        let mut has_text = false;
        let mut has_indicator = false;
        visit_unhidden_elements(&comp.root_element, &mut |el| {
            if Rc::ptr_eq(el, &comp.root_element) {
                return;
            }
            let b = el.borrow();
            let builtin_name = b.builtin_type().map(|bt| bt.name.clone());
            if builtin_name.as_deref() == Some("Text")
                && b.binding("text").is_some_and(|bind| {
                    binding_displays_root_prop(&bind, &comp.root_element, "text")
                })
            {
                has_text = true;
            }
            if element_inherits_component(el, "StatusDot")
                || builtin_name.as_deref() == Some("Path")
            {
                has_indicator = true;
            } else if builtin_name.as_deref() == Some("Rectangle") {
                let has_w = b.binding("width").is_some_and(|w| {
                    is_source_binding(&w)
                        && eval_const_number(&w.expression).is_none_or(|(v, _)| v > 0.0)
                });
                let has_h = b.binding("height").is_some_and(|h| {
                    is_source_binding(&h)
                        && eval_const_number(&h.expression).is_none_or(|(v, _)| v > 0.0)
                });
                let has_bg = b.binding("background").is_some_and(|bg| {
                    is_source_binding(&bg) && !expr_is_transparent_color(&bg.expression)
                });
                if has_w && has_h && has_bg {
                    has_indicator = true;
                }
            }
        });
        if !has_text || !has_indicator {
            violations.push(format!(
                "{rel}:{line}: [accessible-control-semantics] `StatusBadge` must render an unhidden indicator alongside an unhidden `Text` element displaying `root.text`. Recommended fix: preserve both the status indicator and visible label text."
            ));
        }
    }

    check_drawer_sheet_semantics(rel, doc, violations);
}

fn find_drawer_sheet_header(root_el: &ElementRc) -> Option<ElementRc> {
    let find_first_unhidden = |parent: &ElementRc, builtin: &str| -> Option<ElementRc> {
        parent.borrow().children.iter().find_map(|child| {
            if is_element_statically_hidden(child) {
                return None;
            }
            let is_match = child
                .borrow()
                .builtin_type()
                .is_some_and(|bt| bt.name == builtin);
            is_match.then(|| child.clone())
        })
    };

    let sheet_layout = find_first_unhidden(root_el, "VerticalLayout").or_else(|| {
        find_first_unhidden(root_el, "Rectangle")
            .and_then(|card| find_first_unhidden(&card, "VerticalLayout"))
    })?;
    sheet_layout
        .borrow()
        .children
        .iter()
        .find(|child| !is_element_statically_hidden(child))
        .filter(|first| {
            first
                .borrow()
                .builtin_type()
                .is_some_and(|bt| bt.name == "HorizontalLayout")
        })
        .cloned()
}

#[derive(Clone, Copy)]
struct PathSatisfaction {
    fallthrough_satisfied: bool,
    returns_satisfied: bool,
    definitely_returns: bool,
}

fn eval_codeblock_paths(
    stmts: &[Expression],
    predicate: &dyn Fn(&Expression) -> bool,
) -> PathSatisfaction {
    let mut satisfied_so_far = false;
    let mut returns_ok = true;
    for stmt in stmts {
        if satisfied_so_far {
            return PathSatisfaction {
                fallthrough_satisfied: true,
                returns_satisfied: returns_ok,
                definitely_returns: false,
            };
        }
        let s = eval_expr_paths(stmt, predicate);
        returns_ok &= s.returns_satisfied;
        if !returns_ok {
            return PathSatisfaction {
                fallthrough_satisfied: false,
                returns_satisfied: false,
                definitely_returns: s.definitely_returns,
            };
        }
        if s.definitely_returns {
            return PathSatisfaction {
                fallthrough_satisfied: false,
                returns_satisfied: returns_ok,
                definitely_returns: true,
            };
        }
        if s.fallthrough_satisfied {
            satisfied_so_far = true;
        }
    }
    PathSatisfaction {
        fallthrough_satisfied: satisfied_so_far,
        returns_satisfied: returns_ok,
        definitely_returns: false,
    }
}

fn eval_expr_paths(expr: &Expression, predicate: &dyn Fn(&Expression) -> bool) -> PathSatisfaction {
    if predicate(expr) {
        return PathSatisfaction {
            fallthrough_satisfied: true,
            returns_satisfied: true,
            definitely_returns: false,
        };
    }
    match expr {
        Expression::FunctionCall { arguments, .. } => {
            for arg in arguments {
                let a = eval_expr_paths(arg, predicate);
                if a.definitely_returns || a.fallthrough_satisfied || !a.returns_satisfied {
                    return a;
                }
            }
            PathSatisfaction {
                fallthrough_satisfied: false,
                returns_satisfied: true,
                definitely_returns: false,
            }
        }
        Expression::ReturnStatement(Some(sub)) => {
            let s = eval_expr_paths(sub, predicate);
            PathSatisfaction {
                fallthrough_satisfied: false,
                returns_satisfied: s.returns_satisfied
                    && (s.definitely_returns || s.fallthrough_satisfied),
                definitely_returns: true,
            }
        }
        Expression::ReturnStatement(None) => PathSatisfaction {
            fallthrough_satisfied: false,
            returns_satisfied: false,
            definitely_returns: true,
        },
        Expression::Cast { from, .. } => eval_expr_paths(from, predicate),
        Expression::Condition {
            condition,
            true_expr,
            false_expr,
            ..
        } => {
            let c = eval_expr_paths(condition, predicate);
            if c.definitely_returns || c.fallthrough_satisfied || !c.returns_satisfied {
                return c;
            }
            match eval_const_bool(condition) {
                Some(true) => eval_expr_paths(true_expr, predicate),
                Some(false) => eval_expr_paths(false_expr, predicate),
                None => {
                    let t = eval_expr_paths(true_expr, predicate);
                    let f = eval_expr_paths(false_expr, predicate);
                    let definitely_returns = t.definitely_returns && f.definitely_returns;
                    let returns_satisfied = t.returns_satisfied && f.returns_satisfied;
                    let fallthrough_satisfied = !definitely_returns
                        && (t.definitely_returns || t.fallthrough_satisfied)
                        && (f.definitely_returns || f.fallthrough_satisfied);
                    PathSatisfaction {
                        fallthrough_satisfied,
                        returns_satisfied,
                        definitely_returns,
                    }
                }
            }
        }
        Expression::CodeBlock(stmts) => eval_codeblock_paths(stmts, predicate),
        _ => PathSatisfaction {
            fallthrough_satisfied: false,
            returns_satisfied: true,
            definitely_returns: false,
        },
    }
}

fn expr_satisfies_on_all_paths(expr: &Expression, predicate: &dyn Fn(&Expression) -> bool) -> bool {
    let p = eval_expr_paths(expr, predicate);
    p.returns_satisfied && (p.definitely_returns || p.fallthrough_satisfied)
}

fn expr_invokes_root_callback(expr: &Expression, comp_root: &ElementRc, callback: &str) -> bool {
    expr_satisfies_on_all_paths(expr, &|sub| {
        matches!(
            sub,
            Expression::FunctionCall {
                function: Callable::Callback(nr),
                ..
            } if Rc::ptr_eq(&nr.element(), comp_root) && nr.declared_name() == callback
        )
    })
}

fn resolve_nearest_source_binding(elem: &ElementRc, prop: &str) -> Option<Expression> {
    if let Some(bind) = elem.borrow().binding(prop)
        && is_source_binding(&bind)
    {
        return Some(bind.expression.clone());
    }
    let mut base = elem.borrow().base_type.clone();
    while let ElementType::Component(base_comp) = base {
        let root_borrow = base_comp.root_element.borrow();
        if let Some(bind) = root_borrow.binding(prop)
            && is_source_binding(&bind)
        {
            return Some(bind.expression.clone());
        }
        base = root_borrow.base_type.clone();
    }
    None
}

fn check_drawer_sheet_semantics(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    let Some(comp) = find_exported_component(doc, "DrawerSheet") else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `DrawerSheet` in `{CONTROLS_FILE}`. Recommended fix: restore `DrawerSheet`."
        ));
        return;
    };
    let line = line_of_location(None, &*comp.root_element.borrow());
    let Some(header) = find_drawer_sheet_header(&comp.root_element) else {
        violations.push(format!(
            "{rel}:{line}: [accessible-control-semantics] `DrawerSheet` must render a header `HorizontalLayout` containing an unhidden `Text` displaying `root.title` and an unhidden enabled dismiss `IconButton` (`icon: Icons.close`, non-empty `label:`, non-empty `description:`, and `clicked => {{ root.dismissed(); }}`). Recommended fix: preserve the `DrawerSheet` header title and dismiss button semantics."
        ));
        return;
    };
    let mut has_title_text = false;
    let mut has_dismiss_button = false;
    visit_unhidden_elements(&header, &mut |el| {
        let b = el.borrow();
        let builtin_name = b.builtin_type().map(|bt| bt.name.clone());
        if builtin_name.as_deref() == Some("Text")
            && b.binding("text")
                .is_some_and(|bind| binding_displays_root_prop(&bind, &comp.root_element, "title"))
        {
            has_title_text = true;
        }
        if element_inherits_component(el, "IconButton") {
            let is_always_enabled = resolve_nearest_source_binding(el, "enabled")
                .is_none_or(|expr| eval_const_bool(&expr) == Some(true));
            let has_close_icon = b.binding("icon").is_some_and(|bind| {
                is_source_binding(&bind) && expr_is_global_prop(&bind.expression, "Icons", "close")
            });
            let has_label = b
                .binding("label")
                .is_some_and(|bind| binding_has_non_empty_string(&bind));
            let has_description = b
                .binding("description")
                .is_some_and(|bind| binding_has_non_empty_string(&bind));
            let has_dismissed_click = b.binding("clicked").is_some_and(|bind| {
                is_source_binding(&bind)
                    && expr_invokes_root_callback(&bind.expression, &comp.root_element, "dismissed")
            });
            if is_always_enabled
                && has_close_icon
                && has_label
                && has_description
                && has_dismissed_click
            {
                has_dismiss_button = true;
            }
        }
    });
    if !has_title_text || !has_dismiss_button {
        violations.push(format!(
            "{rel}:{line}: [accessible-control-semantics] `DrawerSheet` header must render an unhidden `Text` element displaying `root.title` and an unhidden enabled dismiss `IconButton` with `icon: Icons.close`, non-empty `label:`, non-empty `description:`, and `clicked => {{ root.dismissed(); }}`. Recommended fix: preserve header title text and dismiss button semantics in `DrawerSheet`."
        ));
    }
}

fn is_purely_decorative_subtree(elem: &ElementRc) -> bool {
    let mut decorative = true;
    object_tree::recurse_elem(elem, &(), &mut |el, ()| {
        let b = el.borrow();
        if b.builtin_type()
            .is_some_and(|bt| matches!(bt.name.as_str(), "TouchArea" | "FocusScope" | "TextInput"))
        {
            decorative = false;
        }
        for (prop, cell) in b.real_bindings() {
            let bind = cell.borrow();
            if !is_source_binding(&bind) {
                continue;
            }
            if prop.starts_with("accessible-") {
                let is_role_none = prop == "accessible-role"
                    && binding_enum_value(&bind, "AccessibleRole").as_deref() == Some("none");
                if !is_role_none {
                    decorative = false;
                }
            } else if matches!(prop.as_str(), "clicked" | "key-pressed" | "pointer-event") {
                decorative = false;
            }
        }
    });
    decorative
}

fn check_compound_item_semantics(
    rel: &str,
    doc: &Document,
    component: &str,
    expected_item_role: &str,
    required_props: &[(&str, Option<bool>)],
    violations: &mut Vec<String>,
) {
    let Some(comp) = find_exported_component(doc, component) else {
        return;
    };
    let line = line_of_location(None, &*comp.root_element.borrow());
    let is_complete_item = |elem: &ElementRc| -> bool {
        let b = elem.borrow();
        let has_role = b.binding("accessible-role").is_some_and(|bind| {
            binding_enum_value(&bind, "AccessibleRole").as_deref() == Some(expected_item_role)
        });
        let has_label = b
            .binding("accessible-label")
            .is_some_and(|bind| binding_has_non_empty_string(&bind));
        let has_all_props = required_props.iter().all(|&(prop, expected_bool)| {
            b.binding(prop).is_some_and(|bind| {
                is_source_binding(&bind)
                    && expected_bool.is_none_or(|v| eval_const_bool(&bind.expression) == Some(v))
            })
        });
        has_role && has_label && has_all_props
    };

    let mut complete_count = 0_usize;
    let mut all_item_repeaters_complete = true;
    object_tree::recurse_elem(
        &comp.root_element,
        &false,
        &mut |elem, &has_complete_ancestor| {
            let is_repeater = elem
                .borrow()
                .repeated
                .as_ref()
                .is_some_and(|r| !r.is_conditional_element);
            if is_repeater {
                if is_complete_item(elem) {
                    complete_count += 1;
                    return true;
                }
                if !(has_complete_ancestor && is_purely_decorative_subtree(elem)) {
                    all_item_repeaters_complete = false;
                }
            }
            has_complete_ancestor
        },
    );

    if complete_count == 0 || !all_item_repeaters_complete {
        let prop_names: Vec<&str> = required_props.iter().map(|&(p, _)| p).collect();
        violations.push(format!(
            "{rel}:{line}: [accessible-control-semantics] every `{component}` repeated item template must declare `accessible-role: {expected_item_role}`, non-empty `accessible-label:`, and {} on the item element itself. Recommended fix: preserve item role, label, and state bindings on every repeated item in `{CONTROLS_FILE}`.",
            prop_names.join(", ")
        ));
    }
}

fn check_stage_semantics(rel: &str, doc: &Document, violations: &mut Vec<String>) {
    let Some(comp) = find_exported_component(doc, "Scrubber") else {
        violations.push(format!(
            "{rel}:1: [accessible-control-semantics] expected exported component `Scrubber` in `{STAGE_FILE}`. Recommended fix: restore `Scrubber` with slider role, label, and value semantics."
        ));
        return;
    };
    let root_el = comp.root_element.borrow();
    let line = line_of_location(None, &*root_el);
    let has_role = root_el
        .binding("accessible-role")
        .is_some_and(|b| binding_enum_value(&b, "AccessibleRole").as_deref() == Some("slider"));
    let has_label = root_el
        .binding("accessible-label")
        .is_some_and(|b| binding_has_non_empty_string(&b));
    if !has_role || !has_label {
        violations.push(format!(
            "{rel}:{line}: [accessible-control-semantics] `Scrubber` root must declare `accessible-role: slider` and non-empty `accessible-label:`. Recommended fix: preserve slider role and label in `{STAGE_FILE}`."
        ));
    }
    for prop in [
        "accessible-enabled",
        "accessible-value",
        "accessible-value-minimum",
        "accessible-value-maximum",
        "accessible-value-step",
    ] {
        if !root_el.binding(prop).is_some_and(|b| is_source_binding(&b)) {
            violations.push(format!(
                "{rel}:{line}: [accessible-control-semantics] `Scrubber` root is missing state/value binding `{prop}:`. Recommended fix: preserve `{prop}` on `Scrubber` in `{STAGE_FILE}`."
            ));
        }
    }
}

#[cfg(test)]
mod tests;
