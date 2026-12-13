// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A path-free selection in the verified comparison. No saved field or
//! block value is trusted on reload.

use serde::{Deserialize, Serialize};
use studio_domain::blocks::BlockRect;
use studio_domain::compare::headers::{HEADER_SCHEMA, HeaderRole};
use studio_domain::compare::regions::RegionKind;
use studio_domain::compare::{Position, Side};
use studio_domain::preview::SamplePlane;

/// Work requested from the AV2 inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Compare a header role on this output.
    Header(HeaderRole),
    /// Compare coding or transform regions around the selected sample.
    Region(RegionKind, bool),
    /// Move to the next or previous observation.
    Step(bool),
    /// Compare the selected transform grids.
    Cells,
    /// Select the visible intersection in the picture viewer.
    Locate,
    /// Open the syntax byte or output picture of this side.
    Analyze(Side, bool),
    /// Stop the active inspection.
    Stop,
}

/// Geometry to replay on a matched output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Area {
    pub rect: BlockRect,
    pub plane: SamplePlane,
    pub transforms: bool,
    pub point_only: bool,
}

/// Selection in one comparison, valid only with its saved identity and position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub(crate) schema: u16,
    pub(crate) position: Position,
    pub(crate) role: HeaderRole,
    pub(crate) area: Option<Area>,
    pub(crate) first: u32,
    pub(crate) row: u32,
    pub(crate) cells: bool,
}

impl Selection {
    pub(crate) fn new(position: Position, role: HeaderRole, area: Option<Area>) -> Self {
        Self {
            schema: HEADER_SCHEMA,
            position,
            role,
            area,
            first: 0,
            row: 0,
            cells: false,
        }
    }

    pub(crate) fn valid(self) -> bool {
        self.schema == HEADER_SCHEMA
            && (self.position.a.is_some() || self.position.b.is_some())
            && self.first.checked_add(self.row).is_some()
            && match self.area {
                None => !self.cells,
                Some(area) => {
                    self.role == HeaderRole::Coded
                        && self.first == 0
                        && self.position.is_matched()
                        && area.rect.is_valid()
                        && (!area.point_only || (area.rect.width == 1 && area.rect.height == 1))
                        && area.rect.width <= 64
                        && area.rect.height <= 64
                        && (!self.cells || area.transforms)
                }
            }
    }
}
