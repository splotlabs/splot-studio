// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fmt::Write as _;

use super::*;

#[test]
fn repository_slint_tree_passes_ui_guard() {
    check().unwrap_or_else(|e| unreachable!("repository UI guard failed: {e}"));
}

#[test]
fn passing_fixtures_allow_comments_strings_tokens_shadowing_and_data_overlays() {
    let files = vec![
        (
            "crates/studio-app/ui/local-controls.slint".to_owned(),
            "export component Button inherits Rectangle { background: transparent; }".to_owned(),
        ),
        (
            "crates/studio-app/ui/example-panel.slint".to_owned(),
            r#"
            import { Tokens } from "tokens.slint";
            import { IconButton } from "controls.slint";
            import { Button } from "./local-controls.slint";
            // Raw hex inside comment #ff00aa and red should be ignored.
            /* Outer /* nested comment */ #123456 and Tokens.brand and font-size: 9px; */
            export component ExamplePanel inherits Rectangle {
                in property <bool> compact: false;
                background: Tokens.surface;
                border-width: 1px;
                Rectangle { background: transparent; height: 1px; }
                Button {}
                Text {
                    text: "hash #deadbeef rgb(1, 2, 3) red aquamarine";
                    color: Tokens.text;
                    font-size:
                        Tokens.type-body * 1rem;
                    font-weight:
                        Tokens.weight-semibold;
                }
                Text {
                    text: "responsive";
                    color: Tokens.text;
                    font-size: root.width < 400px ? Tokens.type-caption * 1rem : Tokens.type-body * 1rem;
                    font-weight: (0) + ([Tokens.weight-regular, Tokens.weight-bold][root.compact ? 0 : 1]);
                }
                Text {
                    text: "scaled";
                    color: Tokens.text;
                    font-size: (Tokens.type-body) * (root.compact ? 0.9 : 1) * 1rem;
                    font-weight: { Tokens.weight-regular };
                }
                // Repeater variable shadowing a CSS named color must not trigger chrome-color-literal.
                for aquamarine in [Tokens.surface]: Rectangle {
                    background: aquamarine;
                }
                property <string> café: "Ready";
                IconButton { label: "Previous"; icon: "M 0 0"; } IconButton { label: { "Next" } icon: "M 1 1"; }
                IconButton { label: "Say \"Go\""; icon: "M 2 2"; }
            }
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
            import { Tokens } from 'tokens.slint';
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
            .replace('\'', "\""),
        ),
    ];
    let violations = check_sources(&files);
    assert!(
        violations.is_empty(),
        "expected passing fixtures to have zero violations, got: {violations:#?}"
    );
}

#[test]
fn wordmark_allows_multiline_commented_header_and_blocks_sibling_brand() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
    let commented_wordmark = replace_component_header(
        &real_controls,
        "Wordmark",
        "export/* branding */component\n    Wordmark\n    inherits HorizontalLayout\n{",
    );
    assert_ne!(
        commented_wordmark, real_controls,
        "Wordmark header mutation must take effect"
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), commented_wordmark.clone())]).is_empty(),
        "commented multiline Wordmark header must pass"
    );

    let with_sibling = format!(
        "{commented_wordmark}\nexport component Sibling inherits Rectangle {{ background: Tokens.brand; }}\n"
    );
    let violations = check_sources(&[(CONTROLS_FILE.to_owned(), with_sibling)]);
    assert!(
        violations.iter().any(|v| v.contains("brand-wordmark-only")),
        "sibling component using Tokens.brand must fail, got: {violations:#?}"
    );
}

#[test]
fn deeply_nested_string_interpolation_detects_brand_violation() {
    let mut nested = String::from("Tokens.brand == Tokens.surface ? \"a\" : \"b\"");
    for _ in 0..12 {
        nested = format!("\"\\{{{nested}}}\"");
    }
    let src = format!(
        "import {{ Tokens }} from \"tokens.slint\";\nexport component Deep inherits Text {{ text: {nested}; }}"
    );
    let violations = check_sources(&[("crates/studio-app/ui/deep.slint".to_owned(), src)]);
    assert!(
        violations.iter().any(|v| v.contains("brand-wordmark-only")),
        "nested interpolation must detect Tokens.brand, got: {violations:#?}"
    );
}

