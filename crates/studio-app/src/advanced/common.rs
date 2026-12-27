// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The common settings of Advanced: one control for each, in everyday words.
//! The option editor has the same options with their codec names.

use std::thread;

use studio_domain::options::{
    EffectiveOption, OptionDescriptor, OptionRequest, OptionValue, ValueShape,
};

use super::catalog;
use super::fields::{self, FieldRow};

const RATE: &str = "RATE AND QUALITY";
const VIDEO: &str = "VIDEO";
const PERFORMANCE: &str = "PERFORMANCE";

const ON_OFF: &[(&str, &str)] = &[("Off", "Off"), ("On", "On")];
const VALUE: &str = "value";
const MODE: &str = "value/@mode";
/// The label of a value that only the option editor can set.
const CUSTOM: &str = "Custom";

/// One control of the common settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Setting {
    pub section: &'static str,
    pub option: &'static str,
    pub field: FieldRow,
    pub unit: &'static str,
    pub hint: &'static str,
    /// Whether the control belongs to the choice above it.
    pub nested: bool,
    /// Whether the option has an override that a reset removes.
    pub modified: bool,
}

struct Common {
    section: &'static str,
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    hint: &'static str,
    /// Codec values and their labels. The codec default is first: it removes
    /// the override.
    choices: &'static [(&'static str, &'static str)],
}

const COMMON: &[Common] = &[
    Common {
        section: RATE,
        key: "rate_control",
        label: "Rate control",
        unit: "",
        hint: "",
        choices: &[
            ("crf", "Constant quality"),
            ("capped_crf", "Quality with a limit"),
            ("vbr", "Average bitrate"),
            ("cbr", "Constant bitrate"),
            ("constant_qp", "Fixed quantizer"),
        ],
    },
    Common {
        section: RATE,
        key: "cbr_padding",
        label: "Fill to the bitrate",
        unit: "",
        hint: "",
        choices: ON_OFF,
    },
    Common {
        section: RATE,
        key: "tune",
        label: "Optimize for",
        unit: "",
        hint: "",
        choices: &[("psnr", "PSNR"), ("ssim", "SSIM"), ("vq", "Visual")],
    },
    Common {
        section: VIDEO,
        key: "keyint",
        label: "Keyframe interval",
        unit: "frames",
        hint: "Shorter makes seeking easier. Longer makes a smaller file.",
        choices: &[],
    },
    Common {
        section: VIDEO,
        key: "resize_denominator",
        label: "Output size",
        unit: "",
        hint: "",
        choices: &[
            ("None", "Same as the source"),
            ("9", "89%"),
            ("10", "80%"),
            ("11", "73%"),
            ("12", "67%"),
            ("13", "62%"),
            ("14", "57%"),
            ("15", "53%"),
            ("16", "50%"),
        ],
    },
    Common {
        section: VIDEO,
        key: "film_grain",
        label: "Film grain",
        unit: "",
        hint: "The player adds grain that matches the source.",
        choices: ON_OFF,
    },
    Common {
        section: PERFORMANCE,
        key: "threads",
        label: "Threads",
        unit: "",
        hint: "",
        choices: &[("auto", "Automatic"), ("fixed", "Fixed")],
    },
    Common {
        section: PERFORMANCE,
        key: "tiles",
        label: "Tiles",
        unit: "",
        hint: "",
        choices: &[("auto", "Automatic"), ("uniform", "Grid")],
    },
    Common {
        section: PERFORMANCE,
        key: "fast_decode",
        label: "Easy to decode",
        unit: "",
        hint: "Uses fewer coding tools, so slower devices can play the file.",
        choices: ON_OFF,
    },
];

/// Labels and units for the values that a selected mode needs, in list order.
const MEMBERS: &[(&str, &str, &str)] = &[
    ("value/crf", "Rate factor", ""),
    ("value/qp", "Quantizer", ""),
    ("value/bitrate_kbps", "Bitrate", "kb/s"),
    ("value/max_bitrate_kbps", "Maximum bitrate", "kb/s"),
    ("value/buffer_ms", "Buffer", "ms"),
    ("value/initial_ms", "Buffer at the start", "ms"),
    ("value/count", "Number of threads", ""),
    (COLUMNS, "Columns", ""),
    (ROWS, "Rows", ""),
];
const COLUMNS: &str = "value/cols_log2";
const ROWS: &str = "value/rows_log2";
/// Tile counts, by the logarithm that the codec takes.
const TILE_COUNTS: [&str; 7] = ["1", "2", "4", "8", "16", "32", "64"];

/// Lists the controls for the request, and for the values the engine uses.
pub(crate) fn settings(
    options: &[OptionDescriptor],
    request: &OptionRequest,
    policy: &[EffectiveOption],
) -> Vec<Setting> {
    let mut settings = Vec::new();
    for common in COMMON {
        let requested = request.values.get(common.key);
        let Some(descriptor) = options.iter().find(|d| d.key == common.key) else {
            continue;
        };
        // Padding has an effect only at a constant bitrate.
        if common.key == "cbr_padding" && requested.is_none() && mode(request) != Some("cbr") {
            continue;
        }
        let effective = policy.iter().find(|option| option.key == common.key);
        let setting = |field, unit, nested| Setting {
            section: common.section,
            option: common.key,
            field,
            unit,
            hint: if nested { "" } else { common.hint },
            nested,
            modified: !nested && requested.is_some(),
        };
        let value = requested.or(effective.map(|option| &option.value));
        settings.push(setting(
            common.field(descriptor, value),
            common.unit,
            common.key == "cbr_padding",
        ));
        if requested.is_none() {
            continue;
        }
        let rows = fields::rows(descriptor, requested, effective);
        for (id, label, unit) in MEMBERS {
            if let Some(row) = rows.iter().find(|row| row.id == *id) {
                let mut field = row.clone();
                field.label = (*label).into();
                if [COLUMNS, ROWS].contains(id) {
                    field.kind = "choice".into();
                    field.choices = TILE_COUNTS.map(String::from).into();
                    field.text = field
                        .text
                        .parse::<usize>()
                        .ok()
                        .and_then(|log2| TILE_COUNTS.get(log2))
                        .map_or_else(String::new, ToString::to_string);
                }
                settings.push(setting(field, unit, true));
            }
        }
    }
    settings
}

