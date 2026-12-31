// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Watchy watches a directory and everything below it, and tells you what changed since
//! you last asked.
//!
//! Pass a directory to [`Watchy::watch`] to make it a _root_ and get a [`WatchedRoot`]
//! handle. Every sync returns a [`Clock`] marking a point in the root's history. Pass
//! that clock to [`WatchedRoot::wait`] to find out when something changes after it:
//!
//! ```no_run
//! use std::time::Duration;
//! use watchy::{Wait, Watchy};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), watchy::Error> {
//!     let watchy = Watchy::new();
//!     let root = watchy.watch("src").await?;
//!     let after = root.clock().await?;
//!
//!     let settle = Duration::from_millis(50);
//!     root.wait(Wait { after, settle, timeout: None }).await?;
//!     println!("something has changed");
//!     Ok(())
//! }
//! ```
//!
//! # What to do after an error
//!
//! | Error | What to do |
//! | --- | --- |
//! | [`WatchEnded`] | Call [`Watchy::watch`] again. |
//! | [`RootUnavailable`], [`TimedOut`] | Keep the handle and retry later. |
//! | [`WatchyStopped`] | Create a new [`Watchy`] on a running runtime. |
//! | [`CantWatch`] | Show the error to the user. It explains what is wrong, such as a bad path or project config. |
//! | [`WatchedWithOtherRules`] | Fix your program. |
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
//! Watchy keeps an in-memory picture of the tree, called the _view_. The operating system
//! reports changes as _events_, and watchy brings the view up to date in a _sync_.
//! [`SyncMode`] selects how:
//!
//! - [`SyncMode::Normal`], the default, looks where there are events and at most paths
//!   where the operating system doesn't report every change. It is normally fast.
//! - [`SyncMode::Events`] looks only where there are events.
//! - [`SyncMode::Crawl`] reads the whole tree again.
//! - [`SyncMode::None`] normally doesn't sync, so the result can be out of date.
//!
//! # What a sync can miss
//!
//! By default, a sync finds every change that finished before the sync started. The main
//! exceptions are:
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
//! See [`SyncMode::Normal`] for details, and [`View::uncovered`](view::View::uncovered)
//! for the count of paths where events don't report every change. [`SyncMode::Crawl`]
//! finds most of the changes above.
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
//!
//! [`WatchedRoot::ignore_rules`] reports which rules apply. To override them, pass
//! [`WatchOptions::ignore`] to [`LocalWatchy::watch_with`] (see [`Ignore`]).
//!
//! [`WatchEnded`]: Error::WatchEnded
//! [`RootUnavailable`]: Error::RootUnavailable
//! [`TimedOut`]: Error::TimedOut
//! [`WatchyStopped`]: Error::WatchyStopped
//! [`CantWatch`]: Error::CantWatch
//! [`WatchedWithOtherRules`]: Error::WatchedWithOtherRules
// </llm-prose>

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod actor;
mod client;
mod clock;
mod error;
mod events;
mod ignore;
mod local;
#[doc(hidden)]
pub mod mailbox;
mod options;
mod path_state;
mod project_config;
mod reasons;
mod root;
mod roots;
mod runtime;
mod schedule;
pub mod stats;
mod sync;
mod ticks;
pub mod view;

pub use client::{WatchedRoot, Watchy};
pub use clock::{Clock, InvalidClock};
pub use error::{EndReason, Error};
pub use ignore::{Ignore, IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart};
pub use local::{LocalRoot, LocalWatchy};
pub use options::{Options, WatchOptions};
pub use path_state::PathState;
pub use project_config::{
    IgnoreDirsMistake, PROJECT_CONFIG_FILE, ProjectConfig, ProjectConfigError,
};
pub use reasons::{CrawlReason, LookedAtBy, LossReason, Uncovered};
pub use schedule::CHECK_INTERVAL;
pub use sync::{SyncMode, Synced, UnreadablePath, Wait, WaitOutcome};
pub use watchy_core::{
    directory_fds::{DirectoryFds, OpenFileLimits},
    errno::{Errno, ErrnoKind},
    path::{InvalidPath, Name, PathRef, RelPath, SpellingKey},
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
        Timestamp, Uid,
    },
    store::{HiddenPaths, Visibility},
};