#[test]
fn failing_fixtures_catch_raw_chrome_colors_brand_and_typography() {
    let cases = [
        (
            "crates/studio-app/ui/bad-hex.slint",
            "export component Bad inherits Rectangle { background: #ff0055; }",
            "chrome-color-literal",
        ),
        (
            "crates/studio-app/ui/bad-transparent-hex.slint",
            "export component Bad inherits Rectangle { background: #00000000; }",
            "chrome-color-literal",
        ),
        (
            "crates/studio-app/ui/bad-named.slint",
            "export component Bad inherits Rectangle { background: red; }",
            "chrome-color-literal",
        ),
        (
            "crates/studio-app/ui/bad-css-named.slint",
            "export component Bad inherits Rectangle { background: aquamarine; }",
            "chrome-color-literal",
        ),
        (
            "crates/studio-app/ui/bad-rgb.slint",
            "export component Bad inherits Rectangle { background: rgba(0, 0, 0, 0); }",
            "chrome-color-literal",
        ),
        (
            "crates/studio-app/ui/bad-repeater-color.slint",
            "export component Bad inherits Rectangle { for aquamarine in [Colors.yellow]: Rectangle { background: aquamarine; } }",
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
            "import { Tokens } from \"tokens.slint\";\nexport component Bad inherits Rectangle { background: Tokens.brand; }",
            "brand-wordmark-only",
        ),
        (
            "crates/studio-app/ui/bad-aliased-brand.slint",
            "import { Tokens as Theme } from \"tokens.slint\";\nexport component Bad inherits Rectangle { background: Theme . brand; }",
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
            "import { Tokens } from \"tokens.slint\";\nexport component Bad inherits Text { font-size: root.width < 400px ? 14px : Tokens.type-body * 1rem; }",
            "typography-token",
        ),
        (
            "crates/studio-app/ui/bad-font-weight.slint",
            "export component Bad inherits Text { font-weight: 700; }",
            "typography-token",
        ),
        (
            "crates/studio-app/ui/bad-second-paren-font-weight.slint",
            "import { Tokens } from \"tokens.slint\";\nexport component Bad inherits Text { in property <bool> compact; font-weight: (0) + (root.compact ? 700 : Tokens.weight-bold); }",
            "typography-token",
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
fn failing_import_fixtures_catch_compact_commented_reexported_and_post_interpolation_std_widgets() {
    let cases = [
        (
            "crates/studio-app/ui/bad-widget.slint",
            "import { Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { Button {} }",
        ),
        (
            "crates/studio-app/ui/bad-compact-import.slint",
            "import{ Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { Button {} }",
        ),
        (
            "crates/studio-app/ui/bad-comment-import.slint",
            "import/* std */{ Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { Button {} }",
        ),
        (
            "crates/studio-app/ui/bad-reexport-import.slint",
            "export { Button } from \"std-widgets.slint\";",
        ),
        (
            "crates/studio-app/ui/bad-import-after-nested-interp-brace.slint",
            "import { Button } from \"std-widgets.slint\";\ncomponent Help inherits Text { text: \"\\{\"{\"}\"; }\nexport component Bad inherits Rectangle { Help {} Button {} }",
        ),
        (
            "crates/studio-app/ui/bad-multiline-widget.slint",
            "import {\n    ScrollView,\n    Button,\n} from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { ScrollView {} Button {} }",
        ),
    ];

    for (file, src) in cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("raw-std-widget-import")
                && v.contains("Recommended fix:")),
            "fixture {file} should fail raw-std-widget-import with file + fix, got: {violations:#?}"
        );
    }
}

