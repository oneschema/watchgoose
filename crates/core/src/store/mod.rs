// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Store` holds the in-memory state of a root and tracks what changed between syncs.
//!
//! - Each sync records its changes under a new _tick_.
//! - Deleting a path leaves a _tombstone_ so callers can learn that it's gone. A
//!   transient path that appeared and disappeared between syncs gets one too, because a
//!   caller could have seen it in between.
//! - Names recorded by `Store::list` are _listed_, and a new name has no state until
//!   `Store::put` sets it.
//! - Paths hidden by `HiddenPaths` are left out of caller-facing methods such as
//!   `Store::since` (apart from `Store::unreadable_paths`), while sync methods such as
//!   `Store::get` still include them.
// </llm-prose>

mod check;
mod hidden;
mod imp;
mod index;
mod metadata;
mod names;
mod node_map;
mod nodes;
mod records;
#[cfg(test)]
mod reference;
#[cfg(test)]
mod tests;
mod times;

pub use hidden::{HiddenPaths, HiddenPathsId, Visibility};
pub use imp::{
    Delta, DirsVersion, Doubts, Evidence, Forgotten, History, Listing, Removal, Removed,
    State, Store, Tick,
};
pub use nodes::NodeId;
pub use records::{Past, Record, Records, Which};
pub use times::{Stamp, UnixTime};
