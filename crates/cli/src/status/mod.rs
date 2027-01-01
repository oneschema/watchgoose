// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Status commands that report on the daemon, a root, or a path.
//!
//! They never watch a root, start a sync, or wait for one. Apart from reading snapshots,
//! they also look at the file system, with a one-second time limit each:
//!
//! - `RootCheck` opens the root's directory.
//! - `root-status` and `path-status` resolve the client's path.
//! - `path-status` also looks at the path on disk.
// </llm-prose>

pub mod config;
mod daemon;
mod lookup;
mod path;
mod root;
mod spelling;

#[cfg(all(test, target_os = "linux"))]
mod tests;

pub use daemon::daemon_status;
pub use path::path_status;
pub use root::root_status;
