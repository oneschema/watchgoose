// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Keeps watchy's view of a watched directory (the _root_) up to date in a `Store`.
//!
//! Events can arrive out of date, so the engine treats them only as _hints_ that a path
//! may have changed, then stats or lists the path.
//!
//! Each update is a _sync_. Every sync increments the sync number (the _tick_) by one,
//! even if the sync fails, and records any changes under that number. Normally a sync
//! starts with a _barrier_ to collect events for earlier changes. Reading the whole tree
//! is a _crawl_. A path is _uncovered_ if events don't report every change to it, such as
//! on NFS.
// </llm-prose>

mod changed_dirs;
mod mistake;
mod spellings;
mod sync;
#[cfg(test)]
mod tests;
mod unlisted;
mod work;

pub use mistake::EngineMistake;
pub use sync::{
    CrawlReason, Difference, Engine, Limits, LostEvents, PreparedSync, RootUnavailable,
    SyncMode,
};
