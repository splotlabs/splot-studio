// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Select the oldest format that preserves the queue and view. Reject newer fields on load.

use studio_domain::export::ExportFormat;

use super::{
    EXTERNAL_REFERENCE_VERSION, Journal, MISMATCH_BOOKMARK_VERSION, PRE_REFERENCE_VERSION,
    REDUCE_MOTION_VERSION, SAMPLE_OPERATION_VERSION, STAGE_EXPORT_VERSION, VMAF_METRICS_VERSION,
    external_metrics, vmaf_metrics,
};

/// Whether `value` holds a [`studio_domain::layers::LayerDecodeSelection`] of
/// one embedded layer. Many saved types hold a selection, so this reads the
/// serialized form. JSON escapes a quote in a text, so only the tag matches.
pub(crate) fn names_embedded_layer(value: &impl serde::Serialize) -> bool {
    serde_json::to_string(value).is_ok_and(|text| text.contains(r#""kind":"embedded_layer""#))
}

impl Journal {
    fn has_external_reference(&self) -> bool {
        self.view.has_external_reference() || self.earlier_metrics.iter().any(external_metrics)
    }

    fn has_vmaf_metrics(&self) -> bool {
        self.view.has_vmaf_metrics() || self.earlier_metrics.iter().any(vmaf_metrics)
    }

    fn export_version(&self) -> u32 {
        self.exports
            .rows()
            .iter()
            .map(|job| match job.request.format {
                ExportFormat::Benchmark { .. }
                    if job
                        .benchmark()
                        .is_some_and(|result| result.report_sha256.is_some()) =>
                {
                    36
                }
                ExportFormat::Benchmark { ref settings, .. } if settings.profile.is_some() => 35,
                ExportFormat::Benchmark { .. } => 34,
                ExportFormat::Reproducer { .. } => 33,
                ExportFormat::Extract { .. } => 32,
                ExportFormat::Stage { .. } => STAGE_EXPORT_VERSION,
                ExportFormat::Y4m { .. }
                | ExportFormat::Raw { .. }
                | ExportFormat::Hashes { .. } => 0,
            })
            .max()
            .unwrap_or_default()
    }

    pub(super) fn write_version(&self) -> u32 {
        let view = if names_embedded_layer(self) {
            37
        } else if self.view.investigation.has_canvases() {
            31
        } else if self.view.investigation.trace_pair.is_some() {
            30
        } else if self.view.curves.is_some() {
            29
        } else if self.view.investigation.has_operation() {
            SAMPLE_OPERATION_VERSION
        } else if self.reduce_motion.is_some() {
            REDUCE_MOTION_VERSION
        } else if self.has_vmaf_metrics() {
            VMAF_METRICS_VERSION
        } else if self.view.investigation.has_mismatch_bookmark() {
            MISMATCH_BOOKMARK_VERSION
        } else if self.has_external_reference() {
            EXTERNAL_REFERENCE_VERSION
        } else {
            PRE_REFERENCE_VERSION
        };
        view.max(self.export_version())
    }

    /// Refuses fields and variants introduced after a journal's declared format.
    /// For damaged data, keep the queue without the view when possible.
    /// A newer version stops the load before this check.
    pub(super) fn in_format(self, version: u32) -> serde_json::Result<Self> {
        if version < EXTERNAL_REFERENCE_VERSION && self.has_external_reference() {
            return Err(serde::de::Error::custom(
                "an external reference in a format that has none",
            ));
        }
        if version < MISMATCH_BOOKMARK_VERSION && self.view.investigation.has_mismatch_bookmark() {
            return Err(serde::de::Error::custom(
                "a first-difference bookmark in a format that has none",
            ));
        }
        if version < VMAF_METRICS_VERSION && self.has_vmaf_metrics() {
            return Err(serde::de::Error::custom(
                "a VMAF measurement in a format that has none",
            ));
        }
        if version < 37 && names_embedded_layer(&self) {
            return Err(serde::de::Error::custom(
                "A selection of one embedded layer requires journal version 37.",
            ));
        }
        let required = self.export_version();
        if version < required {
            return Err(serde::de::Error::custom(format!(
                "The export queue requires journal version {required} or later."
            )));
        }
        for bookmark in &self.view.investigation.bookmarks {
            if let crate::investigation::Target::Canvases { pair, .. } = &bookmark.target
                && (version < 31 || !pair.valid())
            {
                return Err(serde::de::Error::custom(
                    "A valid canvas bookmark requires journal version 31.",
                ));
            }
        }
        if let Some(pair) = &self.view.investigation.trace_pair {
            if version < 30 {
                return Err(serde::de::Error::custom(
                    "A trace pair requires journal version 30.",
                ));
            }
            pair.validate().map_err(serde::de::Error::custom)?;
        }
        if let Some(curves) = &self.view.curves {
            if version < 29 {
                return Err(serde::de::Error::custom(
                    "BD-rate requires journal version 29.",
                ));
            }
            curves
                .validate(self.view.experiment.as_ref())
                .map_err(serde::de::Error::custom)?;
        }
        if version < SAMPLE_OPERATION_VERSION && self.view.investigation.has_operation() {
            return Err(serde::de::Error::custom(
                "A sample operation requires journal version 28.",
            ));
        }
        if version < REDUCE_MOTION_VERSION && self.reduce_motion.is_some() {
            return Err(serde::de::Error::custom(
                "A reduce-motion preference requires journal version 27.",
            ));
        }
        Ok(self)
    }
}
