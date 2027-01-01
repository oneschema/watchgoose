// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Checks whether each failed barrier had a real cause.
//!
//! A failed barrier triggers a crawl, which leaves the view right no matter what else
//! went wrong. A platform that fails needlessly would otherwise hide its other bugs.
// </llm-prose>

use crate::world::World;
use std::collections::BTreeSet;
use watchgoose_core::{
    errno::Errno,
    platform::{Barrier, LossReason},
    ports::FailedAllocations,
};

#[derive(Clone, Debug, Default)]
pub(super) struct Losses {
    explained_overflows: usize,
    // <llm-prose>
    /// Errors from the previous barrier. On illumos, if gander couldn't tell whether
    /// events were lost, the next barrier fails with the same error.
    // </llm-prose>
    last_errors: BTreeSet<Errno>,
    // <llm-prose>
    /// On Windows, a dead watch keeps failing with one of these until gander reopens the
    /// root.
    // </llm-prose>
    since_open: BTreeSet<Errno>,
    pub(super) unexplained: Option<LossReason>,
}

impl Losses {
    pub(super) fn note_root<T>(&mut self, root: &Result<T, Errno>) {
        match root {
            Ok(_) => self.since_open.clear(),
            Err(error) => {
                self.since_open.insert(*error);
            }
        }
    }

    pub(super) fn note_barrier(
        &mut self,
        world: &World,
        before: KernelState,
        barrier: Barrier,
    ) {
        let now = KernelState::new(world);
        let faults = &world.injected[before.faults..];
        let is_explained = match barrier {
            Ok(()) => true,
            Err(LossReason::EventsDropped) => {
                now.overflows_read > self.explained_overflows
            }
            Err(LossReason::TimedOut) => now.time_outs > before.time_outs,
            Err(LossReason::OutOfMemory) => {
                now.known_allocation_failures != before.known_allocation_failures
            }
            Err(LossReason::LossUnknown(_)) => {
                !faults.is_empty()
                    || !world.ports.has_counter
                    || !world.ports.has_mount_table
            }
            Err(LossReason::SystemCall(error)) => {
                !faults.is_empty()
                    || now.refused_descriptors > before.refused_descriptors
                    || self.since_open.contains(&error)
                    || self.last_errors.contains(&error)
                    || world.windows.has_deleted_root(&world.fs)
            }
            // <llm-prose>
            // The simulated kernels never generate enough events for `TooManyEvents`, and
            // the engine reports `TooManyPaths`, not a platform.
            // </llm-prose>
            Err(LossReason::TooManyEvents | LossReason::TooManyPaths) => false,
        };
        if let Err(reason) = barrier
            && !is_explained
        {
            self.unexplained = Some(reason);
        }
        self.last_errors.clear();
        match barrier {
            Err(LossReason::EventsDropped) => {
                self.explained_overflows = now.overflows_read;
            }
            Err(LossReason::LossUnknown(error)) => {
                self.last_errors.insert(error);
            }
            Err(LossReason::SystemCall(error)) => {
                self.since_open.insert(error);
                self.last_errors.extend(faults);
            }
            Err(
                LossReason::TimedOut
                | LossReason::OutOfMemory
                | LossReason::TooManyEvents
                | LossReason::TooManyPaths,
            )
            | Ok(()) => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct KernelState {
    overflows_read: usize,
    time_outs: usize,
    refused_descriptors: usize,
    known_allocation_failures: FailedAllocations,
    faults: usize,
}

impl KernelState {
    pub(super) fn new(world: &World) -> Self {
        Self {
            overflows_read: world.overflows_read,
            time_outs: world.fsevents.time_outs,
            refused_descriptors: world.refused_descriptors.get(),
            known_allocation_failures: world.ports.seen_failures,
            faults: world.injected.len(),
        }
    }
}
