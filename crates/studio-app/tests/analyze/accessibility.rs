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
