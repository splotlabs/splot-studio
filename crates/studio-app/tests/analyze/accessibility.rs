// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc};

pub(super) fn find_accessible_item(
    root: &ItemRc,
    matches: &impl Fn(&ItemRc, &str) -> bool,
) -> Option<ItemRc> {
    if root.is_visible()
        && root
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| matches(root, label.as_str()))
    {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(item) = child {
        if let Some(found) = find_accessible_item(&item, matches) {
            return Some(found);
        }
        child = item.next_sibling();
    }
    None
}

// Standard buttons delegate focus to an inner item. Their accessible
// names belong to the button, not necessarily to that item.
pub(super) fn contains_focus(item: &ItemRc, focus: &ItemRc, label: Option<&str>) -> bool {
    let label = label.filter(|label| {
        item.accessible_string_property(AccessibleStringProperty::Label)
            .is_none_or(|text| text != *label)
    });
    if item == focus {
        return label.is_none();
    }
    let mut child = item.first_child();
    while let Some(next) = child {
        if contains_focus(&next, focus, label) {
            return true;
        }
        child = next.next_sibling();
    }
    false
}

/// Check the label on the focus item or its delegating control, including
/// controls that only scroll into view during Tab navigation.
pub(super) fn focused(window: &studio_app::AppWindow, label: &str) -> bool {
    use slint::ComponentHandle;
    use slint::private_unstable_api::re_exports::WindowInner;
    let inner = WindowInner::from_pub(window.window());
    inner.focus_item.borrow().upgrade().is_some_and(|focus| {
        contains_focus(&ItemRc::new_root(inner.component()), &focus, Some(label))
    })
}

/// The selected row must fit wholly inside the symbol list.
pub(super) fn assert_visible_symbol(window: &studio_app::AppWindow, label: &str) {
    use slint::ComponentHandle;
    use slint::private_unstable_api::re_exports::WindowInner;

    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let list = find_accessible_item(&root, &|_, name| name == "Captured entropy symbols")
        .unwrap_or_else(|| unreachable!("The entropy list is not in view"));
    let item = find_accessible_item(&list, &|_, name| name == label)
        .unwrap_or_else(|| unreachable!("{label} is not in view"));
    // The table has its own item tree. Mapping both edges to the window
    // can round a shared edge differently when the outer pane scrolls.
    let span = |item: &ItemRc| {
        let top = item
            .map_to_item_tree(item.geometry().origin, list.item_tree())
            .y;
        (top, top + item.geometry().height())
    };
    let ((above, below), (top, bottom)) = (span(&list), span(&item));
    assert!(
        above <= top && bottom <= below,
        "{top}..{bottom} in {above}..{below}"
    );
    let selected = |item: &ItemRc| {
        item.accessible_string_property(AccessibleStringProperty::ItemSelected)
            .is_some_and(|value| value == "true")
    };
    assert!(selected(&item));
    let other = find_accessible_item(&list, &|other, name| label != name && selected(other));
    assert!(other.is_none(), "two selected rows");
}
