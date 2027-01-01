// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Single-file watching.
//!
//! `FileWatches` has no threads, timers, or channels of its own.
//!
//! - Reading the metadata of what the path leads to (its _target_) is a _look_. Its state
//!   never depends on events.
//! - An event saying the target was written is a _write event_.
//! - Any other event is a _hint_ that only causes a look.
// </llm-prose>

mod look;
mod settle;
mod watches;

pub use look::{FilePath, FileSys, LastLink, Look, LookPlan, Opened, Wanted, WantedName};
pub use watches::{
    Answer, DirectoryRule, EventRules, EventsLost, FileChange, FileClock, FileEvent,
    FileEventKind, FileKey, FileMistake, FileQueue, FileWatchId, FileWatches,
    LOOK_INTERVAL, Notice, Observation, Registered, Rules, StartedLook, TargetState,
    Turn,
};