#[test]
fn cross_file_reexported_and_aliased_property_types_resolve_by_defining_module() {
    let mod_a = (
        "crates/studio-app/ui/a.slint".to_owned(),
        "export component Chip inherits Rectangle { in property <brush> tint; background: root.tint; }"
            .to_owned(),
    );
    let bridge = (
        "crates/studio-app/ui/bridge.slint".to_owned(),
        "export { Chip } from \"./a.slint\";".to_owned(),
    );
    let mod_z = (
        "crates/studio-app/ui/z.slint".to_owned(),
        "export component Chip inherits Text { in property <string> tint; text: root.tint; }"
            .to_owned(),
    );
    let consumer_a = (
        "crates/studio-app/ui/consumer-a.slint".to_owned(),
        "import { Chip as BrushChip } from \"./bridge.slint\";\nexport component ConsumerA inherits Rectangle { BrushChip { tint: yellow; } }"
            .to_owned(),
    );
    let consumer_z = (
        "crates/studio-app/ui/consumer-z.slint".to_owned(),
        "import { Chip } from \"z.slint\";\nexport component ConsumerZ inherits Rectangle { in property <string> label: \"ok\"; Chip { tint: root.label; } }"
            .to_owned(),
    );

    for ordered in [
        vec![
            mod_a.clone(),
            bridge.clone(),
            mod_z.clone(),
            consumer_a.clone(),
            consumer_z.clone(),
        ],
        vec![mod_z, mod_a, bridge, consumer_a, consumer_z],
    ] {
        let violations = check_sources(&ordered);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("consumer-a.slint") && v.contains("chrome-color-literal")),
            "re-exported BrushChip with tint: yellow must fail regardless of scan order, got: {violations:#?}"
        );
        assert!(
            !violations.iter().any(|v| v.contains("consumer-z.slint")),
            "string Chip imported from z.slint must not fail chrome-color-literal, got: {violations:#?}"
        );
    }
}

#[test]
fn failing_icon_button_fixtures_catch_missing_blank_aliased_and_nested_labels() {
    let header = "import { IconButton } from \"controls.slint\";\n";
    let cases = [
        (
            "crates/studio-app/ui/bad-icon.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-aliased-icon.slint",
            "import { IconButton as SmallBtn } from \"controls.slint\";\nexport component Bad inherits Rectangle { SmallBtn { icon: \"M 0 0\"; } }".to_owned(),
        ),
        (
            "crates/studio-app/ui/bad-empty-icon-label.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: \"\"; icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-paren-empty-icon-label.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: (\"\"); icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-escaped-ws-icon-label.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: \"\\n\\u{{0009}}\"; icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-unicode-ws-icon-label.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: \"\u{00A0}\"; icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-whitespace-block-icon-label.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: {{ \"   \" }} icon: \"M 0 0\"; }} }}"),
        ),
        (
            "crates/studio-app/ui/bad-second-icon-same-line.slint",
            format!("{header}export component Bad inherits Rectangle {{ IconButton {{ label: \"Ok\"; icon: \"M 0 0\"; }} IconButton {{ icon: \"M 1 1\"; }} }}"),
        ),
    ];

    for (file, src) in cases {
        let violations = check_sources(&[(file.to_owned(), src)]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("accessible-control-semantics")
                && v.contains("Recommended fix:")),
            "fixture {file} should fail accessible-control-semantics, got: {violations:#?}"
        );
    }
}

fn find_component_cst(src: &str, component: &str) -> i_slint_compiler::parser::SyntaxNode {
    let mut diag = BuildDiagnostics::default();
    let root_node = i_slint_compiler::parser::parse(src.to_owned(), None, &mut diag);
    for node in root_node.descendants() {
        if node.kind() != SyntaxKind::Component {
            continue;
        }
        let comp = i_slint_compiler::parser::syntax_nodes::Component::from(node.clone());
        if i_slint_compiler::parser::identifier_text(&comp.DeclaredIdentifier()).as_deref()
            == Some(component)
        {
            return node;
        }
    }
    unreachable!("component missing: {component}")
}

fn splice_range(src: &str, start: usize, end: usize, replacement: &str, label: &str) -> String {
    let mut out = String::with_capacity(src.len() + replacement.len());
    out.push_str(&src[..start]);
    out.push_str(replacement);
    out.push_str(&src[end..]);
    assert_ne!(out, src, "CST mutation ({label}) must modify source");
    out
}

