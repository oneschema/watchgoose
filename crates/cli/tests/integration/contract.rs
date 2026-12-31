// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Watchy::connect` must behave like `Watchy::new`, so this file runs the library's
//! tests against a daemon.
//!
//! The only differences are:
//!
//! - The daemon ends a watch when the directory is gone or can't be read (see
//!   `connect::a_deleted_root_ends_the_watch` and `lost_roots.rs` in the library tests).
//! - The daemon's settings apply: the user's `ignore-dirs` and which directories it may
//!   watch (see `connect::the_daemons_settings_apply`).
// </llm-prose>

#[path = "../../../watchy/tests/integration/deltas.rs"]
mod deltas;
#[path = "../../../watchy/tests/integration/entries.rs"]
mod entries;
#[path = "../../../watchy/tests/integration/files.rs"]
mod files;
#[path = "../../../watchy/tests/integration/ignore.rs"]
mod ignore;
#[path = "../../../watchy/tests/integration/index.rs"]
mod index;
#[path = "../../../watchy/tests/integration/queries.rs"]
mod queries;
#[path = "../../../watchy/tests/integration/subscriptions.rs"]
mod subscriptions;
#[path = "../../../watchy/tests/integration/unix_queries.rs"]
mod unix_queries;
#[path = "../../../watchy/tests/integration/waits.rs"]
mod waits;
