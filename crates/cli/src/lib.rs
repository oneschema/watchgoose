// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The watchgoose daemon and command-line tool. The daemon speaks Watchman's protocol so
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
mod caller;
mod cli;
mod clock;
mod codec;
mod commands;
mod config;
mod connection;
mod content;
mod conversation;
mod conversions;
mod display;
mod doctor;
mod environment;
mod error;
mod events;
mod expr;
mod fields;
mod file;
mod filename;
mod filesystem;
mod glob;
mod heap;
mod held;
#[cfg(test)]
mod inspect;
mod json;
mod lock;
mod logging;
mod lost_requests;
mod names;
mod native;
mod old_config;
mod own_files;
mod paths;
mod pcre;
mod pdu;
mod peer;
mod protocol;
mod query;
mod registry;
mod root;
mod rows;
mod runtime;
mod search;
mod server;
mod session;
mod states;
mod status;
#[cfg(test)]
mod sync_gate;
mod sysctl;
mod system;
mod terminal;
mod trigger;
mod user_config;
mod utf8;
mod value;
mod wildmatch;

pub use cli::main;
