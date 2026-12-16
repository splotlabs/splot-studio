// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Select series without changing trial order or the Trials tab.

use super::{Experiment, Lab, MAX_CRF_VALUES, Trial};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reference: Option<Reference>,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            method: rd::METHOD.into(),
            anchor: 0,
            test: 1,
            selected: 0,
            reference: None,
        }
    }
}

// Until the next run the reference is already present in the matrix.
// Keep one copy of the evidence and never add a duplicate menu entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reference {
    Current(u8),
    Saved(Box<Experiment>),
}

fn presets(experiment: &Experiment) -> Vec<(&Experiment, u8)> {
    let mut series = Vec::new();
    for trial in &experiment.trials {
        if !series.iter().any(|&(_, preset)| preset == trial.preset) {
            series.push((experiment, trial.preset));
        }
    }
    series
}

impl Selection {
    pub(crate) fn saved_reference(&self) -> Option<&Experiment> {
        match &self.reference {
            Some(Reference::Saved(e)) => Some(e),
            _ => None,
        }
    }

    pub(crate) fn saved_reference_mut(&mut self) -> Option<&mut Experiment> {
        match &mut self.reference {
            Some(Reference::Saved(e)) => Some(e),
            _ => None,
        }
    }

    pub(super) fn series<'a>(&'a self, experiment: &'a Experiment) -> Vec<(&'a Experiment, u8)> {
        let mut series = presets(experiment);
        if let Some(saved) = self.saved_reference() {
            series.extend(presets(saved));
        }
        series
    }

    pub(crate) fn validate(&self, experiment: Option<&Experiment>) -> Result<(), &'static str> {
        let current = experiment.ok_or("a BD-rate selection without an experiment")?;
        if let Some(reference) = &self.reference {
            let (e, preset) = match reference {
                Reference::Current(preset) => (current, *preset),
                Reference::Saved(e) => {
                    e.validate()?;
                    if e.trials
                        .iter()
                        .any(|t| t.item.is_some() || t.preset != e.trials[0].preset)
                    {
                        return Err("a BD-rate reference with queue items or mixed presets");
                    }
                    (e.as_ref(), e.trials[0].preset)
                }
            };
            check_reference(e, preset)?;
        }
        let series = self.series(current);
        if self.method != rd::METHOD || self.anchor == self.test {
            return Err("an unknown BD-rate method or repeated series");
        }
        let count = |i: usize| {
            if series.len() == 1 && self.anchor == 0 && i == 1 && self.reference.is_some() {
                return Ok(0);
            }
            let &(e, preset) = series.get(i).ok_or("an unknown BD-rate series")?;
            Ok::<_, &'static str>(e.trials.iter().filter(|t| t.preset == preset).count())
        };
        if self.selected >= count(self.anchor)? + count(self.test)? {
            return Err("a BD-rate selection outside the trial table");
        }
        Ok(())
    }
}

fn check_reference(e: &Experiment, preset: u8) -> Result<(), &'static str> {
    let points = e
        .rd_points(preset)
        .map_err(|_| "a reference without complete native PSNR measurements")?;
    if !(1..=MAX_CRF_VALUES).contains(&points.len()) {
        return Err("a reference outside the trial limit");
    }
    Ok(())
}

impl Lab {
    pub(crate) fn reference(&self) -> Option<(&Experiment, u8)> {
        match self.curves.reference.as_ref()? {
            Reference::Current(preset) => Some((self.experiment()?, *preset)),
            Reference::Saved(e) => Some((e, e.trials.first()?.preset)),
        }
    }

    pub(crate) fn can_keep_anchor(&self) -> bool {
        !self.source_changed
            && self.curves.reference.is_none()
            && self
                .series()
                .get(self.curves.anchor)
                .is_some_and(|&(e, p)| check_reference(e, p).is_ok())
    }

    pub(crate) fn keep_anchor(&mut self) {
        if self.can_keep_anchor() {
            let preset = self.series()[self.curves.anchor].1;
            self.curves.reference = Some(Reference::Current(preset));
        }
    }

    pub(crate) fn clear_reference(&mut self) {
        if self.curves.reference.take().is_some() {
            let count = self.series().len();
            if self.curves.anchor >= count || self.curves.test >= count {
                self.curves = Selection::default();
            }
        }
    }

    pub(crate) fn start_experiment(&mut self, next: Experiment) {
        let reference = match self.curves.reference.take() {
            Some(Reference::Current(preset)) => self.experiment.take().map(|mut e| {
                e.trials.retain(|t| t.preset == preset);
                for t in &mut e.trials {
                    t.item = None;
                }
                // The estimate was for all presets in the old matrix.
                e.estimate = None;
                Reference::Saved(Box::new(e))
            }),
            saved => saved,
        };
        self.curves = if reference.is_some() {
            Selection {
                reference,
                anchor: presets(&next).len(),
                test: 0,
                ..Selection::default()
            }
        } else {
            Selection::default()
        };
        self.experiment = Some(next);
    }

    pub(crate) fn series(&self) -> Vec<(&Experiment, u8)> {
        self.experiment().map_or_default(|e| self.curves.series(e))
    }

    pub(crate) fn saved_curves(&self) -> Option<&Selection> {
        // The first point of the original pair needs no extra file fields.
        // Restoring that view also works in builds without the BD-rate tab.
        (self.curves.reference.is_some()
            || (self.curves != Selection::default() && self.series().len() >= 2))
            .then_some(&self.curves)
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