/// Replaces the declaration header up to and including the opening `{` of
/// `component` structurally via CST spans.
fn replace_component_header(src: &str, component: &str, replacement: &str) -> String {
    let comp_node = find_component_cst(src, component);
    let start_node = comp_node
        .parent()
        .filter(|p| p.kind() == SyntaxKind::ExportsList)
        .unwrap_or_else(|| comp_node.clone());
    let comp = i_slint_compiler::parser::syntax_nodes::Component::from(comp_node);
    let lbrace = comp
        .Element()
        .children_with_tokens()
        .find(|t| t.kind() == SyntaxKind::LBrace)
        .unwrap_or_else(|| unreachable!("missing opening brace on {component}"));
    splice_range(
        src,
        usize::from(start_node.text_range().start()),
        usize::from(lbrace.text_range().end()),
        replacement,
        component,
    )
}

/// Replaces the `nth` (0-based) `Binding` or `TwoWayBinding` matching `prop`
/// (normalized identifier) inside `component` structurally via CST.
fn replace_binding_in_component(
    src: &str,
    component: &str,
    prop: &str,
    nth: usize,
    replacement: &str,
) -> String {
    let target = i_slint_compiler::parser::normalize_identifier(prop);
    let comp_node = find_component_cst(src, component);
    let mut seen = 0_usize;
    for node in comp_node.descendants() {
        if !matches!(node.kind(), SyntaxKind::Binding | SyntaxKind::TwoWayBinding) {
            continue;
        }
        let Some(ident) = node
            .children_with_tokens()
            .filter_map(i_slint_compiler::parser::NodeOrToken::into_token)
            .find(|t| t.kind() == SyntaxKind::Identifier)
        else {
            continue;
        };
        if i_slint_compiler::parser::normalize_identifier(ident.text()) == target {
            if seen == nth {
                let r = node.text_range();
                return splice_range(
                    src,
                    usize::from(r.start()),
                    usize::from(r.end()),
                    replacement,
                    prop,
                );
            }
            seen += 1;
        }
    }
    unreachable!("binding #{nth} `{prop}` missing in {component}")
}

/// Inserts `snippet` right after the opening `{` of the root element (when
/// `element_type` is `None`) or the first child `SubElement` whose qualified
/// type name matches `Some(name)`.
fn insert_into_element_in_component(
    src: &str,
    component: &str,
    element_type: Option<&str>,
    snippet: &str,
) -> String {
    let comp_node = find_component_cst(src, component);
    let elem_node: i_slint_compiler::parser::SyntaxNode = match element_type {
        None => i_slint_compiler::parser::syntax_nodes::Component::from(comp_node)
            .Element()
            .into(),
        Some(target_ty) => comp_node
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::SubElement)
            .map(i_slint_compiler::parser::syntax_nodes::SubElement::from)
            .find(|sub| {
                sub.Element()
                    .QualifiedName()
                    .is_some_and(|qn| qn.text().to_string().trim() == target_ty)
            })
            .unwrap_or_else(|| unreachable!("child {target_ty} missing in {component}"))
            .Element()
            .into(),
    };
    let lbrace = elem_node
        .children_with_tokens()
        .find(|t| t.kind() == SyntaxKind::LBrace)
        .unwrap_or_else(|| unreachable!("missing opening brace in {component}"));
    let pos = usize::from(lbrace.text_range().end());
    splice_range(src, pos, pos, snippet, component)
}

/// Inserts `prefix` immediately before the first child `SubElement` matching
/// `element_type` inside `component`.
fn prefix_subelement_in_component(
    src: &str,
    component: &str,
    element_type: &str,
    prefix: &str,
) -> String {
    let comp_node = find_component_cst(src, component);
    let sub = comp_node
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::SubElement)
        .find(|n| {
            i_slint_compiler::parser::syntax_nodes::SubElement::from(n.clone())
                .Element()
                .QualifiedName()
                .is_some_and(|qn| qn.text().to_string().trim() == element_type)
        })
        .unwrap_or_else(|| unreachable!("child {element_type} missing in {component}"));
    let pos = usize::from(sub.text_range().start());
    splice_range(src, pos, pos, prefix, element_type)
}

