// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The watchy daemon and command-line tool. The daemon speaks Watchman's protocol so
//! programs written for Watchman work with it.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
// <llm-prose>
// Most daemon tests run only on Linux, leaving their test helpers unused on other
// systems.
// </llm-prose>
#![cfg_attr(all(test, not(target_os = "linux")), expect(dead_code))]

pub mod bser;
pub mod codec;
pub mod json;
pub mod pdu;
pub mod utf8;
pub mod value;
