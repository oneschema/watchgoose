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

mod bser;
mod build;
mod cli;
mod codec;
mod commands;
mod connection;
mod conversation;
mod conversions;
mod display;
mod environment;
mod error;
mod events;
mod heap;
mod json;
mod lock;
mod logging;
mod own_files;
mod paths;
mod pdu;
mod peer;
mod runtime;
mod server;
mod session;
mod system;
mod terminal;
mod utf8;
mod value;

pub use cli::main;