/// Inserts `snippet` immediately before the first `ConditionalElement` (`if ...:`)
/// inside `component`.
fn insert_before_first_conditional_in_component(
    src: &str,
    component: &str,
    snippet: &str,
) -> String {
    let comp_node = find_component_cst(src, component);
    let cond = comp_node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ConditionalElement)
        .unwrap_or_else(|| unreachable!("conditional element missing in {component}"));
    let pos = usize::from(cond.text_range().start());
    splice_range(src, pos, pos, snippet, component)
}

/// Replaces the `for ...:` header of the first `RepeatedElement` inside
/// `component` up to (not including) its `SubElement`.
fn replace_first_repeater_header_in_component(
    src: &str,
    component: &str,
    new_header: &str,
) -> String {
    let comp_node = find_component_cst(src, component);
    let rep_node = comp_node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::RepeatedElement)
        .unwrap_or_else(|| unreachable!("repeater missing in {component}"));
    let rep = i_slint_compiler::parser::syntax_nodes::RepeatedElement::from(rep_node.clone());
    let start = usize::from(rep_node.text_range().start());
    let end = usize::from(rep.SubElement().text_range().start());
    splice_range(src, start, end, new_header, component)
}

/// Removes the first child `Rectangle { ... }` element inside `component` using
/// Slint's CST so tests do not hardcode exact indicator dimensions or colors.
fn remove_first_child_rectangle(src: &str, component: &str) -> String {
    let comp_node = find_component_cst(src, component);
    for node in comp_node.descendants() {
        if node.kind() != SyntaxKind::SubElement {
            continue;
        }
        let sub = i_slint_compiler::parser::syntax_nodes::SubElement::from(node.clone());
        let is_rect = sub
            .Element()
            .QualifiedName()
            .is_some_and(|qn| qn.text().to_string().trim() == "Rectangle");
        if is_rect {
            let r = node.text_range();
            return splice_range(
                src,
                usize::from(r.start()),
                usize::from(r.end()),
                "",
                component,
            );
        }
    }
    unreachable!("child Rectangle missing in {component}")
}

#[test]
fn controls_root_semantics_reject_missing_roles_blank_labels_and_state_value_regressions() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    // Comment braces before accessible-role must never confuse CST-based mutation or guard.
    let commented_icon = replace_binding_in_component(
        &real_controls,
        "IconButton",
        "accessible-role",
        0,
        "// }\n    /* { } */\n    accessible-role: button;",
    );
    let missing_role =
        replace_binding_in_component(&commented_icon, "IconButton", "accessible-role", 0, "");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), missing_role)])
            .iter()
            .any(|v| v.contains("`IconButton` root must declare non-`none`")),
        "removing IconButton root accessible-role must fail"
    );

    let braced_none_role = replace_binding_in_component(
        &real_controls,
        "ActionButton",
        "accessible-role",
        0,
        "accessible-role: { none };",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), braced_none_role)])
            .iter()
            .any(|v| v.contains("`ActionButton` root must declare non-`none`")),
        "code-block accessible-role: {{ none }} must fail"
    );
    let braced_checkable = replace_binding_in_component(
        &real_controls,
        "CheckField",
        "accessible-checkable",
        0,
        "accessible-checkable: { true };",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), braced_checkable)]).is_empty(),
        "root code-block accessible-checkable: {{ true }} on CheckField must pass"
    );

    let blank_label = replace_binding_in_component(
        &real_controls,
        "WorkspaceSwitch",
        "accessible-label",
        0,
        "accessible-label: \"\";",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), blank_label)])
            .iter()
            .any(|v| v.contains("`WorkspaceSwitch` root must declare")),
        "blank accessible-label on WorkspaceSwitch must fail"
    );

    let missing_checked =
        replace_binding_in_component(&real_controls, "CheckField", "accessible-checked", 0, "");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), missing_checked)])
            .iter()
            .any(|v| v.contains(
                "`CheckField` root is missing state/value binding `accessible-checked:`"
            )),
        "removing CheckField accessible-checked must fail"
    );

    let missing_value =
        replace_binding_in_component(&real_controls, "TextField", "accessible-value", 0, "");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), missing_value)])
            .iter()
            .any(|v| v
                .contains("`TextField` root is missing state/value binding `accessible-value:`")),
        "removing TextField accessible-value must fail"
    );
}

