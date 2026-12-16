// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Select series without changing trial order or the Trials tab.

use super::{Experiment, Lab, Trial};
use serde::{Deserialize, Serialize};
use studio_domain::compare::rd;

/// Direction, method and selected trial in the original series order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub(crate) method: String,
    pub(crate) anchor: usize,
    pub(crate) test: usize,
    pub(crate) selected: usize,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            method: rd::METHOD.into(),
            anchor: 0,
            test: 1,
            selected: 0,
        }
    }
}

fn series(experiment: &Experiment) -> Vec<(&Experiment, u8)> {
    let mut series = Vec::new();
    for trial in &experiment.trials {
        if !series.iter().any(|&(_, preset)| preset == trial.preset) {
            series.push((experiment, trial.preset));
        }
    }
    series
}

impl Selection {
    pub(crate) fn validate(&self, experiment: Option<&Experiment>) -> Result<(), &'static str> {
        let series = series(experiment.ok_or("a BD-rate selection without an experiment")?);
        if self.method != rd::METHOD || self.anchor == self.test {
            return Err("an unknown BD-rate method or repeated series");
        }
        let count = |i: usize| {
            let &(e, preset) = series.get(i).ok_or("an unknown BD-rate series")?;
            Ok::<_, &'static str>(e.trials.iter().filter(|t| t.preset == preset).count())
        };
        if self.selected >= count(self.anchor)? + count(self.test)? {
            return Err("a BD-rate selection outside the trial table");
        }
        Ok(())
    }
}

impl Lab {
    pub(crate) fn series(&self) -> Vec<(&Experiment, u8)> {
        self.experiment().map_or_default(series)
    }

    pub(crate) fn saved_curves(&self) -> Option<&Selection> {
        // The first point of the original pair needs no extra file fields.
        // Restoring that view also works in builds without the BD-rate tab.
        (self.curves != Selection::default() && self.series().len() >= 2).then_some(&self.curves)
    }

    pub(crate) fn choose_series(&mut self, anchor: bool, index: usize) {
        let count = self.series().len();
        if count < 2 || index >= count {
            return;
        }
        let s = &mut self.curves;
        let (chosen, other) = if anchor {
            (&mut s.anchor, &mut s.test)
        } else {
            (&mut s.test, &mut s.anchor)
        };
        if *other == index {
            *other = *chosen;
        }
        *chosen = index;
        s.selected = 0;
    }

    pub(crate) fn curve_rows(&self) -> impl Iterator<Item = (bool, &Experiment, &Trial)> {
        let series = self.series();
        [(true, self.curves.anchor), (false, self.curves.test)]
            .into_iter()
            .filter_map(move |(anchor, index)| {
                series.get(index).map(|&(e, preset)| (anchor, e, preset))
            })
            .flat_map(|(anchor, e, preset)| {
                e.trials
                    .iter()
                    .filter(move |t| t.preset == preset)
                    .map(move |t| (anchor, e, t))
            })
    }

    pub(crate) fn curve_trial(&self) -> Option<&Trial> {
        if self.source_changed {
            return None;
        }
        self.curve_rows()
            .nth(self.curves.selected)
            .map(|(_, _, trial)| trial)
    }
}
