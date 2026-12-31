// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Watchy watches a directory and everything below it, and tells you what changed since
//! you last asked.
//!
//! Pass a directory to [`Watchy::watch`] to make it a _root_ and get a [`WatchedRoot`]
//! handle you can query. Every result includes a [`Clock`] marking a point in the root's
//! history. Pass that clock to a later query to find out what changed after it:
//!
//! ```no_run
//! use watchy::{Changes, Query, Watchy};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), watchy::Error> {
//!     let watchy = Watchy::new();
//!     let root = watchy.watch("src").await?;
//!     let first = root.query(Query::default()).await?;
//!
//!     let later = root.since(first.clock).await?;
//!     match later.changes {
//!         Changes::Fresh { files } => println!("{} paths in all", files.len()),
//!         Changes::Delta { changed, removed } => {
//!             println!("{} changed, {} removed", changed.len(), removed.len());
//!         }
//!         // Returned only when a query sets `OnFresh::OmitFiles`.
//!         Changes::FreshWithoutFiles => {}
//!     }
//!     Ok(())
//! }
//! ```
//!
//! Most results fall into one of two cases:
//!
//! - [`Changes::Delta`] lists what changed after your clock, though it can repeat an
//!   unchanged path when watchy can't rule out a change.
//! - [`Changes::Fresh`] lists every path matching the query. You get a fresh result when
//!   you query without a clock, as in the first query above, or when watchy can't
//!   determine what changed after your clock (see [`Changes`] for when that happens).
//!
//! To get a new result whenever something changes, use [`WatchedRoot::subscribe`] (see
//! [Subscribing, or waiting](crate#subscribing-or-waiting)). To watch a single file, such
//! as a settings file, use [`Watchy::watch_file`]. To watch a directory without its
//! subdirectories, use [`Watchy::watch_entries`].
//!
//! # Subscribing, or waiting
//!
//! You can follow a tree in two ways:
//!
//! - Call [`subscribe`](WatchedRoot::subscribe) to get an initial result and then another
//!   each time changes settle. This works well when losing a result does no harm, for
//!   example when your program rereads everything on each change.
//! - Call [`wait`](WatchedRoot::wait) with a timeout and then
//!   [`query`](WatchedRoot::query) from a saved clock if your program must stay in step
//!   with the tree, as an index does. Save your work and its clock together, and resume
//!   from the last saved state after an error.
//!
//! The wait-and-query loop is also the right choice when you need a normal sync every
//! time, or when you have work to retry even if nothing changes. A subscription's
//! follow-up queries use [`SyncMode::Events`], so changes to uncovered paths can arrive
//! late.
//!
//! The crate includes a complete example: `examples/reload.rs` reloads a settings file
//! with [`Watchy::watch_file`].
//!
//! # What to do after an error
//!
//! | Error | What to do |
//! | --- | --- |
//! | [`WatchEnded`] | Call [`Watchy::watch`] again (for [`EndReason::RootUnavailable`], once the directory returns). For a [`WatchedFile`], call [`Watchy::watch_file`]. |
//! | [`DaemonGone`] | Reconnect and watch the root again. |
//! | [`RootUnavailable`], [`TimedOut`] | Keep the handle and retry later. |
//! | [`WatchyStopped`] | Create a new [`Watchy`] on a running runtime. |
//! | [`DaemonFailed`] | The handle is still valid. Retry later, not in a tight loop, or fall back to [`Watchy::new`] or give up if it keeps failing. |
//! | [`CantConnect`], [`DaemonSeesSomethingElse`] | The daemon can't be used here. Fall back to `Watchy::new`, or give up. |
//! | [`CantWatch`] | Show the error to the user. It explains what is wrong, such as a bad path or project config. |
//! | [`Ignored`] | This directory is left out by the watch, for example by the project's config. Watch it as its own root to see its contents. |
//! | [`InvalidFilter`], [`WatchedWithOtherRules`] | Fix your program. |
//!
//! After `WatchEnded` or `DaemonGone`, the new watch's first result is fresh, so you
//! won't miss changes.
//!
//! # Tokio
//!
//! Watchy's API is async and runs on Tokio. Create [`Watchy`] inside a Tokio runtime with
//! its I/O and time drivers enabled (`#[tokio::main]` and `enable_all` on a runtime
//! builder turn on both).
//!
//! Watches run on that runtime and end if it shuts down. On a current-thread runtime,
//! they make progress only while something drives the runtime.
//!
//! # Syncing
//!
//! Watchy keeps an in-memory picture of the tree, called the _view_, and answers queries
//! from it. The operating system reports changes as _events_, and before answering a
//! query watchy normally brings the view up to date in a _sync_. [`Query::sync`] selects
//! how:
//!
//! - [`SyncMode::Normal`], the default, looks where there are events and at most paths
//!   where the operating system doesn't report every change. It is normally fast.
//! - [`SyncMode::Events`] looks only where there are events.
//! - [`SyncMode::Crawl`] reads the whole tree again.
//! - [`SyncMode::None`] normally doesn't sync, so the result can be out of date.
//!
//! # What a query can miss
//!
//! By default, a query includes every change that finished before the query started. The
//! main exceptions are:
//!
//! - On macOS, illumos, and Windows file systems other than NTFS, operating system
//!   defects can hide some changes. Watchy normally finds them during the next
//!   _background check_ of the affected paths.
//! - Writes through `mmap`, which generate no events.
//! - On macOS and Windows, writes to a file that a program keeps open, until the file is
//!   closed (or flushed, on Windows).
//! - On macOS, changes made while the system is far behind with its events, until those
//!   events arrive.
//!
//! See [`SyncMode::Normal`] for details, and [`QueryResult::uncovered`] for the count of
//! paths where events don't report every change. [`SyncMode::Crawl`] finds most of the
//! changes above.
//!
//! # What a watch leaves out
//!
//! By default, a watch leaves out:
//!
//! - Most of what is inside source control directories directly in the root. For example,
//!   `.git/index.lock` and `.git/objects` are reported, but `.git/objects/ab` isn't, and
//!   nothing in `.jj` is reported. A repository deeper in the tree is reported in full,
//!   including its `.git`.
//! - Directories listed in `ignore_dirs` in the project's `.watchmanconfig`.
//! - When using the daemon, directories in the user's `ignore-dirs` setting as well.
//!
//! [`WatchedRoot::ignore_rules`] reports which rules apply. To override them, pass
//! [`WatchOptions::ignore`] to [`LocalWatchy::watch_with`] (see [`Ignore`]).
//!
//! # Opening reported files
//!
//! Because the tree can change between a query and opening a reported file, you might
//! open something different. After opening a file, pass it to [`PathState::matches_file`]
//! on the reported state, or pass its metadata to `PathState::matches` (Unix only). If
//! that returns `false`, don't use what you opened. The docs for `matches_file` explain
//! how to try again.
//!
//! If you can't read a file, record that yourself. The result's clock is already past it,
//! so the next result can leave it out. See [`PathState::read_file`] for what to do.
//!
//! [`WatchEnded`]: Error::WatchEnded
//! [`DaemonGone`]: Error::DaemonGone
//! [`RootUnavailable`]: Error::RootUnavailable
//! [`TimedOut`]: Error::TimedOut
//! [`WatchyStopped`]: Error::WatchyStopped
//! [`DaemonFailed`]: Error::DaemonFailed
//! [`CantConnect`]: Error::CantConnect
//! [`DaemonSeesSomethingElse`]: Error::DaemonSeesSomethingElse
//! [`CantWatch`]: Error::CantWatch
//! [`InvalidFilter`]: Error::InvalidFilter
//! [`Ignored`]: Error::Ignored
//! [`WatchedWithOtherRules`]: Error::WatchedWithOtherRules
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod actor;
mod client;
mod clock;
mod connect_error;
#[cfg(feature = "daemon")]
mod daemon;
mod error;
mod events;
mod file;
mod files;
mod filter;
mod ignore;
mod local;
#[doc(hidden)]
pub mod mailbox;
#[cfg(feature = "daemon")]
#[doc(hidden)]
pub mod mounts;
mod options;
mod path_state;
mod project_config;
mod query;
mod reasons;
mod root;
mod roots;
mod running;
mod runtime;
mod schedule;
pub mod stats;
mod subscription;
mod sync;
mod ticks;
pub mod view;
#[cfg(feature = "daemon")]
#[doc(hidden)]
pub mod wire;