#[test]
fn status_badge_inline_notice_and_dialog_card_require_visible_inner_semantics() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    let spaced_badge_text = replace_binding_in_component(
        &real_controls,
        "StatusBadge",
        "text",
        0,
        "text: root . text;",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), spaced_badge_text)]).is_empty(),
        "StatusBadge with `text: root . text;` must pass"
    );

    let removed_indicator = remove_first_child_rectangle(&real_controls, "StatusBadge");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), removed_indicator)])
            .iter()
            .any(|v| v.contains("`StatusBadge` must render an unhidden indicator")),
        "StatusBadge with structurally removed dot indicator must fail"
    );

    let badge_mutations = [
        (
            "empty visible Text",
            replace_binding_in_component(&real_controls, "StatusBadge", "text", 0, "text: \"\";"),
        ),
        (
            "visible: false Text",
            insert_into_element_in_component(
                &real_controls,
                "StatusBadge",
                Some("Text"),
                "\n            visible: false;",
            ),
        ),
        (
            "condition-only root.text",
            replace_binding_in_component(
                &real_controls,
                "StatusBadge",
                "text",
                0,
                "text: root.text == \"\" ? \"\" : \"●\";",
            ),
        ),
        (
            "dead false ? root.text : \"\"",
            replace_binding_in_component(
                &real_controls,
                "StatusBadge",
                "text",
                0,
                "text: false ? root.text : \"\";",
            ),
        ),
        (
            "if false indicator",
            prefix_subelement_in_component(
                &real_controls,
                "StatusBadge",
                "Rectangle",
                "if false: ",
            ),
        ),
        (
            "opacity: 0 indicator",
            insert_into_element_in_component(
                &real_controls,
                "StatusBadge",
                Some("Rectangle"),
                "\n            opacity: 0;",
            ),
        ),
    ];
    for (desc, mutated) in badge_mutations {
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), mutated)])
                .iter()
                .any(|v| v.contains("`StatusBadge` must render an unhidden indicator")),
            "StatusBadge mutation ({desc}) must fail"
        );
    }
}

