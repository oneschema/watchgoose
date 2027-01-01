// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Glob matching with Watchman's rules.
//!
//! # Dotfiles
//!
//! Unless `include_dotfiles` is set, wildcards are restricted around a hidden name's
//! leading dot. A pattern element that matches one specific byte (such as `e` or `\*`) is
//! an _ordinary character_.
//!
//! - If the text starts with `.`, `*` and `**` can't match until an ordinary character
//!   has matched, except for a `*` directly before `/`.
//! - After `**/` or a `/` that doesn't follow `*`, matching a leading dot requires a
//!   literal `.`.
//! - After `**` or the `/` of `*/`, there is no restriction.
//!
//! Some results look wrong, such as `*[.]*` not matching `b.`, but Watchman gives them
//! too. See `dotfiles_are_hidden_like_in_watchman`.
// </llm-prose>

mod automaton;
mod pattern;

pub use automaton::{Automaton, SearchLimits};
pub use pattern::{InvalidPattern, Options, Pattern, Scope};
