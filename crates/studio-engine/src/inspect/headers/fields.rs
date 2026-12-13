// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Join bounded parser observations by scope and name, never by event number.

use std::collections::BTreeMap;

use studio_domain::analysis::MAX_PAGE_ELEMENTS;
use studio_domain::compare::headers::{
    FieldFact, FieldRelation, FieldScope, HeaderField, HeaderMatch,
};
use studio_domain::protocol::MAX_MESSAGE_BYTES;
use studio_domain::syntax::{SYNTAX_SCHEMA, SyntaxEvent, SyntaxStatus, SyntaxValue};

use super::{Observed, Refusal, cancelled, invalid};
use crate::inspect::document::evidence::page_with_budget;

type Fields = BTreeMap<(Vec<FieldScope>, String), [Option<FieldFact>; 2]>;

fn collect(
    fields: &mut Fields,
    trace: &Observed,
    side: usize,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Refusal> {
    let summary = &trace.0.syntax;
    let mut complete = summary.status == SyntaxStatus::Parsed
        && summary.error.is_none()
        && !summary.elements_truncated
        && !summary.depth_truncated
        && summary.retained_events == trace.1.len() as u64;
    let mut scope = Vec::new();
    for event in &trace.1 {
        if stop() {
            return Err(cancelled());
        }
        let (name, fact) = match event {
            SyntaxEvent::Structure { name, .. } => {
                scope.push(FieldScope::Structure(name.clone()));
                continue;
            }
            SyntaxEvent::LoopItem { name, index } => {
                scope.push(FieldScope::Item(name.clone(), *index));
                continue;
            }
            SyntaxEvent::Condition { condition, taken } => {
                scope.push(FieldScope::Branch(condition.clone(), *taken));
                continue;
            }
            SyntaxEvent::ExitScope => {
                if scope.pop().is_none() {
                    return Ok(false);
                }
                continue;
            }
            // The context of later events is no longer reliable.
            SyntaxEvent::UnknownScope | SyntaxEvent::UnknownEvent => return Ok(false),
            SyntaxEvent::Signaled {
                name,
                descriptor,
                value,
                span,
            } => (name, FieldFact::Signaled(descriptor.clone(), *value, *span)),
            SyntaxEvent::Absent {
                name,
                condition,
                inferred,
            } => (name, FieldFact::Absent(condition.clone(), *inferred)),
        };
        let slot = &mut fields.entry((scope.clone(), name.clone())).or_default()[side];
        if slot.is_some() {
            complete = false;
            *slot = Some(FieldFact::Ambiguous);
        } else {
            *slot = Some(fact);
        }
    }
    Ok(complete && scope.is_empty())
}

fn opaque(fact: &FieldFact) -> bool {
    matches!(
        fact,
        FieldFact::Signaled(_, SyntaxValue::Bytes(_) | SyntaxValue::Unavailable, _)
            | FieldFact::Absent(_, Some(SyntaxValue::Bytes(_) | SyntaxValue::Unavailable))
    )
}

fn relation(pair: &[Option<FieldFact>; 2], complete: [bool; 2], moved: bool) -> FieldRelation {
    use FieldFact::{Absent, Ambiguous, Signaled};
    use FieldRelation::{Changed, Moved, OnlyA, OnlyB, Same, Unknown};
    let [a, b] = pair;
    if matches!(a, Some(Ambiguous)) || matches!(b, Some(Ambiguous)) {
        return FieldRelation::Ambiguous;
    }
    if pair.iter().flatten().any(opaque) {
        return Unknown;
    }
    match (a, b) {
        (Some(_), None) if complete[1] => OnlyA,
        (None, Some(_)) if complete[0] => OnlyB,
        (Some(Signaled(da, va, sa)), Some(Signaled(db, vb, sb))) if da == db && va == vb => {
            if moved || sa != sb { Moved } else { Same }
        }
        (Some(Absent(ca, va)), Some(Absent(cb, vb))) if ca == cb && va == vb => {
            if moved {
                Moved
            } else {
                Same
            }
        }
        (Some(_), Some(_)) => Changed,
        _ => Unknown,
    }
}

pub(super) fn compare(
    a: &Observed,
    b: &Observed,
    first: u32,
    stop: &dyn Fn() -> bool,
) -> Result<HeaderMatch, Refusal> {
    if a.0.syntax.schema_version != SYNTAX_SCHEMA
        || b.0.syntax.schema_version != SYNTAX_SCHEMA
        || a.0.syntax.spec_revision != b.0.syntax.spec_revision
    {
        return Err(invalid(
            "The syntax schemas or specification revisions differ.",
        ));
    }
    let mut fields = Fields::new();
    let coverage = [
        collect(&mut fields, a, 0, stop)?,
        collect(&mut fields, b, 1, stop)?,
    ];
    let moved = a.0.obu.header.offset != b.0.obu.header.offset;
    let mut complete = coverage == [true, true] && !fields.is_empty();
    let mut rows = Vec::with_capacity(fields.len());
    for ((scope, name), pair) in fields {
        if stop() {
            return Err(cancelled());
        }
        let relation = relation(&pair, coverage, moved);
        if matches!(relation, FieldRelation::Unknown | FieldRelation::Ambiguous) {
            complete = false;
        }
        let [a, b] = pair;
        rows.push(HeaderField {
            scope,
            name,
            a,
            b,
            relation,
        });
    }
    // Reserve room for both OBU locations, coverage summaries and scan keys.
    let page = page_with_budget(
        &rows,
        u64::from(first),
        MAX_PAGE_ELEMENTS,
        MAX_MESSAGE_BYTES as usize / 2,
    )?;
    Ok(HeaderMatch::Matched {
        complete,
        total: u32::try_from(page.total).map_err(|_| invalid("The field count is too large."))?,
        fields: page.entries,
    })
}