pub use client::{WatchedRoot, Watchy};
pub use clock::{Clock, InvalidClock};
pub use connect_error::ConnectError;
pub use error::{EndReason, Error};
pub use file::{FileObservation, FileSubscription, WatchedFile};
pub use filter::Filter;
pub use ignore::{Ignore, IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart};
pub use local::{LocalRoot, LocalWatchy};
pub use options::{Options, WatchOptions};
pub use path_state::PathState;
pub use project_config::{
    IgnoreDirsMistake, PROJECT_CONFIG_FILE, ProjectConfig, ProjectConfigError,
};
pub use query::{
    Changes, FileState, OnFresh, Query, QueryResult, RemovalReason, RemovedPath,
};
pub use reasons::{CrawlReason, LookedAtBy, LossReason, Uncovered};
pub use schedule::CHECK_INTERVAL;
pub use subscription::Subscription;
pub use sync::{SyncMode, Synced, UnreadablePath, Wait, WaitOutcome};
pub use watchy_core::{
    directory_fds::{DirectoryFds, OpenFileLimits},
    errno::{Errno, ErrnoKind},
    file_watch::{FileChange, FileClock, Notice, TargetState},
    path::{InvalidPath, Name, PathRef, RelPath, SpellingKey},
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
        Timestamp, Uid,
    },
    store::{HiddenPaths, Visibility},
};
