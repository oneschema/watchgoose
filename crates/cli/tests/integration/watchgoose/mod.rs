// SPDX-License-Identifier: MPL-2.0

mod command_lines;
mod daemon;
mod imp;
mod output;
mod service;
mod stop;
mod strange_daemons;
mod style;
mod watches;

pub use imp::{answer, error, own_build, parse, start_in_foreground, text, utf8};
