// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Answers the decision trace command of the inspect process.

use studio_domain::protocol::Event;
use studio_domain::trace::TraceAssociation;

/// Checks the sidecar of `job` against its files as they are now.
pub(super) fn associate(job: &TraceAssociation, cancelled: &dyn Fn() -> bool) -> Event {
    match crate::trace::associate(job, &crate::job::options_identity(), cancelled) {
        Ok(summary) => Event::TraceAssociated {
            summary: Box::new(summary),
        },
        Err(refusal) => Event::TraceRefused { refusal },
    }
}

#[cfg(test)]
mod tests;
