// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Outstanding file dialogs and file or option tasks. Studio owns one
//! session per process. Track work independently of the visible request,
//! since the user can dismiss a dialog or invalidate a running task.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{Builder, JoinHandle};

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn busy() -> bool {
    ACTIVE.load(Ordering::Acquire) != 0
}

struct Ticket;

impl Drop for Ticket {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Release);
    }
}

struct Task(Option<Ticket>);

impl Task {
    fn start() -> Self {
        ACTIVE.fetch_add(1, Ordering::Relaxed);
        Self(Some(Ticket))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        // Process a task's posted result before it stops counting as busy.
        // On a platform without an event loop, dropping the closure releases
        // the ticket.
        let ticket = self.0.take();
        let _ = slint::invoke_from_event_loop(move || {
            drop(ticket);
            crate::controller::file_task_changed();
        });
    }
}

pub(crate) fn spawn_local(
    future: impl Future<Output = ()> + 'static,
) -> Result<slint::JoinHandle<()>, slint::EventLoopError> {
    let task = Task::start();
    let result = slint::spawn_local(async move {
        future.await;
        drop(task);
    });
    let _ = slint::invoke_from_event_loop(crate::controller::file_task_changed);
    result
}

pub(crate) struct Thread(Builder);

pub(crate) fn thread() -> Thread {
    Thread(Builder::new())
}

impl Thread {
    pub(crate) fn name(self, name: String) -> Self {
        Self(self.0.name(name))
    }

    pub(crate) fn spawn<T: Send + 'static>(
        self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<JoinHandle<T>> {
        let task = Task::start();
        let _ = slint::invoke_from_event_loop(crate::controller::file_task_changed);
        self.0.spawn(move || {
            let result = f();
            drop(task);
            result
        })
    }
}
