// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

#[test]
fn repository_slint_tree_passes_ui_guard() {
    check().unwrap_or_else(|e| unreachable!("repository UI guard failed: {e}"));
}

#[test]
fn named_colors_table_is_sorted_and_preserves_transparent_exception() {
    assert_eq!(NAMED_COLORS.len(), 148);
    assert!(
        NAMED_COLORS.windows(2).all(|w| w[0] < w[1]),
        "NAMED_COLORS must stay strictly sorted for binary_search"
    );
    assert!(!NAMED_COLORS.contains(&"transparent"));
    assert!(NAMED_COLORS.contains(&"aquamarine"));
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
                    font-weight: { Tokens.weight-regular };
                }
                Text {
                    text: "paren-responsive";
                    color: Tokens.text;
                    font-size: (root.width < 400px ? Tokens.type-caption : Tokens.type-body) * 1rem;
                    font-weight: Tokens.weight-regular;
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
fn wordmark_byte_span_allows_multiline_and_inline_comment_headers_and_blocks_same_line_sibling() {
    // Controlled fixture breaking across `export`, `component`, `Wordmark`, and `{`.
    let allowed_fixture = r#"
export/* branding */component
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
        "multiline/commented Wordmark header must remain inside permitted brand/font-size span, got: {violations:#?}"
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
fn deeply_nested_string_interpolation_sanitizes_in_linear_time_and_detects_violations() {
    let mut nested = String::from("Tokens.brand");
    for _ in 0..24 {
        nested = format!("\"\\{{{nested}}}\"");
    }
    let src = format!("export component Deep inherits Text {{ text: {nested}; }}");
    let violations = check_sources(&[("crates/studio-app/ui/deep.slint".to_owned(), src)]);
    assert!(
        violations.iter().any(|v| v.contains("brand-wordmark-only")),
        "deeply nested interpolation must finish linearly and detect Tokens.brand, got: {violations:#?}"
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
            "crates/studio-app/ui/bad-css-named.slint",
            "export component Bad inherits Rectangle { background: aquamarine; }",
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
            "export component Bad inherits Text { font-size: root.width < 400px ? 14px : Tokens.type-body * 1rem; }",
            "typography-token",
        ),
        (
            "crates/studio-app/ui/bad-font-weight.slint",
            "export component Bad inherits Text { font-weight: 700; }",
            "typography-token",
        ),
        (
            "crates/studio-app/ui/bad-second-paren-font-weight.slint",
            "export component Bad inherits Text { font-weight: (0) + (root.compact ? 700 : Tokens.weight-bold); }",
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
fn failing_import_fixtures_catch_compact_commented_multiline_and_post_string_std_widgets() {
    let cases = [
        (
            "crates/studio-app/ui/bad-widget.slint",
            "import { Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
        ),
        (
            "crates/studio-app/ui/bad-compact-import.slint",
            "import{ Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
        ),
        (
            "crates/studio-app/ui/bad-comment-import.slint",
            "import/* std */{ Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
        ),
        (
            "crates/studio-app/ui/bad-import-after-string-mention.slint",
            "component Help inherits Text { text: { \"Use import { Name }\" } }\nimport { Button } from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
        ),
        (
            "crates/studio-app/ui/bad-multiline-widget.slint",
            "import {\n    ScrollView,\n    Button,\n} from \"std-widgets.slint\";\nexport component Bad inherits Rectangle {}",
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
fn cross_file_imported_property_types_key_by_defining_module_in_either_scan_order() {
    let mod_a = (
        "crates/studio-app/ui/a.slint".to_owned(),
        "export component Chip inherits Rectangle { in property <brush> tint; background: root.tint; }"
            .to_owned(),
    );
    let mod_z = (
        "crates/studio-app/ui/z.slint".to_owned(),
        "export component Chip inherits Text { in property <string> tint; text: root.tint; }"
            .to_owned(),
    );
    let consumer_a = (
        "crates/studio-app/ui/consumer-a.slint".to_owned(),
        "import { Chip as BrushChip } from \"./a.slint\";\nexport component ConsumerA inherits Rectangle { BrushChip { tint: yellow; } }"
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
            mod_z.clone(),
            consumer_a.clone(),
            consumer_z.clone(),
        ],
        vec![mod_z, mod_a, consumer_a, consumer_z],
    ] {
        let violations = check_sources(&ordered);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("consumer-a.slint") && v.contains("chrome-color-literal")),
            "BrushChip imported from a.slint with tint: yellow must fail regardless of scan order, got: {violations:#?}"
        );
        assert!(
            !violations.iter().any(|v| v.contains("consumer-z.slint")),
            "string Chip imported from z.slint must not fail chrome-color-literal, got: {violations:#?}"
        );
    }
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

/// Produces an exact-byte-length copy of `src` where comments (`//`, nested
/// `/* ... */`) and string-literal text are replaced 1-for-1 with ASCII spaces
/// (preserving `\n` and byte offsets for every real brace and token).
fn mask_comments_and_strings_preserving_offsets(src: &str) -> String {
    fn mask_range(src: &str, start: usize, stop_at_brace: bool, out: &mut Vec<u8>) -> usize {
        let bytes = src.as_bytes();
        let mut i = start;
        let mut depth = usize::from(stop_at_brace);
        while i < bytes.len() {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
            } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                out.extend_from_slice(b"  ");
                i += 2;
                let mut cdepth = 1_usize;
                while i < bytes.len() && cdepth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        cdepth += 1;
                        out.extend_from_slice(b"  ");
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        cdepth -= 1;
                        out.extend_from_slice(b"  ");
                        i += 2;
                    } else {
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                }
            } else if bytes[i] == b'"' {
                out.push(b'"');
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        out.push(b' ');
                        i += 1;
                        if i < bytes.len() {
                            if bytes[i] == b'{' {
                                out.push(b'{');
                                i = mask_range(src, i + 1, true, out);
                            } else {
                                let ch = src[i..].chars().next().unwrap_or(' ');
                                for _ in 0..ch.len_utf8() {
                                    out.push(if ch == '\n' { b'\n' } else { b' ' });
                                }
                                i += ch.len_utf8();
                            }
                        }
                    } else if bytes[i] == b'"' {
                        out.push(b'"');
                        i += 1;
                        break;
                    } else {
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                }
            } else if stop_at_brace && bytes[i] == b'{' {
                depth += 1;
                out.push(b'{');
                i += 1;
            } else if stop_at_brace && bytes[i] == b'}' {
                depth -= 1;
                out.push(b'}');
                i += 1;
                if depth == 0 {
                    return i;
                }
            } else {
                let ch = src[i..].chars().next().unwrap_or(' ');
                out.extend_from_slice(&bytes[i..i + ch.len_utf8()]);
                i += ch.len_utf8();
            }
        }
        i
    }

    let mut out = Vec::with_capacity(src.len());
    mask_range(src, 0, false, &mut out);
    assert_eq!(
        out.len(),
        src.len(),
        "masked source must preserve exact byte offsets"
    );
    String::from_utf8(out).unwrap_or_else(|e| unreachable!("masked source must stay UTF-8: {e}"))
}

/// Replaces the first occurrence of `needle` strictly inside the body of the
/// named exported component, locating component boundaries on an
/// offset-preserving comment/string-masked copy of `src`.
fn replace_in_component(src: &str, component: &str, needle: &str, replacement: &str) -> String {
    let masked = mask_comments_and_strings_preserving_offsets(src);
    let (_, _, open, end, _) = find_component_block(&masked, component)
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

    // Braces inside comments inside IconButton must not truncate replace_in_component.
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
        "removing IconButton root accessible-role (even after comment braces) must fail"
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
            .any(|v| v
                .contains("`TextField` root is missing state/value binding `accessible-value:`")),
        "removing TextField accessible-value must fail"
    );
}

