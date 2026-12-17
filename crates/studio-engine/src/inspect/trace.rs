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

use studio_domain::trace::pair::{PairQuery, PairRequest, Read};

use crate::trace::{Decisions, Pair};

pub(super) enum Attachment {
    Single(Box<Decisions>),
    Paired(Box<Pair>),
}

/// Checks the sidecar of `job` against its files as they are now, and keeps
/// its records in `attached` when it matches.
pub(super) fn associate(
    job: &TraceAssociation,
    attached: &mut Option<Attachment>,
    cancelled: &dyn Fn() -> bool,
) -> Event {
    *attached = None;
    match crate::trace::attach(job, &crate::job::options_identity(), cancelled) {
        Ok(decisions) => {
            let summary = Box::new(decisions.summary.clone());
            *attached = Some(Attachment::Single(Box::new(decisions)));
            Event::TraceAssociated { summary }
        }
        Err(refusal) => Event::TraceRefused { refusal },
    }
}

/// Answers `query` from the attached trace.
pub(super) fn read(attached: Option<&Attachment>, query: &TraceQuery) -> Event {
    let Some(Attachment::Single(decisions)) = attached else {
        return super::refusal(
            ErrorCode::WrongState,
            "This process has no attached decision trace.",
        );
    };
    browse(decisions, query)
}

fn browse(decisions: &Decisions, query: &TraceQuery) -> Event {
    match decisions.read(query) {
        Ok(page) => Event::TracePage {
            page: Box::new(page),
        },
        Err(message) => super::refusal(ErrorCode::Malformed, message),
    }
}

pub(super) fn pair(
    request: &PairRequest,
    attached: &mut Option<Attachment>,
    cancelled: &dyn Fn() -> bool,
) -> Event {
    *attached = None;
    match Pair::attach(request, cancelled) {
        Ok(pair) => {
            let summary = Box::new(pair.summary.clone());
            *attached = Some(Attachment::Paired(Box::new(pair)));
            Event::TracePaired { summary }
        }
        Err(refusal) => Event::TraceRefused { refusal },
    }
}

pub(super) fn read_pair(
    attached: &mut Option<Attachment>,
    query: PairQuery,
    cancelled: &dyn Fn() -> bool,
) -> Event {
    let pair = match attached {
        Some(Attachment::Paired(pair)) if pair.summary.id == query.id => pair,
        _ => return super::refusal(ErrorCode::WrongState, "This trace pair is not attached."),
    };
    let answer = pair.verify(cancelled).and_then(|()| {
        let (source, target) = pair.sides(query.side);
        let event = match query.read {
            Read::Browse { query } => browse(source, &query),
            Read::Around {
                superblock,
                filter,
                event,
            } => match source.around(superblock, filter, event, cancelled) {
                Ok(page) => Event::TracePage {
                    page: Box::new(page),
                },
                Err(message) => super::refusal(ErrorCode::Malformed, message),
            },
            Read::History {
                display_index,
                first,
                count,
            } => match source.history(display_index, first, count, cancelled) {
                Ok(page) => Event::TracePage {
                    page: Box::new(page),
                },
                Err(message) => super::refusal(ErrorCode::Malformed, message),
            },
            Read::Match { .. } => {
                match source.match_record(target, query, pair.summary.picture, cancelled) {
                    Ok(page) => Event::TraceMatches {
                        page: Box::new(page),
                    },
                    Err(message) => super::refusal(ErrorCode::Malformed, message),
                }
            }
        };
        pair.verify(cancelled)?;
        Ok(event)
    });
    answer.unwrap_or_else(|refusal| {
        *attached = None;
        Event::TraceRefused { refusal }
    })
}

#[cfg(test)]
mod tests;