#[test]
fn inline_notice_and_dialog_card_require_contained_inner_semantics() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    let empty_notice_text =
        replace_binding_in_component(&real_controls, "InlineNotice", "text", 0, "text: \"\";");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), empty_notice_text)])
            .iter()
            .any(|v| v.contains("`InlineNotice` must pair")),
        "InlineNotice with blank Text must fail"
    );

    // Moving accessible-live-region: polite off the message Text onto an empty sibling must fail.
    let sibling_live_only = insert_into_element_in_component(
        &replace_binding_in_component(
            &real_controls,
            "InlineNotice",
            "accessible-live-region",
            0,
            "",
        ),
        "InlineNotice",
        None,
        "\n    Rectangle { accessible-live-region: polite; }",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), sibling_live_only)])
            .iter()
            .any(|v| v.contains("`InlineNotice` must pair")),
        "InlineNotice with polite live region only on an unrelated sibling must fail"
    );

    // Placing accessible-live-region: polite on an unhidden ancestor containing the message passes.
    let ancestor_live_notice = insert_into_element_in_component(
        &replace_binding_in_component(
            &real_controls,
            "InlineNotice",
            "accessible-live-region",
            0,
            "",
        ),
        "InlineNotice",
        None,
        "\n    accessible-live-region: polite;",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), ancestor_live_notice)]).is_empty(),
        "InlineNotice with polite live region on ancestor containing message Text must pass"
    );

    let wrapper_only_dialog = insert_into_element_in_component(
        &replace_binding_in_component(
            &replace_binding_in_component(&real_controls, "DialogCard", "accessible-role", 0, ""),
            "DialogCard",
            "accessible-label",
            0,
            "",
        ),
        "DialogCard",
        None,
        "\n    accessible-role: groupbox;\n    accessible-label: root.title;",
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

    let index_only_segmented = replace_binding_in_component(
        &replace_binding_in_component(
            &replace_first_repeater_header_in_component(
                &real_controls,
                "Segmented",
                "for _[i] in root.options: ",
            ),
            "Segmented",
            "accessible-label",
            1,
            "accessible-label: root.options[i];",
        ),
        "Segmented",
        "text",
        0,
        "text: root.options[i];",
    );
    let violations = check_sources(&[(CONTROLS_FILE.to_owned(), index_only_segmented)]);
    assert!(
        violations.is_empty(),
        "Segmented using `for _[i] in root.options:` must pass, got: {violations:#?}"
    );

    // Purely decorative nested repeater inside a complete radio item passes.
    let decorated_segmented = insert_before_first_conditional_in_component(
        &real_controls,
        "Segmented",
        "for tick in [0, 1]: Rectangle { width: 2px; height: 2px; background: Tokens.border; }\n                ",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), decorated_segmented)]).is_empty(),
        "repeated decorative Rectangle inside a complete Segmented radio item must pass"
    );

    // Interactive nested repeater whose accessible-role was removed must still fail.
    let nested_interactive_missing_role = insert_before_first_conditional_in_component(
        &real_controls,
        "Segmented",
        "for sub[j] in root.options: Rectangle { accessible-label: sub; accessible-checked: j == root.selected; TouchArea { clicked => { root.chosen(j); } } }\n                ",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), nested_interactive_missing_role)])
            .iter()
            .any(|v| v.contains("every `Segmented` repeated item template must declare")),
        "nested interactive repeater missing accessible-role must fail"
    );

    let split_segmented = insert_into_element_in_component(
        &replace_binding_in_component(&real_controls, "Segmented", "accessible-label", 1, ""),
        "Segmented",
        Some("Text"),
        "\n                    accessible-label: option;",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), split_segmented)])
            .iter()
            .any(|v| v.contains("every `Segmented` repeated item template must declare")),
        "Segmented label on child Text instead of radio-button item must fail"
    );

    let second_unlabeled_repeater = insert_into_element_in_component(
        &real_controls,
        "Segmented",
        Some("HorizontalLayout"),
        "\n            for extra in root.options: Rectangle { accessible-role: radio-button; }",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), second_unlabeled_repeater)])
            .iter()
            .any(|v| v.contains("every `Segmented` repeated item template must declare")),
        "adding an unlabeled second repeater in Segmented must fail"
    );
}

