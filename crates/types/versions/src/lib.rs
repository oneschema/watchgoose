// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! All versions of watchgoose's protocol types.
//!
//! Other crates should use `watchgoose-types` for the latest version. See
//! `docs/protocol-versions.md` for how to add a new version.
// </llm-prose>

mod impls;
pub mod latest;
// <llm-prose>
// Leave no blank lines between `vN` modules so that two branches adding a version hit a
// merge conflict.
// </llm-prose>
#[path = "initial/mod.rs"]
pub mod v1;
mod version;

pub use version::{ProtocolVersion, SchemaFingerprint};
