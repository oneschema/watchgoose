// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The root's task loop never awaits the library or the registry directly. Any work that
//! has to wait for them runs in a spawned task whose result comes back to the loop.
//! Messages that change `RootStatus` publish the update before replying.
// </llm-prose>

mod hashes;
mod imp;
mod states;

#[cfg(all(test, target_os = "linux"))]
pub(super) use imp::Look;
pub use imp::{End, RootActivity, RootActor};
pub(super) use imp::{Message, RETRY_DELAY, Reply, RootStatus};

#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests;
