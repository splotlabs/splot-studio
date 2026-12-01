// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pre-v21 queue journal parsing, duplicate-key rejection, and retired-check
//! stripping.

use std::collections::HashSet;
use std::fmt;

use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::Journal;

/// Parses `bytes` for a journal of `version`, stripping only the retired
/// pre-v21 external decode check from completed reports while preserving
/// strict duplicate-key rejection across the document.
pub(super) fn parse_journal(bytes: &[u8], version: u32) -> serde_json::Result<Journal> {
    if version >= 21 {
        return serde_json::from_slice(bytes);
    }
    reject_duplicate_keys(bytes, false)?;
    let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
    strip_retired_checks(&mut value);
    serde_json::from_value(value)
}

/// The journal in `bytes` with its view left out, when the rest parses.
pub(super) fn without_view(bytes: &[u8], version: u32) -> Option<Journal> {
    reject_duplicate_keys(bytes, true).ok()?;
    let mut value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value.as_object_mut()?.remove("view")?;
    if version < 21 {
        strip_retired_checks(&mut value);
    }
    serde_json::from_value(value).ok()
}

/// Validates that no JSON object in `bytes` repeats a key (which
/// `serde_json::Value` would otherwise collapse). When `ignore_view` is set,
/// any top-level `"view"` entry (including repeated ones) is skipped so
/// corrupt view recovery still restores the queue while duplicate keys in
/// queue/settings data remain rejected.
fn reject_duplicate_keys(bytes: &[u8], ignore_view: bool) -> serde_json::Result<()> {
    struct UniqueValue;
    struct UniqueVisitor;

    impl<'de> Deserialize<'de> for UniqueValue {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(UniqueVisitor).map(|()| Self)
        }
    }

    impl<'de> Visitor<'de> for UniqueVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value with unique object keys")
        }

        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element::<UniqueValue>()?.is_some() {}
            Ok(())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key.clone()) {
                    return Err(de::Error::custom(format!("duplicate field `{key}`")));
                }
                let _: UniqueValue = map.next_value()?;
            }
            Ok(())
        }
    }

    struct RootVisitor {
        ignore_view: bool,
    }

    impl<'de> Visitor<'de> for RootVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object with unique keys")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if self.ignore_view && key == "view" {
                    let _: IgnoredAny = map.next_value()?;
                    continue;
                }
                if !seen.insert(key.clone()) {
                    return Err(de::Error::custom(format!("duplicate field `{key}`")));
                }
                let _: UniqueValue = map.next_value()?;
            }
            Ok(())
        }
    }

    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.deserialize_map(RootVisitor { ignore_view })?;
    deserializer.end()
}

/// Drops the exact retired pre-v21 external decode check from completed items.
/// Any other unknown kind, failed outcome, or malformed entry is left
/// untouched so deserialization still flags corruption and moves the file
/// aside.
fn strip_retired_checks(value: &mut serde_json::Value) {
    let Some(items) = value
        .get_mut("items")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for item in items {
        let Some(checks) = item
            .pointer_mut("/state/report/checks")
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        checks.retain(|entry| !is_retired_check(entry));
    }
}

fn is_retired_check(entry: &serde_json::Value) -> bool {
    let Some(object) = entry.as_object() else {
        return false;
    };
    if object.len() != 2
        || object.get("kind").and_then(serde_json::Value::as_str) != Some("avm_decode")
    {
        return false;
    }
    let Some(outcome) = object.get("outcome").and_then(serde_json::Value::as_object) else {
        return false;
    };
    outcome.len() == 2
        && outcome.get("outcome").and_then(serde_json::Value::as_str) == Some("not_run")
        && outcome
            .get("reason")
            .is_some_and(serde_json::Value::is_string)
}
