// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Answers the decision trace commands of the inspect process.
//!
//! The process keeps the last trace that it attached. A new association
//! replaces it, also when the new one is refused. A read without an attached
//! trace is refused.

use studio_domain::protocol::{ErrorCode, Event};
use studio_domain::trace::TraceAssociation;
use studio_domain::trace::query::TraceQuery;

use crate::trace::Decisions;

/// Checks the sidecar of `job` against its files as they are now, and keeps
/// its records in `attached` when it matches.
pub(super) fn associate(
    job: &TraceAssociation,
    attached: &mut Option<Decisions>,
    cancelled: &dyn Fn() -> bool,
) -> Event {
    *attached = None;
    match crate::trace::attach(job, &crate::job::options_identity(), cancelled) {
        Ok(decisions) => {
            let summary = Box::new(decisions.summary.clone());
            *attached = Some(decisions);
            Event::TraceAssociated { summary }
        }
        Err(refusal) => Event::TraceRefused { refusal },
    }
}

/// Answers `query` from the attached trace.
pub(super) fn read(attached: Option<&Decisions>, query: &TraceQuery) -> Event {
    let Some(decisions) = attached else {
        return super::refusal(
            ErrorCode::WrongState,
            "This process has no attached decision trace.",
        );
    };
    match decisions.read(query) {
        Ok(page) => Event::TracePage {
            page: Box::new(page),
        },
        Err(message) => super::refusal(ErrorCode::Malformed, message),
    }
}

#[cfg(test)]
mod tests;
