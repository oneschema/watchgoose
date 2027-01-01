// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Gander::connect_watchgoose` must behave like `Gander::new`, so this file runs the
//! library's tests against a daemon.
//!
//! The only differences are:
//!
//! - The daemon ends a watch when the directory is gone or can't be read (see
//!   `connect::a_deleted_root_ends_the_watch` and `lost_roots.rs` in the library tests).
//! - The daemon's settings apply: the user's `ignore-dirs` and which directories it may
//!   watch (see `connect::the_daemons_settings_apply`).
// </llm-prose>

#[path = "../../../gander/tests/integration/deltas.rs"]
mod deltas;
#[path = "../../../gander/tests/integration/entries.rs"]
mod entries;
#[path = "../../../gander/tests/integration/files.rs"]
mod files;
#[path = "../../../gander/tests/integration/ignore.rs"]
mod ignore;
#[path = "../../../gander/tests/integration/index.rs"]
mod index;
#[path = "../../../gander/tests/integration/queries.rs"]
mod queries;
#[path = "../../../gander/tests/integration/subscriptions.rs"]
mod subscriptions;
#[path = "../../../gander/tests/integration/unix_queries.rs"]
mod unix_queries;
#[path = "../../../gander/tests/integration/waits.rs"]
mod waits;
