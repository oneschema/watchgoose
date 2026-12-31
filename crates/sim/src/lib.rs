// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A simulated kernel and file system for testing `watchy-core`.
// </llm-prose>

pub mod check;
pub mod dirs;
pub mod fs;
mod hidden;
pub mod inotify;
mod owed;
pub mod path;
pub mod platform;
pub mod ports;
pub mod world;
