// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Destination checks of the Encode files, each on its own thread: a slow
//! or network disk must not stop the window.

use std::collections::VecDeque;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use super::{Outcome, Route, Session};
use crate::engine::Delivery;
use crate::recovery::Disk;
use crate::state::{DestinationCheck, Intent};

impl Session {
    /// Destination checks read `disk` instead of the real file system.
    #[must_use]
    pub fn with_disk(mut self, disk: Arc<dyn Disk + Send + Sync>) -> Self {
        self.disk = disk;
        self
    }

    /// Runs check `id` on another thread. Its answer comes back on
    /// [`Route::Destinations`].
    pub(super) fn check_destinations(
        &self,
        id: u64,
        check: DestinationCheck,
        pending: &mut VecDeque<Intent>,
    ) {
        let post = Arc::clone(&self.post);
        let disk = Arc::clone(&self.disk);
        let spawned = thread::Builder::new()
            .name("destination-check".into())
            .spawn(move || {
                post(
                    Route::Destinations(id),
                    Delivery::Destinations(check.run(&*disk)),
                );
            });
        if let Err(error) = spawned {
            pending.push_back(Intent::DestinationsChecked {
                id,
                result: Err(format!("{error}.")),
            });
        }
    }

    /// The answer of check `id`.
    pub(super) fn destinations_checked(
        &mut self,
        id: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        let Delivery::Destinations(result) = delivery else {
            return Outcome::nothing();
        };
        self.dispatch(
            Intent::DestinationsChecked {
                id,
                result: Ok(result),
            },
            now,
        )
    }
}