#[test]
fn stage_scrubber_semantics_hold_across_enum_and_snake_case_variants() {
    let real_stage = fs::read_to_string(root().join(STAGE_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read stage.slint: {e}"));
    let alt_scrubber = replace_binding_in_component(
        &replace_binding_in_component(
            &real_stage,
            "Scrubber",
            "accessible-role",
            0,
            "accessible-role: AccessibleRole.slider;",
        ),
        "Scrubber",
        "accessible-value-step",
        0,
        "accessible_value_step: root.step;",
    );
    assert!(
        check_sources(&[(STAGE_FILE.to_owned(), alt_scrubber)]).is_empty(),
        "Scrubber with AccessibleRole.slider and accessible_value_step must pass"
    );

    let missing_scrubber_val =
        replace_binding_in_component(&real_stage, "Scrubber", "accessible-value", 0, "");
    assert!(
        check_sources(&[(STAGE_FILE.to_owned(), missing_scrubber_val)])
            .iter()
            .any(|v| v
                .contains("`Scrubber` root is missing state/value binding `accessible-value:`")),
        "removing Scrubber accessible-value must fail"
    );
}

#[test]
fn animations_and_two_way_aliases_are_checked() {
    let anim_color = r#"
        import { Tokens } from "tokens.slint";
        export component BadAnim inherits Rectangle {
            in property <bool> active: false;
            background: Tokens.surface;
            animate background { duration: root.background == #ff0000 ? 100ms : 200ms; }
            states [
                on when root.active: {
                    background: Tokens.raised;
                    in { animate background { duration: root.background == #00ff00 ? 50ms : 80ms; } }
                }
            ]
        }
    "#;
    let anim_violations = check_sources(&[(
        "crates/studio-app/ui/bad-anim.slint".to_owned(),
        anim_color.to_owned(),
    )]);
    assert!(
        anim_violations
            .iter()
            .filter(|v| v.contains("chrome-color-literal"))
            .count()
            >= 2,
        "static and transition animation expressions must scan raw colors, got: {anim_violations:#?}"
    );

    let good_anim = r#"
        import { Tokens } from "tokens.slint";
        export component GoodAnim inherits Rectangle {
            background: Tokens.surface;
            animate background { duration: Tokens.motion-short; }
        }
    "#;
    let good_anim_violations = check_sources(&[(
        "crates/studio-app/ui/good-anim.slint".to_owned(),
        good_anim.to_owned(),
    )]);
    assert!(
        good_anim_violations.is_empty(),
        "token-based animation duration must pass, got: {good_anim_violations:#?}"
    );

    let two_way_brand = r#"
        import { Tokens } from "tokens.slint";
        export component BadAlias inherits Rectangle {
            property <brush> tint <=> Tokens.brand;
            background: root.tint;
        }
    "#;
    let alias_violations = check_sources(&[(
        "crates/studio-app/ui/bad-alias.slint".to_owned(),
        two_way_brand.to_owned(),
    )]);
    assert!(
        alias_violations
            .iter()
            .any(|v| v.contains("brand-wordmark-only")),
        "two-way alias to Tokens.brand outside Wordmark must fail, got: {alias_violations:#?}"
    );
}

#[test]
fn early_returns_local_arrays_and_chained_locals_in_typography_are_checked() {
    let early_return_bad = r#"
        import { Tokens } from "tokens.slint";
        export component EarlyBad inherits Text {
            in property <bool> compact: false;
            font-weight: { if root.compact { return 700; } Tokens.weight-bold };
        }
    "#;
    assert!(
        check_sources(&[(
            "crates/studio-app/ui/early-bad.slint".to_owned(),
            early_return_bad.to_owned(),
        )])
        .iter()
        .any(|v| v.contains("typography-token")),
        "early return of raw 700 in font-weight block must fail"
    );

    let local_array_and_early_good = r#"
        import { Tokens } from "tokens.slint";
        export component LocalArrayGood inherits Text {
            in property <bool> compact: false;
            font-weight: {
                let weights = [Tokens.weight-regular, Tokens.weight-bold];
                if root.compact { return weights[0]; }
                weights[1]
            };
        }
    "#;
    let good_violations = check_sources(&[(
        "crates/studio-app/ui/local-array-good.slint".to_owned(),
        local_array_and_early_good.to_owned(),
    )]);
    assert!(
        good_violations.is_empty(),
        "local tokenized array with tokenized early return must pass, got: {good_violations:#?}"
    );

    let local_array_bad = r#"
        import { Tokens } from "tokens.slint";
        export component LocalArrayBad inherits Text {
            font-weight: { let weights = [Tokens.weight-regular, 700]; weights[0] };
        }
    "#;
    assert!(
        check_sources(&[(
            "crates/studio-app/ui/local-array-bad.slint".to_owned(),
            local_array_bad.to_owned(),
        )])
        .iter()
        .any(|v| v.contains("typography-token")),
        "local array containing raw 700 must fail"
    );

    // 40 chained locals must evaluate in linear time without exponential blowup.
    let mut chain = String::from("let a0 = Tokens.weight-regular;\n");
    for i in 1..=40 {
        let _ = writeln!(chain, "let a{i} = (a{} + a{}) / 2;", i - 1, i - 1);
    }
    let chained_src = format!(
        "import {{ Tokens }} from \"tokens.slint\";\nexport component Chained inherits Text {{ font-weight: {{ {chain} a40 }}; }}"
    );
    let chained_violations = check_sources(&[(
        "crates/studio-app/ui/chained-locals.slint".to_owned(),
        chained_src,
    )]);
    assert!(
        chained_violations.is_empty(),
        "40 chained tokenized locals must pass in linear time, got: {chained_violations:#?}"
    );
}
