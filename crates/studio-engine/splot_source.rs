// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Read the Splot release tag and commit from a Cargo Git source.

pub const TAGGED_SOURCE: &str = "git+https://github.com/splotlabs/splot?tag=";

pub fn release(source: &str) -> Option<(&str, &str)> {
    let (tag, commit) = source.strip_prefix(TAGGED_SOURCE)?.split_once('#')?;
    if tag.is_empty()
        || commit.len() != 40
        || !commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((tag, commit))
}
