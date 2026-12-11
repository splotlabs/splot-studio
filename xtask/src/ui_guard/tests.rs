// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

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
    let commented_wordmark = real_controls.replace(
        "export component Wordmark inherits HorizontalLayout {",
        "export/* branding */component\n    Wordmark\n    inherits HorizontalLayout\n{",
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

/// Locates the byte range `(open_brace, end_exclusive)` of an exported
/// component using Slint's real CST parser (`i_slint_compiler::parser::parse`).
fn find_exported_component_span(src: &str, component: &str) -> (usize, usize) {
    let mut diag = BuildDiagnostics::default();
    let root_node = i_slint_compiler::parser::parse(src.to_owned(), None, &mut diag);
    for node in root_node.descendants() {
        if node.kind() != SyntaxKind::Component {
            continue;
        }
        let comp = i_slint_compiler::parser::syntax_nodes::Component::from(node);
        let name = i_slint_compiler::parser::identifier_text(&comp.DeclaredIdentifier());
        if name.as_deref() == Some(component) {
            let range = comp.text_range();
            return (usize::from(range.start()), usize::from(range.end()));
        }
    }
    unreachable!("component missing: {component}")
}

/// Replaces the first occurrence of `needle` strictly inside the CST span of
/// the named component.
fn replace_in_component(src: &str, component: &str, needle: &str, replacement: &str) -> String {
    let (start, end) = find_exported_component_span(src, component);
    let body = &src[start..end];
    let rel = body
        .find(needle)
        .unwrap_or_else(|| unreachable!("needle missing in {component}: {needle}"));
    let mut out = String::with_capacity(src.len() + replacement.len());
    out.push_str(&src[..start + rel]);
    out.push_str(replacement);
    out.push_str(&src[start + rel + needle.len()..]);
    assert_ne!(out, src, "mutation in {component} must modify source");
    out
}

/// Removes the first child `Rectangle { ... }` element inside `component` using
/// Slint's CST so tests do not hardcode exact indicator dimensions or colors.
fn remove_first_child_rectangle(src: &str, component: &str) -> String {
    let (comp_start, comp_end) = find_exported_component_span(src, component);
    let mut diag = BuildDiagnostics::default();
    let root_node = i_slint_compiler::parser::parse(src.to_owned(), None, &mut diag);
    for node in root_node.descendants() {
        if node.kind() != SyntaxKind::SubElement {
            continue;
        }
        let range = node.text_range();
        let s = usize::from(range.start());
        let e = usize::from(range.end());
        if s >= comp_start && e <= comp_end {
            let sub = i_slint_compiler::parser::syntax_nodes::SubElement::from(node);
            let is_rect = sub
                .Element()
                .QualifiedName()
                .is_some_and(|qn| qn.text().to_string().trim() == "Rectangle");
            if is_rect {
                let mut out = String::with_capacity(src.len());
                out.push_str(&src[..s]);
                out.push_str(&src[e..]);
                return out;
            }
        }
    }
    unreachable!("child Rectangle missing in {component}")
}

#[test]
fn controls_root_semantics_reject_missing_roles_blank_labels_and_state_value_regressions() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    // Comment braces before accessible-role must never confuse CST-based mutation or guard.
    let commented_icon = replace_in_component(
        &real_controls,
        "IconButton",
        "    accessible-role: button;\n",
        "    // }\n    /* { } */\n    accessible-role: button;\n",
    );
    let missing_role = replace_in_component(
        &commented_icon,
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

    let missing_value = replace_in_component(
        &real_controls,
        "TextField",
        "    accessible-value <=> root.text;\n",
        "",
    );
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

    let spaced_badge_text = replace_in_component(
        &real_controls,
        "StatusBadge",
        "text: root.text;",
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

    for (desc, needle, repl) in [
        (
            "empty visible Text",
            "        Text {\n            text: root.text;",
            "        Text {\n            text: \"\";",
        ),
        (
            "visible: false Text",
            "        Text {\n            text: root.text;",
            "        Text {\n            visible: false;\n            text: root.text;",
        ),
        (
            "condition-only root.text",
            "        Text {\n            text: root.text;",
            "        Text {\n            text: root.text == \"\" ? \"\" : \"●\";",
        ),
        (
            "dead false ? root.text : \"\"",
            "        Text {\n            text: root.text;",
            "        Text {\n            text: false ? root.text : \"\";",
        ),
        (
            "if false indicator",
            "        Rectangle {",
            "        if false: Rectangle {",
        ),
        (
            "opacity: 0 indicator",
            "        Rectangle {",
            "        Rectangle {\n            opacity: 0;",
        ),
    ] {
        let mutated = replace_in_component(&real_controls, "StatusBadge", needle, repl);
        assert!(
            check_sources(&[(CONTROLS_FILE.to_owned(), mutated)])
                .iter()
                .any(|v| v.contains("`StatusBadge` must render an unhidden indicator")),
            "StatusBadge mutation ({desc}) must fail"
        );
    }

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

    let index_only_segmented = replace_in_component(
        &replace_in_component(
            &replace_in_component(
                &real_controls,
                "Segmented",
                "for option[i] in root.options: Rectangle {",
                "for _[i] in root.options: Rectangle {",
            ),
            "Segmented",
            "accessible-label: option;",
            "accessible-label: root.options[i];",
        ),
        "Segmented",
        "text: option;",
        "text: root.options[i];",
    );
    let violations = check_sources(&[(CONTROLS_FILE.to_owned(), index_only_segmented)]);
    assert!(
        violations.is_empty(),
        "Segmented using `for _[i] in root.options:` must pass, got: {violations:#?}"
    );

    // Purely decorative nested repeater inside a complete radio item passes.
    let decorated_segmented = replace_in_component(
        &real_controls,
        "Segmented",
        "                if self.on: Rectangle {",
        "                for tick in [0, 1]: Rectangle { width: 2px; height: 2px; background: Tokens.border; }\n                if self.on: Rectangle {",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), decorated_segmented)]).is_empty(),
        "repeated decorative Rectangle inside a complete Segmented radio item must pass"
    );

    // Interactive nested repeater whose accessible-role was removed must still fail.
    let nested_interactive_missing_role = replace_in_component(
        &real_controls,
        "Segmented",
        "                if self.on: Rectangle {",
        "                for sub[j] in root.options: Rectangle { accessible-label: sub; accessible-checked: j == root.selected; TouchArea { clicked => { root.chosen(j); } } }\n                if self.on: Rectangle {",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), nested_interactive_missing_role)])
            .iter()
            .any(|v| v.contains("every `Segmented` repeated item template must declare")),
        "nested interactive repeater missing accessible-role must fail"
    );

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
}

#[test]
fn stage_scrubber_semantics_hold_across_enum_and_snake_case_variants() {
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
            .any(|v| v
                .contains("`Scrubber` root is missing state/value binding `accessible-value:`")),
        "removing Scrubber accessible-value must fail"
    );
}
