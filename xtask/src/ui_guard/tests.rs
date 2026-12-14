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

/// Replaces the entire exported component declaration in `src` with
/// `replacement` using Slint's CST spans, without asserting that the text
/// changed (suitable for controlled fixtures replacing production components).
fn replace_component_in_source(src: &str, component: &str, replacement: &str) -> String {
    let comp_node = find_component_cst(src, component);
    let full_node = comp_node
        .parent()
        .filter(|p| p.kind() == SyntaxKind::ExportsList)
        .unwrap_or(comp_node);
    let r = full_node.text_range();
    let mut out = String::with_capacity(src.len() + replacement.len());
    out.push_str(&src[..usize::from(r.start())]);
    out.push_str(replacement);
    out.push_str(&src[usize::from(r.end())..]);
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

    // Use a controlled StatusBadge fixture that includes a leading decorative spacer
    // Rectangle before the actual status indicator so mutations always target the indicator.
    let badge_fixture = |indicator: &str, text_block: &str| {
        replace_component_in_source(
            &real_controls,
            "StatusBadge",
            &format!(
                r"export component StatusBadge inherits Rectangle {{
    in property <string> text;
    in property <Tone> tone: Tone.neutral;
    in property <bool> compact: false;
    accessible-role: AccessibleRole.text;
    accessible-label: root.text;
    HorizontalLayout {{
        Rectangle {{ width: 1px; background: transparent; }}
        {indicator}
        {text_block}
    }}
}}"
            ),
        )
    };
    let good_indicator =
        "dot := Rectangle { width: 6px; height: 6px; background: Tokens.success; }";
    let good_text = "Text { text: root.text; color: Tokens.text; font-size: Tokens.type-caption * 1rem; font-weight: Tokens.weight-regular; }";
    let good_badge = check_sources(&[(
        CONTROLS_FILE.to_owned(),
        badge_fixture(good_indicator, good_text),
    )]);
    assert!(
        good_badge.is_empty(),
        "controlled StatusBadge with leading spacer and indicator must pass, got: {good_badge:#?}"
    );

    let badge_mutations = [
        ("removed indicator", badge_fixture("", good_text)),
        (
            "if false indicator",
            badge_fixture(&format!("if false: {good_indicator}"), good_text),
        ),
        (
            "opacity: 0 indicator",
            badge_fixture(
                "dot := Rectangle { width: 6px; height: 6px; background: Tokens.success; opacity: 0; }",
                good_text,
            ),
        ),
        (
            "empty visible Text",
            badge_fixture(
                good_indicator,
                "Text { text: \"\"; color: Tokens.text; font-size: Tokens.type-caption * 1rem; }",
            ),
        ),
        (
            "visible: false Text",
            badge_fixture(
                good_indicator,
                "Text { visible: false; text: root.text; color: Tokens.text; font-size: Tokens.type-caption * 1rem; }",
            ),
        ),
        (
            "condition-only root.text",
            badge_fixture(
                good_indicator,
                "Text { text: root.text == \"\" ? \"\" : \"●\"; color: Tokens.text; font-size: Tokens.type-caption * 1rem; }",
            ),
        ),
        (
            "dead false ? root.text : \"\"",
            badge_fixture(
                good_indicator,
                "Text { text: false ? root.text : \"\"; color: Tokens.text; font-size: Tokens.type-caption * 1rem; }",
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

    let notice_no_text_live = replace_binding_in_component(
        &real_controls,
        "InlineNotice",
        "accessible-live-region",
        0,
        "",
    );

    // Moving accessible-live-region: polite off the message Text onto an empty sibling,
    // a role-less Rectangle ancestor, or an accessible-role: none ancestor must all fail.
    for (desc, elem_target, snippet) in [
        (
            "empty sibling",
            Some("HorizontalLayout"),
            "\n        Rectangle { accessible-role: AccessibleRole.text; accessible-label: root.text; accessible-live-region: polite; }",
        ),
        (
            "role-less ancestor",
            Some("HorizontalLayout"),
            "\n        accessible-live-region: polite;",
        ),
        (
            "accessible-role: none ancestor",
            Some("HorizontalLayout"),
            "\n        accessible-role: none;\n        accessible-label: root.text;\n        accessible-live-region: polite;",
        ),
    ] {
        let mutated = insert_into_element_in_component(
            &notice_no_text_live,
            "InlineNotice",
            elem_target,
            snippet,
        );
        let violations = check_sources(&[(CONTROLS_FILE.to_owned(), mutated)]);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("`InlineNotice` must pair")),
            "InlineNotice mutation ({desc}) must fail, got: {violations:#?}"
        );
    }

    // Placing accessible-role + accessible-label: root.text + accessible-live-region: polite
    // on an unhidden ancestor containing the visible message Text passes full compilation & guard.
    let ancestor_live_notice = insert_into_element_in_component(
        &notice_no_text_live,
        "InlineNotice",
        Some("HorizontalLayout"),
        "\n        accessible-role: AccessibleRole.text;\n        accessible-label: root.text;\n        accessible-live-region: polite;",
    );
    let ancestor_violations = check_sources(&[(CONTROLS_FILE.to_owned(), ancestor_live_notice)]);
    assert!(
        ancestor_violations.is_empty(),
        "InlineNotice with exposed polite live-region ancestor must pass, got: {ancestor_violations:#?}"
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
    let alt_scrubber = r#"
        import { PressFocus } from "focus.slint";
        export component Scrubber inherits PressFocus {
            in property <string> label;
            in property <string> value-text;
            in property <int> value;
            in property <int> maximum;
            in property <int> step: 1;
            accessible-role: AccessibleRole.slider;
            accessible-label: root.label;
            accessible-enabled: root.enabled;
            accessible-value: root.value-text;
            accessible-value-minimum: 0;
            accessible-value-maximum: root.maximum;
            accessible_value_step: root.step;
        }
    "#;
    let alt_violations = check_sources(&[(STAGE_FILE.to_owned(), alt_scrubber.to_owned())]);
    assert!(
        alt_violations.is_empty(),
        "Scrubber with AccessibleRole.slider and accessible_value_step must pass, got: {alt_violations:#?}"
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

    let dead_short_circuit_return = r#"
        import { Tokens } from "tokens.slint";
        export component DeadReturnGood inherits Text {
            in property <bool> compact: false;
            font-weight: { if false && root.compact { return 700; } Tokens.weight-bold };
        }
    "#;
    let dead_violations = check_sources(&[(
        "crates/studio-app/ui/dead-return.slint".to_owned(),
        dead_short_circuit_return.to_owned(),
    )]);
    assert!(
        dead_violations.is_empty(),
        "unreachable early return under `false && root.compact` must pass, got: {dead_violations:#?}"
    );

    let local_array_and_early_good = r#"
        import { Tokens } from "tokens.slint";
        export component LocalArrayGood inherits Text {
            in property <bool> compact: false;
            font-weight: {
                let weights = [Tokens.weight-regular, Tokens.weight-bold];
                let idx = root.compact ? 0 : 1;
                if root.compact { return weights[idx]; }
                weights[idx]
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

    for (file, body) in [
        (
            "crates/studio-app/ui/local-array-bad.slint",
            "font-weight: { let weights = [Tokens.weight-regular, 700]; weights[0] };",
        ),
        (
            "crates/studio-app/ui/local-array-oob.slint",
            "font-weight: { let weights = [Tokens.weight-regular, Tokens.weight-bold]; weights[2] };",
        ),
        (
            "crates/studio-app/ui/local-array-block-oob.slint",
            "in property <bool> compact: false; font-weight: { let weights = [Tokens.weight-regular, Tokens.weight-bold]; let idx = root.compact ? 2 : 0; weights[idx] };",
        ),
    ] {
        let src = format!(
            "import {{ Tokens }} from \"tokens.slint\";\nexport component BadArr inherits Text {{ {body} }}"
        );
        let violations = check_sources(&[(file.to_owned(), src)]);
        assert!(
            violations.iter().any(|v| v.contains("typography-token")),
            "fixture {file} must fail typography-token, got: {violations:#?}"
        );
    }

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

#[test]
fn raw_combobox_spinbox_and_textedit_are_blocked() {
    for widget in ["ComboBox", "SpinBox", "TextEdit"] {
        let src = format!(
            "import {{ {widget} }} from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {{ {widget} {{}} }}\n"
        );
        let violations =
            check_sources(&[(format!("crates/studio-app/ui/bad-{widget}.slint"), src)]);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("raw-std-widget-import") && v.contains(widget)),
            "raw std-widgets::{widget} must be rejected by ui_guard, got: {violations:#?}"
        );
    }
}

#[test]
fn motion_token_guards_reject_unguarded_and_missing_durations() {
    let bad_cases = [
        (
            "crates/studio-app/ui/bad-motion-hardcoded.slint",
            r#"
                import { Tokens } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity { duration: 120ms; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-transition.slint",
            r#"
                import { Tokens } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    background: Tokens.surface;
                    states [
                        on when root.active: {
                            background: Tokens.raised;
                            in { animate background { duration: 200ms; } }
                        }
                    ]
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-missing-duration.slint",
            r"
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity { easing: ease-out; }
                }
            ",
        ),
        (
            "crates/studio-app/ui/bad-motion-partial-conditional.slint",
            r#"
                import { Tokens } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> fast: false;
                    opacity: root.fast ? 1.0 : 0.5;
                    animate opacity { duration: root.fast ? 120ms : Tokens.motion-short; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-codeblock-zero.slint",
            r"
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity { duration: { if root.active { return 120ms; } 0ms } }
                }
            ",
        ),
    ];

    for (file, src) in bad_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("motion-token")
                && v.contains("Recommended fix:")),
            "fixture {file} should fail motion-token with file + fix, got: {violations:#?}"
        );
    }
}

