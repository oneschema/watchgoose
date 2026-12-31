// SPDX-License-Identifier: MPL-2.0

use std::{
    mem,
    sync::{Arc, Condvar, Mutex, MutexGuard},
};
use watchy::{HiddenPaths, Ignore, IgnoreRules};

// <llm-prose>
/// Lets tests pause a sync by blocking inside a `HiddenPaths` callback, which the library
/// calls for each new path a sync finds.
// </llm-prose>
#[derive(Debug, Default)]
pub(crate) struct SyncGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl SyncGate {
    // <llm-prose>
    /// Blocks the next sync that finds a new path until `HeldSyncs` is dropped.
    ///
    /// Drop it before anything that waits for a sync to finish, like ending the watch, or
    /// the test will block forever.
    // </llm-prose>
    pub(crate) fn close(gate: &Arc<Self>) -> HeldSyncs {
        gate.state().is_closed = true;
        HeldSyncs(gate.clone())
    }

    pub(crate) fn add_to(self: Arc<Self>, rules: IgnoreRules) -> Ignore {
        Ignore::Function(HiddenPaths::new(move |path| {
            // <llm-prose>
            // Opening a watch also calls this callback for the root before any sync
            // starts.
            // </llm-prose>
            if !path.is_root() {
                self.pass();
            }
            rules.visibility(path)
        }))
    }

    fn pass(&self) {
        let mut state = self.state();
        while state.is_closed && !mem::take(&mut state.lets_one_through) {
            state.is_sync_waiting = true;
            self.changed.notify_all();
            state = self.changed.wait(state).expect("no thread panicked with this lock");
        }
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().expect("no thread panicked with this lock")
    }
}

#[derive(Debug, Default)]
struct GateState {
    is_closed: bool,
    is_sync_waiting: bool,
    lets_one_through: bool,
}

#[derive(Debug)]
pub(crate) struct HeldSyncs(Arc<SyncGate>);

impl HeldSyncs {
    pub(crate) fn wait_for_sync(&self) {
        let mut state = self.0.state();
        while !state.is_sync_waiting {
            state =
                self.0.changed.wait(state).expect("no thread panicked with this lock");
        }
    }

    // <llm-prose>
    /// Resumes the paused sync and waits until another new path blocks a sync.
    // </llm-prose>
    pub(crate) fn wait_for_next_sync(&self) {
        let mut state = self.0.state();
        state.is_sync_waiting = false;
        state.lets_one_through = true;
        drop(state);
        self.0.changed.notify_all();
        self.wait_for_sync();
    }
}

impl Drop for HeldSyncs {
    fn drop(&mut self) {
        *self.0.state() = GateState::default();
        self.0.changed.notify_all();
    }
}
