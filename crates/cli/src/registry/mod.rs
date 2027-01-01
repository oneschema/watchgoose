// SPDX-License-Identifier: MPL-2.0

mod actor;
mod imp;
mod saver;
mod state_file;
mod usage;

pub use actor::{IdleAnswer, Subscribers};
pub use imp::{
    DaemonExiting, Disposition, IfNotWatched, ListedRoot, Project, Registry, Resolved,
    RootInUse, WatchKey,
};
pub use state_file::{
    NewerState, ReadStateFile, SavedPath, SavedPaths, StateFile, StateLock,
};

#[cfg(test)]
pub(crate) mod testing;

#[cfg(all(test, target_os = "linux"))]
mod tests;
