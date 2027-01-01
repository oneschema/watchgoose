// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Formats status output for people.
//!
//! Nothing here queries the daemon, the system clock, or the terminal. Everything the
//! output depends on comes from [`page::Options`].
// </llm-prose>

pub mod answers;
pub mod build;
pub mod command_line;
pub mod daemon_status;
pub mod doctor;
pub mod human;
mod loss;
pub mod metadata;
pub mod overview;
pub mod page;
pub mod path_status;
pub mod printable;
pub mod reason;
pub mod root_status;
pub mod theme;
pub mod time;
pub mod triggers;
pub mod uncovered;
mod verdict;

#[cfg(all(test, target_os = "linux"))]
mod tests;