/// Applies one edit of a common setting to the request.
pub(crate) fn edit(
    options: &[OptionDescriptor],
    request: &OptionRequest,
    policy: &[EffectiveOption],
    key: &str,
    id: &str,
    text: &str,
) -> Result<OptionRequest, String> {
    let descriptor = options
        .iter()
        .find(|descriptor| descriptor.key == key)
        .ok_or("This setting is unavailable.")?;
    if [COLUMNS, ROWS].contains(&id) {
        let log2 = TILE_COUNTS
            .iter()
            .position(|count| *count == text)
            .ok_or("Select a count from the list.")?;
        return super::edit(descriptor, request, policy, id, &log2.to_string());
    }
    let choices = COMMON
        .iter()
        .find(|common| common.key == key && matches!(id, VALUE | MODE))
        .map_or(&[][..], |common| common.choices);
    if choices.is_empty() {
        return super::edit(descriptor, request, policy, id, text);
    }
    let index = choices
        .iter()
        .position(|(_, label)| *label == text)
        .ok_or("Select a choice from the list.")?;
    let value = choices[index].0;
    let mut next = request.clone();
    if index == 0 {
        next.values.remove(key);
    } else if id == MODE {
        next = super::edit(descriptor, request, policy, id, value)?;
        start_values(request, key, &mut next);
    } else {
        next.values.insert(
            key.into(),
            value.parse().map_or_else(
                |_| match value {
                    "On" => OptionValue::Bool(true),
                    value => OptionValue::Choice(value.into()),
                },
                OptionValue::Integer,
            ),
        );
    }
    // The encoder refuses padding in every other mode.
    if key == "rate_control" && value != "cbr" {
        next.values.remove("cbr_padding");
    }
    Ok(next)
}

impl Common {
    fn field(&self, descriptor: &OptionDescriptor, value: Option<&OptionValue>) -> FieldRow {
        let mode = match value {
            Some(OptionValue::Record(members)) => members.get("mode"),
            value => value,
        };
        let text = mode.map(|value| match value {
            OptionValue::Choice(name) => name.clone(),
            value => super::display(value),
        });
        let mut choices: Vec<String> = self
            .choices
            .iter()
            .map(|(_, label)| (*label).into())
            .collect();
        let text = match (self.choices.first(), text) {
            (None, text) => text.unwrap_or_default(),
            (Some((_, default)), None) => (*default).into(),
            (Some(_), Some(text)) => {
                let known = self.choices.iter().find(|(value, _)| *value == text);
                let label = known.map_or(CUSTOM, |(_, label)| label);
                if known.is_none() {
                    choices.push(CUSTOM.into());
                }
                label.into()
            }
        };
        let modes = matches!(descriptor.shape, ValueShape::Modes { .. });
        FieldRow {
            id: if modes { MODE } else { VALUE }.into(),
            label: self.label.into(),
            kind: if choices.is_empty() { "text" } else { "choice" }.into(),
            text,
            choices,
            help: catalog::help(descriptor),
        }
    }
}

fn mode(request: &OptionRequest) -> Option<&str> {
    match request.values.get("rate_control") {
        Some(OptionValue::Record(members)) => match members.get("mode") {
            Some(OptionValue::Choice(mode)) => Some(mode),
            _ => None,
        },
        _ => None,
    }
}

/// Gives a new mode usable values. The smallest values that the codec accepts
/// would encode at 1 kb/s, or without loss.
fn start_values(request: &OptionRequest, key: &str, next: &mut OptionRequest) {
    let before = |name: &str| match request.values.get(key) {
        Some(OptionValue::Record(members)) => members.get(name).cloned(),
        _ => None,
    };
    let Some(OptionValue::Record(members)) = next.values.get_mut(key) else {
        return;
    };
    for (name, value) in members {
        if before(name).is_some() {
            continue;
        }
        let start = match name.as_str() {
            "bitrate_kbps" => before("max_bitrate_kbps").unwrap_or(OptionValue::Integer(5000)),
            "max_bitrate_kbps" => before("bitrate_kbps").unwrap_or(OptionValue::Integer(5000)),
            "crf" => OptionValue::Integer(request.base.crf.get().into()),
            // The codec's command line starts with the same buffer.
            "buffer_ms" => OptionValue::Integer(1000),
            "initial_ms" => OptionValue::Integer(500),
            "qp" => OptionValue::Integer(128),
            "count" => OptionValue::Integer(
                thread::available_parallelism()
                    .ok()
                    .and_then(|count| i64::try_from(count.get()).ok())
                    .unwrap_or(1),
            ),
            "cols_log2" => OptionValue::Integer(1),
            _ => continue,
        };
        *value = start;
    }
}

#[cfg(test)]
mod tests;
