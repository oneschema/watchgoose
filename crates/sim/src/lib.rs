// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A simulated kernel and file system for testing `watchgoose-core`.
// </llm-prose>

pub mod check;
pub mod client;
pub mod dirs;
pub mod file_watch;
pub mod fs;
pub mod fsevents;
mod hidden;
pub mod inotify;
pub mod kqueue;
mod owed;
pub mod path;
pub mod platform;
pub mod ports;
pub mod windows;
pub mod world;
