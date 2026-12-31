// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The core of watchy, a file system watcher that answers "what changed since I last
//! asked?"
//!
//! Events can be lost or out of date, so watchy treats them only as _hints_ and stats or
//! lists the path to see what is there.
//!
//! [`store`] holds the view of the watched tree.
//!
//! See `docs/design.md` for watchy's guarantees to callers.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod errno;
pub mod path;
pub mod stat;
pub mod store;
pub mod wtf8;
