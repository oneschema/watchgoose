// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Converts between the library's types and protocol messages for the daemon and client.
//! This module is hidden from the docs because it isn't a public API.
// </llm-prose>

mod convert;
#[cfg(test)]
mod tests;

pub use convert::{BadMessage, Wire, error_from_message, error_to_message};
