// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! System call backends for gander on Linux, macOS, illumos, and Windows.
//!
//! Gander's core logic lives in `watchgoose-core`, which reaches the kernel only through
//! traits. This crate implements those traits with real system calls, while
//! `watchgoose-sim` implements them with a simulated kernel for tests.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod absolute;
#[cfg(unix)]
mod backend;
#[cfg(target_os = "macos")]
mod bulk;
mod case;
#[cfg(unix)]
mod convert;
#[cfg(unix)]
mod file;
mod file_system;
pub mod file_watch;
#[cfg(any(target_os = "illumos", target_os = "macos"))]
mod fs_type;
#[cfg(target_os = "illumos")]
pub mod illumos;
#[cfg(target_os = "illumos")]
mod kernel_memory;
#[cfg(target_os = "macos")]
pub mod kqueue;
#[cfg(unix)]
mod link;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(unix)]
mod no_requests;
mod open_files;
mod regular_file;
#[cfg(any(windows, test))]
mod requests;
mod root;
#[cfg(not(target_os = "linux"))]
mod same_mounts;
#[cfg(unix)]
pub mod socket;
#[cfg(not(any(
    target_os = "illumos",
    target_os = "linux",
    target_os = "macos",
    windows
)))]
mod unsupported;
#[cfg(target_os = "macos")]
mod wake;
#[cfg(unix)]
mod walk;
#[cfg(windows)]
pub mod windows;

pub use absolute::{absolute, names_a_directory};
#[cfg(unix)]
pub use backend::{Backend, EventSource, NativePlatform, SourceKind, has_events};
pub use case::CaseSensitivity;
#[cfg(unix)]
pub use convert::{os_errno, stat_file, stat_of_metadata};
#[cfg(unix)]
pub use file::{open_file, stat_path};
pub use file_system::DirFileSystem;
#[cfg(unix)]
pub use link::Link;
#[cfg(target_os = "linux")]
pub use linux::mount_points_below;
#[cfg(unix)]
pub use no_requests::{LatePackets, RequestMemory, lost_request_blocks, request_memory};
pub use open_files::{max_files_per_process, open_file_limits};
pub use regular_file::{open_regular_file, read_regular_file};
pub use root::{EventReach, LOST_REQUEST_LIMIT, OpenError, ResolvedRoot};
#[cfg(not(target_os = "linux"))]
pub use same_mounts::mount_points_below;
#[cfg(windows)]
pub use windows::{
    Backend, EventSource, LatePackets, Link, NativePlatform, RequestMemory,
    lost_request_blocks, open_file, os_errno, request_memory, stat_file, stat_path,
};
