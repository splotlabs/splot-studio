// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Group only compatible directed comparisons. Source numbers are one-based.

use super::{Error, MAX_SOURCES, Pair, Report, Series, close};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Group {
    sources: Vec<usize>,
    percent: Option<f64>,
}

fn same_encoder(a: &Series, b: &Series) -> bool {
    let x = a.trials[0].settings();
    let y = b.trials[0].settings();
    a.encoder == b.encoder
        && x.base.preset == y.base.preset
        && x.base.output == y.base.output
        && x.values == y.values
}

impl Group {
    pub(super) fn matches(&self, expected: &Self) -> bool {
        self.sources == expected.sources
            && match (self.percent, expected.percent) {
                (None, None) => true,
                (Some(a), Some(b)) => a > -100. && close(a, b),
                _ => false,
            }
    }
}

pub(super) fn groups(pairs: &[Pair]) -> Result<Vec<Group>, Error> {
    if !(1..=MAX_SOURCES).contains(&pairs.len()) {
        return Err(Error::Limit);
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut ratios = [0.; MAX_SOURCES];
    for (index, pair) in pairs.iter().enumerate() {
        let Some(log_ratio) = pair.check()? else {
            continue;
        };
        let request = &pair.anchor.observation()?.request;
        let mut found = false;
        for group in &mut groups {
            let first = &pairs[group.sources[0] - 1];
            let base = &first.anchor.observation()?.request;
            if !same_encoder(&first.anchor, &pair.anchor)
                || !same_encoder(&first.test, &pair.test)
                || base.identity.codec_revision != request.identity.codec_revision
                || base.identity.grain != request.identity.grain
                || base.format.bit_depth != request.format.bit_depth
                || base.format.chroma != request.format.chroma
            {
                continue;
            }
            for &number in &group.sources {
                let prior = &pairs[number - 1].anchor.observation()?.request;
                if prior.identity.a.digest == request.identity.a.digest {
                    return Err(Error::RepeatedSource);
                }
            }
            group.sources.push(index + 1);
            found = true;
            break;
        }
        if !found {
            groups.push(Group {
                sources: vec![index + 1],
                percent: None,
            });
        }
        ratios[index] = log_ratio;
    }
    for group in &mut groups {
        if group.sources.len() > 1 {
            let count = u32::try_from(group.sources.len()).map_err(|_| Error::Limit)?;
            let sum: f64 = group.sources.iter().map(|&number| ratios[number - 1]).sum();
            let percent = 100. * (sum / f64::from(count)).exp_m1();
            if !percent.is_finite() || percent <= -100. {
                return Err(Error::Result);
            }
            group.percent = Some(percent);
        }
    }
    Ok(groups)
}

impl Report {
    pub(super) fn corpus_summary(&self, lines: &mut String) {
        if self.pairs.len() < 2 {
            return;
        }
        if self.groups.is_empty() {
            lines.push_str("\nNo sources qualify for a corpus result.");
        }
        for (index, group) in self.groups.iter().enumerate() {
            let sources = group
                .sources
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            match group.percent {
                Some(p) => {
                    let _ = write!(
                        lines,
                        "\nCorpus {} · {p:+.10}% · Equal weight for sources {sources}",
                        index + 1
                    );
                }
                None => {
                    let _ = write!(lines, "\nSource {sources} has no other compatible source.");
                }
            }
        }
    }

    pub(super) fn corpus_csv(&self, out: &mut String, number: usize) {
        if let Some((index, group)) = self
            .groups
            .iter()
            .enumerate()
            .find(|(_, g)| g.sources.contains(&number))
        {
            let percent = group.percent.map_or_else(String::new, |p| p.to_string());
            let _ = write!(out, "{},{},{percent},", index + 1, group.sources.len());
        } else {
            out.push_str(",,,");
        }
    }
}
