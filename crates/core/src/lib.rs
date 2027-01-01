// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The core of gander, a file system watcher that answers "what changed since I last
//! asked?"
//!
//! Events can be lost or out of date, so gander treats them only as _hints_ and stats or
//! lists the path to see what is there.
//!
//! - [`engine`] updates the view of the watched tree, and [`store`] holds it.
//! - [`inotify`] (Linux), [`ports`] (illumos), [`fsevents`] (macOS, with [`kqueue`]), and
//!   [`windows`] implement [`platform::Platform`].
//! - `watchgoose-sys` implements traits such as [`dirs::DirSys`] with system calls, and
//!   `watchgoose-sim` uses a simulated kernel.
//!
//! See `docs/design.md` for gander's guarantees to callers.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod clock;
pub mod directory_fds;
pub mod dirs;
pub mod engine;
pub mod errno;
pub mod file_watch;
pub mod fsevents;
pub mod full_crawls;
pub mod inotify;
pub mod inotify_wire;
pub mod kqueue;
pub mod path;
pub mod platform;
pub mod ports;
pub mod stat;
pub mod store;
pub mod uncovered;
pub mod windows;
pub mod wtf8;
