// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Implements `watchgoose doctor` in three stages.
//!
//! 1. `collect` gathers facts.
//! 2. `checks` evaluates those facts to find problems, kept separate so tests can supply
//!    synthetic facts.
//! 3. `problem` defines each problem's severity, description, and fix.
// </llm-prose>

pub mod answer;
mod checks;
mod collect;
mod examination;
pub mod facts;
pub mod fix;
#[cfg(target_os = "linux")]
mod inotify;
pub mod problem;
#[cfg(target_os = "linux")]
mod processes;
pub mod programs;
pub mod report;
pub mod restart;

pub use collect::within;
pub use examination::{Examination, LookLimits};
