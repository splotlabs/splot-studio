// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The size of a source and the removal of a lost worker's temporary file
//! answer later, from another thread: the state goes on meanwhile, and a
//! late answer that no longer counts changes nothing.

use studio_domain::job::WirePath;
use studio_domain::protocol::Event;

use super::{App, Files, Gate, convert, only_start, ready, rich, with_audio};
use crate::activity::{Changed, Input};
use crate::queue::{Ending, ItemState, PartialFate};
use crate::recovery;
use crate::state::{Effect, Intent, ProbeRequest};
use crate::testing::{Scratch, abs};
use crate::workspace::Workspace;

/// The one probe in `effects`.
fn only_probe(effects: &[Effect]) -> ProbeRequest {
    match effects
        .iter()
        .filter_map(|e| match e {
            Effect::Probe { request } => Some(request.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .as_slice()
    {
        [one] => one.clone(),
        other => unreachable!("expected one probe, got {other:?} in {effects:?}"),
    }
}

#[test]
fn a_size_answer_for_an_older_read_changes_nothing() {
    let mut app = App::new();
    let update = app.apply(Intent::FilesOpened(vec![abs("/m/trip.mp4")]));
    let first = only_probe(&update.effects);
    app.answer(update, with_audio);
    // The size is not read yet; the probe answered first.
    assert_eq!(app.state.items()[0].size(), None);
    // Another track: the file is read again, with its own size read.
    let second = only_probe(&app.apply(Intent::VideoTrackSelected(1)).effects);
    assert!(second.id > first.id);
    let before = app.state.clone();
    for stale in [first.id, second.id + 1] {
        let update = app.apply(Intent::SourceSizeRead {
            id: stale,
            size: Some(1),
        });
        assert_eq!(update.effects, []);
        assert_eq!(update.changed, Changed::Nothing);
        assert_eq!(app.state, before);
    }
    let update = app.apply(Intent::SourceSizeRead {
        id: second.id,
        size: Some(2048),
    });
    assert_eq!(update.changed, Changed::Phase);
    assert_eq!(update.effects, [], "a size checks no destination");
    assert_eq!(app.state.items()[0].size(), Some(2048));
    // The same answer again counts no more.
    let update = app.apply(Intent::SourceSizeRead {
        id: second.id,
        size: Some(1),
    });
    assert_eq!(update.changed, Changed::Nothing);
    assert_eq!(app.state.items()[0].size(), Some(2048));
    app.apply(Intent::ProbeAnswered {
        id: second.id,
        result: Ok(rich(1)),
    });
    assert_eq!(app.state.items()[0].size(), Some(2048));

    // A file removed while its size is read is not brought back.
    let third = only_probe(
        &app.apply(Intent::FilesOpened(vec![abs("/m/b.y4m")]))
            .effects,
    );
    app.apply(Intent::RowAction(1));
    assert_eq!(app.state.items().len(), 1);
    let update = app.apply(Intent::SourceSizeRead {
        id: third.id,
        size: Some(1),
    });
    assert_eq!(update.changed, Changed::Nothing);
    assert_eq!(app.state.items().len(), 1);
}

#[test]
fn intents_keep_working_while_a_cleanup_waits_and_its_late_answer_changes_nothing() {
    let scratch = Scratch::new("cleanup-waits");
    let mut app = App::new();
    let update = app.apply(Intent::FilesOpened(vec![scratch.path("a.y4m")]));
    app.answer(update, ready);
    let (id, _) = convert(&mut app);
    let partial = scratch.path(".a.ivf.Xy12Z9.partial");
    std::fs::write(&partial, b"half a movie").unwrap_or_else(|e| unreachable!("{e}"));
    app.event(
        id,
        Event::Working {
            partial: WirePath::from_path(&partial),
        },
    );
    let update = app.apply(Intent::Job {
        id,
        input: Input::WorkerEnded {
            detail: "signal: 9 (SIGKILL)".into(),
        },
    });
    let item = app.state.items()[0].id();
    let cleanup = update
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::CleanPartial {
                item: of,
                partial,
                destination,
            } if *of == item => Some((partial.clone(), destination.clone())),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("no cleanup in {update:?}"));
    assert_eq!(cleanup, (partial.clone(), scratch.path("a.ivf")));
    let (release, gate) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let (partial, destination) = cleanup;
        let disk = Gate {
            release: gate,
            released: std::cell::Cell::new(false),
            files: Files(vec![partial.clone()]),
        };
        recovery::remove_partial_on(&partial, &destination, &disk)
    });

    // Edits, workspace switches, Retry and Convert answer at once.
    for intent in [
        Intent::PresetEdited(3),
        Intent::WorkspaceRequested(Workspace::Analyze),
        Intent::WorkspaceRequested(Workspace::Encode),
        Intent::RowSelected(0),
    ] {
        let update = app.apply(intent.clone());
        assert_eq!(update.effects, [], "{intent:?}");
    }
    assert!(matches!(
        app.state.items()[0].ending(),
        Some(Ending::Lost {
            partial: PartialFate::Pending(_),
            ..
        })
    ));
    let update = app.apply(Intent::RowAction(0));
    app.answer(update, ready);
    assert_eq!(app.state.items()[0].state(), ItemState::Waiting);
    assert_eq!(app.state.settings().preset.get(), 3);
    let (_, job) = only_start(&app.apply(Intent::ConvertRequested).effects);
    assert_eq!(job.destination, WirePath::from_path(&scratch.path("a.ivf")));
    assert_eq!(app.state.items()[0].state(), ItemState::Running);
    assert!(!worker.is_finished(), "the disk has not answered");
    assert!(partial.is_file());

    let _ = release.send(());
    let fate = worker
        .join()
        .unwrap_or_else(|_| unreachable!("the cleanup"));
    assert_eq!(fate, PartialFate::Removed(partial.clone()));
    assert!(!partial.exists());
    // The new attempt replaced the lost one: the answer is not about it.
    let before = app.state.clone();
    let update = app.apply(Intent::PartialCleaned {
        item,
        partial,
        fate,
    });
    assert_eq!(update.effects, []);
    assert_eq!(update.changed, Changed::Nothing);
    assert_eq!(app.state, before);
}
