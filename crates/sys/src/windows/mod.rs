// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! File stats, directory listings, and error mapping on Windows.
//!
//! Every lookup closes its handles before returning, because on Windows an open handle on
//! a file prevents renaming any directory above it.
// </llm-prose>

mod backend;
mod file;
mod imp;
mod journal;
pub(crate) mod nt;
pub mod security;
mod watch;

pub use backend::{Backend, EventSource, NativePlatform};
pub use file::{Link, open_file, stat_path};
pub(crate) use imp::{errno, errno_of, now};
pub use imp::{list, os_errno, stat, stat_file};
pub use watch::{
    LatePackets, NativeWindows, RequestMemory, lost_request_blocks, request_memory,
};
