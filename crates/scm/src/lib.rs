// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Finds files in a directory that differ from a commit in its Git or jj repository.
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod blocking;
mod command;
mod compare;
mod dot_git;
mod error;
mod hash;
mod id;
mod repository;
mod tree;

pub use command::LOCAL_VARIABLES;
pub use compare::{Comparer, Comparison, Differences};
pub use error::ScmError;
pub use id::{CommitId, InvalidRevision, Revision};
pub use repository::Repository;
