// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Status commands that report on the daemon or a root.
//!
//! They never watch a root, start a sync, or wait for one. Apart from reading snapshots,
//! they also look at the file system, with a one-second time limit each:
//!
//! - `RootCheck` opens the root's directory.
//! - `root-status` resolves the client's path.
// </llm-prose>

pub mod config;
mod daemon;
mod lookup;
mod root;

#[cfg(all(test, target_os = "linux"))]
mod tests;

pub use daemon::daemon_status;
pub use root::root_status;