#[test]
fn motion_token_guards_reject_unlinked_freeze_motion_bindings() {
    let bad_cases = [
        (
            "crates/studio-app/ui/bad-motion-unlinked-freeze-prop.slint",
            r"
                export component Bad inherits Rectangle {
                    in property <bool> freeze-motion: false;
                    in property <bool> active: false;
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity { duration: root.freeze-motion ? 0ms : 120ms; }
                }
            ",
        ),
        (
            "crates/studio-app/ui/bad-motion-callsite-freeze-false.slint",
            r#"
                import { Bar } from "controls.slint";
                export component Bad inherits Rectangle {
                    Bar { known: false; freeze-motion: false; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-callsite-unlinked-root.slint",
            r#"
                import { Bar } from "controls.slint";
                export component Bad inherits Rectangle {
                    in property <bool> freeze-motion: false;
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
    ];

    for (file, src) in bad_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("motion-token")
                && v.contains("Recommended fix:")),
            "fixture {file} should fail motion-token with file + fix, got: {violations:#?}"
        );
    }

    let inherited_violations = check_sources(&[(
        "crates/studio-app/ui/bad-motion-inherited-bar-override.slint".to_owned(),
        r#"
            import { Bar } from "controls.slint";
            export component BadInheritedBar inherits Bar {
                known: false;
                freeze-motion: false;
            }
        "#
        .to_owned(),
    )]);
    assert!(
        inherited_violations.iter().any(|v| {
            v.contains("bad-motion-inherited-bar-override.slint")
                && v.contains("[motion-token]")
                && v.contains("`freeze-motion` property must default to")
                && v.contains("Recommended fix:")
        }),
        "inherited Bar freeze-motion override must fail root diagnostic, got: {inherited_violations:#?}"
    );
}

#[test]
fn motion_token_guards_reject_broken_sync_handlers_with_root_and_child_diagnostics() {
    let sync_bad_cases = [
        (
            "crates/studio-app/ui/bad-motion-sync-missing-init.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Window {
                    in property <bool> freeze-motion: false;
                    changed freeze-motion => { Motion.freeze = root.freeze-motion; }
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-sync-conditional-changed.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Window {
                    in property <bool> active: false;
                    in property <bool> freeze-motion: false;
                    changed freeze-motion => { if root.active { Motion.freeze = root.freeze-motion; } }
                    init => { Motion.freeze = root.freeze-motion; }
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-sync-early-return.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Window {
                    in property <bool> active: false;
                    in property <bool> freeze-motion: false;
                    changed freeze-motion => { if !root.active { return; } Motion.freeze = root.freeze-motion; }
                    init => { Motion.freeze = root.freeze-motion; }
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-sync-overwritten.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Window {
                    in property <bool> freeze-motion: false;
                    changed freeze-motion => { Motion.freeze = root.freeze-motion; Motion.freeze = true; }
                    init => { Motion.freeze = root.freeze-motion; }
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-sync-root-freeze-overwritten.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Window {
                    in-out property <bool> freeze-motion: false;
                    changed freeze-motion => { Motion.freeze = root.freeze-motion; root.freeze-motion = false; }
                    init => { Motion.freeze = root.freeze-motion; }
                    Bar { known: false; freeze-motion: root.freeze-motion; }
                }
            "#,
        ),
    ];

    for (file, src) in sync_bad_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        let has_root_diag = violations.iter().any(|v| {
            v.contains(file)
                && v.contains("[motion-token]")
                && v.contains("`freeze-motion` property must default to")
                && v.contains("Recommended fix:")
        });
        let has_child_diag = violations.iter().any(|v| {
            v.contains(file)
                && v.contains("[motion-token]")
                && v.contains("`freeze-motion:` binding must preserve")
                && v.contains("Recommended fix:")
        });
        assert!(
            has_root_diag && has_child_diag,
            "sync fixture {file} must emit BOTH root and child forwarding diagnostics, got: {violations:#?}"
        );
    }
}

#[test]
fn motion_token_guards_check_all_exits_in_freeze_blocks() {
    let bad_cases = [
        (
            "crates/studio-app/ui/bad-motion-early-return-root-freeze.slint",
            r#"
                import { Motion } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    in property <bool> freeze-motion: { if root.active { return false; } Motion.freeze };
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity { duration: root.freeze-motion ? 0ms : 120ms; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-early-return-child-freeze.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    Bar {
                        known: false;
                        freeze-motion: { if root.active { return false; } Motion.freeze };
                    }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-early-return-if-guard.slint",
            r#"
                import { Motion } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    if root.active ? true : !Motion.freeze: Rectangle {
                        x: 0px;
                        animate x { duration: 1100ms; }
                    }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/bad-motion-early-return-anim-cond.slint",
            r#"
                import { Motion } from "tokens.slint";
                export component Bad inherits Rectangle {
                    in property <bool> active: false;
                    opacity: root.active ? 1.0 : 0.5;
                    animate opacity {
                        duration: (root.active ? false : Motion.freeze) ? 0ms : 120ms;
                    }
                }
            "#,
        ),
    ];

    for (file, src) in bad_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("[motion-token]")
                && v.contains("Recommended fix:")),
            "early-return freeze bypass {file} must fail motion-token, got: {violations:#?}"
        );
    }

    let good_multi_exit = r#"
        import { Motion } from "tokens.slint";
        import { Bar } from "controls.slint";
        export component GoodMultiExit inherits Rectangle {
            in property <bool> active: false;
            in property <bool> extra: false;
            in property <bool> freeze-motion: {
                if root.active { return Motion.freeze; }
                Motion.freeze || root.extra
            };
            Bar {
                known: false;
                freeze-motion: {
                    if root.active { return Motion.freeze; }
                    Motion.freeze || root.extra
                };
            }
            if (root.active ? false : !Motion.freeze): Rectangle {
                x: 0px;
                animate x { duration: 1100ms; }
            }
            opacity: root.active ? 1.0 : 0.5;
            animate opacity {
                duration: { if root.active { return 0ms; } Motion.freeze ? 0ms : 120ms };
            }
        }
    "#;
    let good_violations = check_sources(&[(
        "crates/studio-app/ui/good-motion-multi-exit.slint".to_owned(),
        good_multi_exit.to_owned(),
    )]);
    assert!(
        good_violations.is_empty(),
        "valid multi-exit freeze blocks must pass, got: {good_violations:#?}"
    );
}

#[test]
fn motion_token_guards_allow_tokens_and_freeze_wrappers() {
    let good_cases = [
        (
            "crates/studio-app/ui/good-motion-tokens.slint",
            r#"
                import { Tokens } from "tokens.slint";
                export component GoodTokens inherits Rectangle {
                    in property <bool> fast: false;
                    opacity: root.fast ? 1.0 : 0.5;
                    x: root.fast ? 0px : 8px;
                    animate opacity { duration: Tokens.motion-short; }
                    animate x { duration: root.fast ? Tokens.motion-short : Tokens.motion-medium; }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/good-motion-freeze-wrapper.slint",
            r#"
                import { Motion, Tokens } from "tokens.slint";
                export component GoodFreezeWrapper inherits Rectangle {
                    in property <bool> progress-known: false;
                    in property <bool> freeze-motion: Motion.freeze;
                    if !root.progress-known && !Motion.freeze: Rectangle {
                        property <bool> started;
                        x: self.started ? 10px : 0px;
                        animate x { duration: 1100ms; easing: ease-in-out; }
                    }
                    if !root.progress-known && !root.freeze-motion: Rectangle {
                        property <bool> started;
                        x: self.started ? 10px : 0px;
                        animate x { duration: 1100ms; easing: ease-in-out; }
                    }
                    Rectangle {
                        in property <bool> active: false;
                        opacity: active ? 1.0 : 0.0;
                        animate opacity { duration: Motion.freeze ? 0ms : 200ms; }
                    }
                    Rectangle {
                        in property <bool> active: false;
                        opacity: active ? 1.0 : 0.0;
                        animate opacity { duration: { 0ms } }
                    }
                }
            "#,
        ),
        (
            "crates/studio-app/ui/good-motion-syncing-freeze-wrapper.slint",
            r#"
                import { Motion } from "tokens.slint";
                import { Bar } from "controls.slint";
                export component GoodSyncingWindow inherits Window {
                    in property <bool> freeze-motion: false;
                    changed freeze-motion => {
                        Motion.freeze = root.freeze-motion;
                    }
                    init => {
                        Motion.freeze = root.freeze-motion;
                    }
                    Bar {
                        known: false;
                        freeze-motion: root.freeze-motion;
                    }
                }
            "#,
        ),
    ];

    for (file, src) in good_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.is_empty(),
            "fixture {file} should pass motion-token checks, got: {violations:#?}"
        );
    }
}

