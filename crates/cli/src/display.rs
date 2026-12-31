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
pub mod human;
pub mod page;
pub mod printable;
pub mod theme;
pub mod time;

#[cfg(all(test, target_os = "linux"))]
mod tests;
