// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Runs gander against the simulated file system and checks promises P1 to P5 from
//! `docs/design.md`.
//!
//! The `check_...` functions here verify gander and aren't the background checks of
//! `SyncMode::Check`.
// </llm-prose>

mod associations;
mod callers;
mod checker;
mod clients;
pub mod coverage;
mod links;
mod looks;
mod losses;
mod notes;
pub mod observed;
pub mod seen;
mod watches;
mod windows;

pub use checker::{Checker, SavedRun};