#[test]
fn drawer_sheet_requires_root_role_and_label() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    let missing_role =
        replace_binding_in_component(&real_controls, "DrawerSheet", "accessible-role", 0, "");
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), missing_role)])
            .iter()
            .any(|v| v.contains("`DrawerSheet` root must declare non-`none`")),
        "removing DrawerSheet root accessible-role must fail"
    );

    let blank_label = replace_binding_in_component(
        &real_controls,
        "DrawerSheet",
        "accessible-label",
        0,
        "accessible-label: \"\";",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), blank_label)])
            .iter()
            .any(|v| v.contains("`DrawerSheet` root must declare")),
        "blank DrawerSheet root accessible-label must fail"
    );
}

fn drawer_sheet_fixture(
    real_controls: &str,
    title_block: &str,
    close_btn_block: &str,
    body_block: &str,
) -> String {
    replace_component_in_source(
        real_controls,
        "DrawerSheet",
        &format!(
            r#"export component DrawerSheet inherits Rectangle {{
    in property <string> title;
    in property <string> subtitle;
    in property <string> badge-text;
    in property <string> close-label: "Close";
    in property <bool> focus-close-on-init: false;
    callback dismissed();
    callback close-focused();
    public function focus-close(from-keyboard: bool) {{ }}
    accessible-role: groupbox;
    accessible-label: root.title;
    VerticalLayout {{
        HorizontalLayout {{
            {title_block}
            {close_btn_block}
        }}
        {body_block}
        @children
    }}
}}"#
        ),
    )
}

