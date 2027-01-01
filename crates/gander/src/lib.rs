// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Gander watches a directory and everything below it, and tells you what changed since
//! you last asked.
//!
//! Gander is watchgoose's Rust library. It can watch files in your process or connect to
//! the watchgoose daemon.
//!
//! Pass a directory to [`Gander::watch`] to make it a _root_ and get a [`WatchedRoot`]
//! handle you can query. Every result includes a [`Clock`] marking a point in the root's
//! history. Pass that clock to a later query to find out what changed after it:
//!
//! ```no_run
//! use gander::{Changes, Gander, Query};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), gander::Error> {
//!     let gander = Gander::new();
//!     let root = gander.watch("src").await?;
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
//!   unchanged path when gander can't rule out a change.
//! - [`Changes::Fresh`] lists every path matching the query. You get a fresh result when
//!   you query without a clock, as in the first query above, or when gander can't
//!   determine what changed after your clock (see [`Changes`] for when that happens).
//!
//! To get a new result whenever something changes, use [`WatchedRoot::subscribe`] (see
//! [Subscribing, or waiting](crate#subscribing-or-waiting)). To watch a single file, such
//! as a settings file, use [`Gander::watch_file`]. To watch a directory without its
//! subdirectories, use [`Gander::watch_entries`].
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
//! The crate includes complete examples for both patterns: `examples/index.rs` maintains
//! an on-disk index across restarts, crashes, and its own errors, and
//! `examples/reload.rs` reloads a settings file with [`Gander::watch_file`].
//!
//! # In your process, or in the daemon
//!
//! You can create a [`Gander`] in two ways:
//!
//! - [`Gander::new`] watches inside your own process and needs nothing else installed.
//! - `Gander::connect_watchgoose` talks to watchgoose's daemon, and needs the
//!   `watchgoose` binary from `watchgoose-cli` to find the daemon's socket. It never
//!   starts the daemon. Users do that with `watchgoose start`, or a service manager runs
//!   `watchgoose start --foreground`. Programs watching the same tree share a single
//!   watch, so the tree is read only once, and the watch outlives short-lived processes
//!   such as a command-line tool. `watch_file` and `watch_entries` still run in your own
//!   process.
//!
//! Otherwise your code stays the same, aside from the few differences noted on
//! `Gander::connect_watchgoose`.
//!
//! ```no_run
//! use std::time::Duration;
//! use gander::{Gander, Query};
//!
//! # #[cfg(feature = "daemon")]
//! #[tokio::main]
//! async fn main() -> Result<(), gander::Error> {
//!     let gander = Gander::connect_watchgoose().await?;
//!     let root = gander.watch("src").await?;
//!     let mut results = root.subscribe(Query::default(), Duration::from_millis(50));
//!     loop {
//!         println!("{:?}", results.next().await?.changes);
//!     }
//! }
//! # #[cfg(not(feature = "daemon"))]
//! # fn main() {}
//! ```
//!
//! A few features work only in-process, including custom ignore rules
//! ([`LocalGander::watch_with`]) and reading a snapshot of gander's view
//! ([`LocalRoot::view`]). These methods live on [`LocalGander`] and [`LocalRoot`], with
//! snapshot and statistics types in [`view`] and [`stats`].
//!
//! The `daemon` feature is enabled by default. Disabling it removes
//! `Gander::connect_watchgoose` and reduces dependencies.
//!
//! # Clocks in a later run
//!
//! A clock remains valid for as long as its watch exists. With [`Gander::new`], a watch
//! ends with your process at the latest, while with `Gander::connect_watchgoose` it can
//! keep running after you exit. A command-line tool can save the clock as text and ask on
//! its next run what changed since then. If the watch or daemon ended in the meantime,
//! gander returns a fresh result, so passing an old clock is always safe.
//!
//! ```no_run
//! use std::{fs, time::Duration};
//! use gander::{Changes, Clock, Gander, OnFresh, Query};
//!
//! # fn scan_tree() {}
//! # fn update(_: &[gander::FileState], _: &[gander::RemovedPath]) {}
//! # #[cfg(feature = "daemon")]
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let gander = Gander::connect_watchgoose().await?;
//!     let root = gander.watch("project").await?;
//!     // Store the clock file outside the root, or writing it counts as a change.
//!     let saved = fs::read_to_string("project.clock").ok();
//!     let query = Query {
//!         since: saved.and_then(|text| text.trim().parse::<Clock>().ok()),
//!         on_fresh: OnFresh::OmitFiles,
//!         timeout: Some(Duration::from_secs(60)),
//!         ..Query::default()
//!     };
//!     let result = root.query(query).await?;
//!     match result.changes {
//!         // This clock predates the scan, so the next run picks up changes made during it.
//!         Changes::Fresh { .. } | Changes::FreshWithoutFiles => scan_tree(),
//!         Changes::Delta { changed, removed } => update(&changed, &removed),
//!     }
//!     fs::write("project.clock", result.clock.to_string())?;
//!     Ok(())
//! }
//! # #[cfg(not(feature = "daemon"))]
//! # fn main() {}
//! ```
//!
//! # What to do after an error
//!
//! | Error | What to do |
//! | --- | --- |
//! | [`WatchEnded`] | Call [`Gander::watch`] again (for [`EndReason::RootUnavailable`], once the directory returns). For [`EndReason::NeedsFullCrawls`] and [`EndReason::RefusedByDaemon`], show the error instead, because the next watch ends too. For a [`WatchedFile`], call [`Gander::watch_file`]. |
//! | [`DaemonGone`] | Reconnect and watch the root again. |
//! | [`RootUnavailable`], [`TimedOut`] | Keep the handle and retry later. |
//! | [`GanderStopped`] | Create a new [`Gander`] on a running runtime. |
//! | [`DaemonFailed`] | The handle is still valid. Retry later, not in a tight loop, or fall back to [`Gander::new`] or give up if it keeps failing. |
//! | [`CantConnect`], [`DaemonSeesSomethingElse`] | The daemon can't be used here. Fall back to `Gander::new`, or give up. |
//! | [`CantWatch`] | Show the error to the user. It explains what is wrong, such as a bad path or project config. |
//! | [`Ignored`] | This directory is left out by the watch, for example by the project's config. Watch it as its own root to see its contents. |
//! | [`InvalidFilter`], [`WatchedWithOtherRules`] | Fix your program. |
//!
//! If your program saves its work alongside the clock, it can handle every transient
//! error the same way: wait a bit, reconnect and watch again, and continue from the last
//! saved state. `examples/index.rs` shows this pattern.
//!
//! After `WatchEnded` or `DaemonGone`, the new watch's first result is fresh, so you
//! won't miss changes. For example, an editor can follow a directory like this:
//!
//! ```no_run
//! use std::time::Duration;
//! use gander::{EndReason, Error, Gander, Query};
//!
//! # fn show(_: gander::QueryResult) {}
//! # #[cfg(feature = "daemon")]
//! #[tokio::main]
//! async fn main() -> Result<(), Error> {
//!     loop {
//!         let gander = Gander::connect_watchgoose().await?;
//!         let root = gander.watch("src").await?;
//!         let mut results = root.subscribe(Query::default(), Duration::from_millis(50));
//!         loop {
//!             match results.next().await {
//!                 Ok(result) => show(result),
//!                 // The next watch would end too.
//!                 Err(error @ Error::WatchEnded {
//!                     reason: EndReason::RefusedByDaemon { .. }, ..
//!                 }) => return Err(error),
//!                 Err(Error::WatchEnded { .. } | Error::DaemonGone { .. }) => break,
//!                 Err(error) => return Err(error),
//!             }
//!         }
//!     }
//! }
//! # #[cfg(not(feature = "daemon"))]
//! # fn main() {}
//! ```
//!
//! If the directory is missing, `watch` fails with `CantWatch` and this loop returns. See
//! `Gander::watch` for an example that waits for the directory to reappear instead.
//!
//! # Tokio
//!
//! Gander's API is async and runs on Tokio. Create [`Gander`] inside a Tokio runtime with
//! its I/O and time drivers enabled (`#[tokio::main]` and `enable_all` on a runtime
//! builder turn on both).
//!
//! Watches run on that runtime and end if it shuts down. On a current-thread runtime,
//! they make progress only while something drives the runtime.
//!
//! # Syncing
//!
//! Gander keeps an in-memory picture of the tree, called the _view_, and answers queries
//! from it. The operating system reports changes as _events_, and before answering a
//! query gander normally brings the view up to date in a _sync_. [`Query::sync`] selects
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
//!   defects can hide some changes. Gander normally finds them during the next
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
//! [`WatchOptions::ignore`] to [`LocalGander::watch_with`] (see [`Ignore`]).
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
//! [`GanderStopped`]: Error::GanderStopped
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

pub use client::{Gander, WatchedRoot};
pub use clock::{Clock, InvalidClock};
pub use connect_error::ConnectError;
pub use error::{EndReason, Error};
pub use file::{FileObservation, FileSubscription, WatchedFile};
pub use filter::Filter;
pub use ignore::{Ignore, IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart};
pub use local::{LocalGander, LocalRoot};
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
pub use watchgoose_core::{
    directory_fds::{DirectoryFds, OpenFileLimits},
    errno::{Errno, ErrnoKind},
    file_watch::{FileChange, FileClock, Notice, TargetState},
    full_crawls::FullCrawls,
    path::{InvalidPath, Name, PathRef, RelPath, SpellingKey},
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
        Timestamp, Uid,
    },
    store::{HiddenPaths, Visibility},
};