#[test]
fn status_badge_inline_notice_and_dialog_card_require_visible_inner_semantics() {
    let real_controls = fs::read_to_string(root().join(CONTROLS_FILE))
        .unwrap_or_else(|e| unreachable!("cannot read controls.slint: {e}"));

    // Spaced member access `root . text` stays valid.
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

    // StatusBadge blanking text, hiding text, mentioning root.text only in a condition,
    // dead-coding root.text, or removing the dot indicator must fail.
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
            "removed dot indicator",
            "        Rectangle {\n            width: 6px;\n            height: 6px;\n            y: (parent.height - self.height) / 2;\n            border-radius: 3px;\n            background: root.tone == Tone.neutral ? Tokens.text-secondary : Tones.color(root.tone);\n            accessible-role: none;\n        }\n",
            "",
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

    // Index-only `for[i]` repeater syntax without space before `[` passes.
    let index_only_segmented = replace_in_component(
        &replace_in_component(
            &replace_in_component(
                &real_controls,
                "Segmented",
                "for option[i] in root.options: Rectangle {",
                "for[i] in root.options: Rectangle {",
            ),
            "Segmented",
            "accessible-label: option;",
            "accessible-label: root.options[i];",
        ),
        "Segmented",
        "text: option;",
        "text: root.options[i];",
    );
    assert!(
        check_sources(&[(CONTROLS_FILE.to_owned(), index_only_segmented)]).is_empty(),
        "Segmented using `for[i] in root.options:` must pass"
    );

    // Nested decorative repeater inside a complete radio item passes.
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

    // Adding a second unlabeled repeater to Segmented fails (all item repeaters must be complete).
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
            .any(|v| v
                .contains("`Scrubber` root is missing state/value binding `accessible-value:`")),
        "removing Scrubber accessible-value must fail"
    );
}
