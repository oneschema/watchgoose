// SPDX-License-Identifier: MPL-2.0

use crate::path::RelPath;
use std::{
    fmt,
    sync::{Arc, Weak},
};

// <llm-prose>
/// Decides which paths watchy leaves out of results and which directories it never opens.
// </llm-prose>
#[derive(Clone)]
pub struct HiddenPaths(Arc<VisibilityFn>);

impl HiddenPaths {
    // <llm-prose>
    /// Creates a `HiddenPaths` from a function that chooses the [`Visibility`] for each
    /// path.
    ///
    /// The function must always return the same value for a path, because watchy may call
    /// it again if the path is deleted and recreated.
    ///
    /// Watchy calls the function for the root when `LocalWatchy::watch_with` starts a new
    /// watch (but not if the directory is already watched), and for other paths during a
    /// _sync_, which brings watchy's view of the tree up to date. Both run on Tokio's
    /// blocking pool, while `View::is_hidden` calls the function on the caller's thread.
    ///
    /// During a sync, the function must not wait for anything that needs a sync of the
    /// same root, or of a root whose function waits for this one, or the sync never
    /// finishes. Operations that need a sync include:
    ///
    /// - queries, syncs, and waits,
    /// - `LocalRoot::forget_deleted` and `LocalRoot::unwatch`, and
    /// - another thread or task making any of those calls.
    ///
    /// In the call for the root, the function must also not wait for `Watchy::watch` of
    /// the same directory, because that waits until the new watch has started.
    ///
    /// In any call of the function, `WatchedRoot::path`, `LocalRoot::view`, and
    /// `Watchy::roots` are safe because they don't need a sync. Waiting for another root,
    /// or for `Watchy::watch` of any directory, can still deadlock if the blocking pool
    /// has no free thread.
    ///
    /// If the function panics during a sync, the root's watch ends and its queries,
    /// syncs, and waits fail with `Error::WatchEnded` and `EndReason::Crashed`. A panic
    /// in the call for the root causes `watch_with` to fail in the same way.
    ///
    /// Avoid two ownership traps when capturing state:
    ///
    /// - Don't let the function capture a clone of the `Watchy` watching the root or a
    ///   handle to the watch. If the function holds one, dropping your own handles won't
    ///   end the watch, and only `LocalRoot::unwatch` will.
    /// - Don't let the function own the last reference to the Tokio `Runtime` the watch
    ///   runs on. When the watch ends, the function is dropped on one of that runtime's
    ///   threads, where dropping a `Runtime` waits for that same thread forever (or
    ///   panics on a thread that runs tasks). Capture a `Handle` instead.
    // </llm-prose>
    pub fn new<F>(visibility: F) -> Self
    where
        F: Fn(&RelPath) -> Visibility + Send + Sync + 'static,
    {
        Self(Arc::new(visibility))
    }

    // <llm-prose>
    /// Returns the [`Visibility`] of `path`. A function passed to [`new`](Self::new) can
    /// call this to wrap another `HiddenPaths`.
    // </llm-prose>
    pub fn visibility(&self, path: &RelPath) -> Visibility {
        (self.0)(path)
    }

    #[doc(hidden)]
    pub fn id(&self) -> HiddenPathsId {
        HiddenPathsId(Arc::downgrade(&self.0))
    }
}

impl fmt::Debug for HiddenPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HiddenPaths").finish_non_exhaustive()
    }
}

type VisibilityFn = dyn Fn(&RelPath) -> Visibility + Send + Sync;

// <llm-prose>
/// Identifies a `HiddenPaths` and its clones without keeping the function alive.
// </llm-prose>
#[derive(Clone)]
pub struct HiddenPathsId(Weak<VisibilityFn>);

impl PartialEq for HiddenPathsId {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Eq for HiddenPathsId {}

impl fmt::Debug for HiddenPathsId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HiddenPathsId").finish_non_exhaustive()
    }
}

// <llm-prose>
/// How watchy handles a path.
///
/// To leave out a large directory such as a build directory, use
/// [`ContentsHidden`](Self::ContentsHidden) or
/// [`HiddenWithContents`](Self::HiddenWithContents). Watchy never opens those
/// directories, so they cost almost nothing.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Reported,
    // <llm-prose>
    /// Reports this path, but nothing below it. For a directory, watchy never opens or
    /// watches it and doesn't call the function for paths below it.
    ///
    /// The directory's own metadata can be out of date, and a write through a hard link
    /// below it to a file elsewhere is found late or not at all.
    // </llm-prose>
    ContentsHidden,
    // <llm-prose>
    /// Hides only this path. Watchy still calls the function for each path below it and
    /// watches all of them, because a file there can have a hard link at a path that
    /// isn't hidden.
    ///
    /// These paths still count in `QueryResult::uncovered`. If watchy can't read one,
    /// results still list it as unreadable, and a wait ends when that list changes.
    ///
    /// If the root is hidden, `QueryResult::has_unnamed_root_changes` tells callers that
    /// names in it may have changed. Other directories have no such flag, so on illumos
    /// or a network file system, callers may never learn that a name came and went inside
    /// another `Hidden` directory.
    // </llm-prose>
    Hidden,
    // <llm-prose>
    /// Hides this path and everything below it. Results leave it out even if it's
    /// unreadable.
    // </llm-prose>
    HiddenWithContents,
}

impl Visibility {
    pub(super) fn is_hidden(self) -> bool {
        match self {
            Self::Reported | Self::ContentsHidden => false,
            Self::Hidden | Self::HiddenWithContents => true,
        }
    }

    pub(super) fn reports_failures(self) -> bool {
        match self {
            Self::Reported | Self::ContentsHidden | Self::Hidden => true,
            Self::HiddenWithContents => false,
        }
    }

    pub(super) fn of_child<F>(self, hidden: Option<&HiddenPaths>, child: F) -> Self
    where
        F: FnOnce() -> RelPath,
    {
        if self.hides_contents() {
            return Self::HiddenWithContents;
        }
        hidden.map_or(Self::Reported, |hidden| hidden.visibility(&child()))
    }

    // <llm-prose>
    /// Returns true if watchy records nothing below a path with this visibility.
    // </llm-prose>
    pub fn hides_contents(self) -> bool {
        match self {
            Self::Reported | Self::Hidden => false,
            Self::ContentsHidden | Self::HiddenWithContents => true,
        }
    }
}
