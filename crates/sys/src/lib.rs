// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! System call backends for watchy on Linux.
//!
//! Watchy's core logic lives in `watchy-core`, which reaches the kernel only through
//! traits. This crate implements those traits with real system calls, while `watchy-sim`
//! implements them with a simulated kernel for tests.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

#[cfg(not(target_os = "linux"))]
compile_error!("watchy-sys builds on Linux");

mod absolute;
#[cfg(unix)]
mod backend;
#[cfg(unix)]
mod convert;
#[cfg(unix)]
mod file;
pub mod file_watch;
#[cfg(unix)]
mod link;
#[cfg(target_os = "linux")]
pub mod linux;
mod regular_file;
mod root;
#[cfg(unix)]
mod walk;

pub use absolute::{absolute, names_a_directory};
#[cfg(unix)]
pub use backend::{Backend, EventSource, NativePlatform, SourceKind, has_events};
#[cfg(unix)]
pub use convert::{os_errno, stat_file, stat_of_metadata};
#[cfg(unix)]
pub use file::{open_file, stat_path};
#[cfg(unix)]
pub use link::Link;
#[cfg(target_os = "linux")]
pub use linux::mount_points_below;
pub use regular_file::{open_regular_file, read_regular_file};
pub use root::{OpenError, ResolvedRoot};