#[test]
fn drawer_sheet_requires_header_title_and_dismiss_semantics() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
    let good_title = "Text { text: root.title; color: Tokens.text; font-size: Tokens.type-subtitle * 1rem; font-weight: Tokens.weight-semibold; }";
    let good_close = "close-btn := IconButton { label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }";

    let good_violations = check_sources(&[(
        CONTROLS_FILE.to_owned(),
        drawer_sheet_fixture(&real_controls, good_title, good_close, ""),
    )]);
    assert!(
        good_violations.is_empty(),
        "controlled DrawerSheet fixture must pass, got: {good_violations:#?}"
    );

    let mutations = [
        (
            "missing title text",
            drawer_sheet_fixture(&real_controls, "", good_close, ""),
        ),
        (
            "title moved to body",
            drawer_sheet_fixture(&real_controls, "", good_close, good_title),
        ),
        (
            "hidden title text",
            drawer_sheet_fixture(
                &real_controls,
                "Text { visible: false; text: root.title; color: Tokens.text; font-size: Tokens.type-subtitle * 1rem; }",
                good_close,
                "",
            ),
        ),
        (
            "missing close button",
            drawer_sheet_fixture(&real_controls, good_title, "", ""),
        ),
        (
            "close moved to body",
            drawer_sheet_fixture(&real_controls, good_title, "", good_close),
        ),
        (
            "wrong close icon",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { label: root.close-label; description: \"Close \" + root.title; icon: Icons.chevron-left; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
        (
            "missing close description",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { label: root.close-label; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
        (
            "hidden close button",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { visible: false; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
    ];

    for (desc, mutated) in mutations {
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), mutated)])
                .iter()
                .any(|v| v.contains("`DrawerSheet` header must render an unhidden `Text`")),
            "DrawerSheet mutation ({desc}) must fail"
        );
    }
}

