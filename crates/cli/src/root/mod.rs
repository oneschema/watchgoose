// SPDX-License-Identifier: MPL-2.0

mod actor;
mod barrier;
mod comparisons;
mod cursors;
mod error;
mod evaluation;
mod guards;
mod imp;
mod journal;
mod queries;
mod snapshot;
mod status;
mod subscriber;
mod time_limit;
mod warning;

pub use actor::{End, RootActivity, RootActor};
pub use error::{EndCause, SyncError, WatchEnd, full_crawls_refused};
pub use evaluation::Unsent;
pub use guards::{AssertedState, Registration};
pub use imp::{
    CheckedBase, ClockOutput, QueryOutput, Readiness, RequestedSync, Root, count_paths,
    is_vcs_busy, moved,
};
#[cfg(all(test, target_os = "linux"))]
pub(crate) use imp::{TestHook, TestHooks};
pub use snapshot::Snapshot;
pub use status::no_watcher_info;
pub use subscriber::{RootEvent, SubscriberId};
pub use time_limit::TimeLimit;

#[cfg(all(test, target_os = "linux"))]
mod tests;
