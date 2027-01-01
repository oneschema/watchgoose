// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Requests that change watches or triggers aren't answered until the state file records
//! the change or writing fails.
// </llm-prose>

mod imp;
pub(super) mod restoring;
mod triggers;

pub(super) use imp::{EndedWatches, Message, RegistryActor, Reply};
pub use imp::{IdleAnswer, Subscribers};