#[test]
fn drawer_sheet_requires_unconditional_dismiss_click() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
    let good_title = "Text { text: root.title; color: Tokens.text; font-size: Tokens.type-subtitle * 1rem; font-weight: Tokens.weight-semibold; }";

    for (desc, close_btn) in [
        (
            "missing close clicked dismissed",
            "close-btn := IconButton { label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; }",
        ),
        (
            "conditional close clicked dismissed",
            "close-btn := IconButton { label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { if root.focus-close-on-init { root.dismissed(); } } }",
        ),
    ] {
        let mutated = drawer_sheet_fixture(&real_controls, good_title, close_btn, "");
        let violations = check_sources(&[(CONTROLS_FILE.to_owned(), mutated)]);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("`DrawerSheet` header must render an unhidden `Text`")),
            "DrawerSheet mutation ({desc}) must fail, got: {violations:#?}"
        );
    }
}

#[test]
fn drawer_sheet_requires_unconditionally_enabled_dismiss_button() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
    let good_title = "Text { text: root.title; color: Tokens.text; font-size: Tokens.type-subtitle * 1rem; font-weight: Tokens.weight-semibold; }";

    let disabled_subclass_drawer = |close_btn_block: &str| {
        replace_component_in_source(
            &real_controls,
            "DrawerSheet",
            &format!(
                r#"component DisabledIconButton inherits IconButton {{ enabled: false; label: "Close"; }}
export component DrawerSheet inherits Rectangle {{
    in property <string> title;
    in property <string> subtitle;
    in property <string> badge-text;
    in property <string> close-label: "Close";
    in property <bool> focus-close-on-init: false;
    callback dismissed();
    callback close-focused();
    public function focus-close(from-keyboard: bool) {{ }}
    accessible-role: groupbox;
    accessible-label: root.title;
    VerticalLayout {{
        HorizontalLayout {{
            {good_title}
            {close_btn_block}
        }}
        @children
    }}
}}"#
            ),
        )
    };

    let mutations = [
        (
            "disabled close button",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { enabled: false; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
        (
            "dynamically disabled close button",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { enabled: root.focus-close-on-init; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
        (
            "early-return disabled close button block",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { enabled: { if !root.focus-close-on-init { return false; } true }; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
        (
            "inherited disabled close button subclass",
            disabled_subclass_drawer(
                "close-btn := DisabledIconButton { label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
            ),
        ),
    ];

    for (desc, mutated) in mutations {
        let violations = check_sources(&[(CONTROLS_FILE.to_owned(), mutated)]);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("`DrawerSheet` header must render an unhidden `Text`")),
            "DrawerSheet mutation ({desc}) must fail, got: {violations:#?}"
        );
    }

    for (desc, passing_src) in [
        (
            "DisabledIconButton overridden with enabled: true",
            disabled_subclass_drawer(
                "close-btn := DisabledIconButton { enabled: true; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
            ),
        ),
        (
            "enabled: { return true; }",
            drawer_sheet_fixture(
                &real_controls,
                good_title,
                "close-btn := IconButton { enabled: { return true; }; label: root.close-label; description: \"Close \" + root.title; icon: Icons.close; clicked => { root.dismissed(); } }",
                "",
            ),
        ),
    ] {
        let ok_violations = check_sources(&[(CONTROLS_FILE.to_owned(), passing_src)]);
        assert!(
            ok_violations.is_empty(),
            "{desc} must pass, got: {ok_violations:#?}"
        );
    }
}

#[test]
fn raw_scroll_view_is_allowed_in_controls_and_forbidden_in_app_views() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));
    let controls_violations = check_sources(&[(CONTROLS_FILE.to_owned(), real_controls)]);
    assert!(
        controls_violations.is_empty(),
        "ScrollView inside controls.slint must pass, got: {controls_violations:#?}"
    );

    let good_app_view = r#"
        import { ScrollContainer } from "controls.slint";
        export component GoodView inherits Rectangle {
            ScrollContainer {
                Rectangle { height: 20px; background: transparent; }
            }
        }
    "#;
    let good_violations = check_sources(&[(
        "crates/studio-app/ui/good-scroll-view.slint".to_owned(),
        good_app_view.to_owned(),
    )]);
    assert!(
        good_violations.is_empty(),
        "ScrollContainer in an app view must pass, got: {good_violations:#?}"
    );

    let local_scroll_view = r"
        component ScrollView inherits Rectangle { background: transparent; }
        export component LocalScrollOk inherits Rectangle { ScrollView {} }
    ";
    let local_violations = check_sources(&[(
        "crates/studio-app/ui/good-local-scroll-view.slint".to_owned(),
        local_scroll_view.to_owned(),
    )]);
    assert!(
        local_violations.is_empty(),
        "local component named ScrollView without std-widgets must pass, got: {local_violations:#?}"
    );

    let element_bad_cases = [
        (
            "crates/studio-app/ui/bad-scroll-instance.slint",
            "import { ScrollView } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { ScrollView {} }\n",
        ),
        (
            "crates/studio-app/ui/bad-scroll-aliased.slint",
            "import { ScrollView as RawScroll } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle { RawScroll {} }\n",
        ),
        (
            "crates/studio-app/ui/bad-scroll-inherit.slint",
            "import { ScrollView } from \"std-widgets.slint\";\nexport component Bad inherits ScrollView {}\n",
        ),
    ];

    for (file, src) in element_bad_cases {
        let violations = check_sources(&[(file.to_owned(), src.to_owned())]);
        assert!(
            violations.iter().any(|v| v.contains(file)
                && v.contains("raw `ScrollView` used outside")
                && v.contains("ScrollContainer")
                && v.contains("Recommended fix:")),
            "raw ScrollView element in {file} must fail with element diagnostic, got: {violations:#?}"
        );
    }

    let reexport_violations = check_sources(&[(
        "crates/studio-app/ui/bad-scroll-reexport.slint".to_owned(),
        "export * from \"std-widgets.slint\";\n".to_owned(),
    )]);
    assert!(
        reexport_violations.iter().any(|v| {
            v.contains("bad-scroll-reexport.slint")
                && v.contains("raw-std-widget-import")
                && v.contains("ScrollContainer")
                && v.contains("Recommended fix:")
        }),
        "wildcard reexport from std-widgets.slint must fail raw-std-widget-import, got: {reexport_violations:#?}"
    );
}
