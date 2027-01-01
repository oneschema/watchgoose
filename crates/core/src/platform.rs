// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The [`Platform`] trait for each operating system and its supporting types.
//!
//! An event can be out of date by the time it arrives, so it only becomes a _hint_ that a
//! path may have changed, and the shared _engine_ reads the path itself.
//!
//! - A _sync_ updates the _view_, a picture of the tree below the _root_.
//! - The _barrier_ is the sync step that gathers events for earlier changes.
//! - A _covered_ path has all its changes reported, apart from the limits in
//!   `docs/design.md`. Other paths are _uncovered_.
//! - A _check_ is a sync that also looks at every uncovered path.
//! - A _crawl_ is a sync that reads the whole tree.
// </llm-prose>

use crate::{
    clock::Moment,
    errno::Errno,
    full_crawls::FullCrawls,
    path::{Name, RelPath},
    stat::{FileId, Ino, InoHigh, Stat, Timestamp},
    store::Evidence,
    uncovered::Uncovered,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

// <llm-prose>
/// How much a [`Hint`] asks the engine to read, ordered from least to most.
///
/// If a path gets multiple hints, the engine keeps the larger `Scope` and [`Evidence`].
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    // <llm-prose>
    /// Stats the path.
    ///
    /// For a directory, this also reads everything below it if the hint has
    /// `Evidence::Event` or the view lacks a successful listing with the same device,
    /// inode number, owner, group, and mode. Otherwise, if other metadata changed, it
    /// lists the directory and stats its entries.
    // </llm-prose>
    Stat,
    // <llm-prose>
    /// Lists the directory and reads everything at and below any new names.
    /// Non-directories are only statted.
    // </llm-prose>
    Listing,
    // <llm-prose>
    /// Performs [`Listing`](Self::Listing) and also stats each existing child.
    // </llm-prose>
    Shallow,
    // <llm-prose>
    /// Rereads the path and everything below it. With `Evidence::Event`, everything there
    /// counts as changed even if its metadata is unchanged.
    // </llm-prose>
    Subtree,
}

// <llm-prose>
/// Tells the engine that a path may have changed, without saying what is there now.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub path: RelPath,
    pub scope: Scope,
    pub evidence: Evidence,
}

// <llm-prose>
/// Whether later changes to a path the platform just looked at will generate events.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    // <llm-prose>
    /// Later changes to the path generate hints.
    // </llm-prose>
    Events,
    // <llm-prose>
    /// Some later changes may generate no hint, so every check must look at the path.
    // </llm-prose>
    Uncovered(Uncovered),
}

// <llm-prose>
/// Result of [`Platform::barrier`] and [`Platform::collect_hints`].
///
/// An error means events may be missing, so a sync has to crawl, though not necessarily
/// the sync that got the error. If it doesn't crawl, the loss is remembered and a later
/// sync crawls.
// </llm-prose>
pub type Barrier = Result<(), LossReason>;

// <llm-prose>
/// Why hints may be missing for some changes, ordered by how much they can hide.
///
/// If two failures happen before the next crawl, the higher variant wins.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LossReason {
    // <llm-prose>
    /// Too many events arrived on macOS while a barrier waited for its cookie file. No
    /// events are lost.
    // </llm-prose>
    TooManyEvents,
    // <llm-prose>
    /// A cookie file's event didn't arrive in time (only on macOS).
    // </llm-prose>
    TimedOut,
    // <llm-prose>
    /// Watchy can't read the signs of event loss, so it can't tell whether the kernel
    /// lost events (only on illumos).
    // </llm-prose>
    LossUnknown(Errno),
    SystemCall(Errno),
    // <llm-prose>
    /// The illumos kernel couldn't allocate memory for an event or for watching a file.
    /// Another process can cause this.
    // </llm-prose>
    OutOfMemory,
    // <llm-prose>
    /// Queued events were dropped because too many arrived. On macOS, this also includes
    /// other cases where FSEvents asks for a rescan of the whole tree.
    // </llm-prose>
    EventsDropped,
    // <llm-prose>
    /// The engine dropped hints because more than `Limits::pending_paths` paths were
    /// pending for a sync.
    // </llm-prose>
    TooManyPaths,
}

impl LossReason {
    // <llm-prose>
    /// Returns whether this only means watchy can't tell if events were lost.
    // </llm-prose>
    pub fn is_uncertain(self) -> bool {
        match self {
            Self::LossUnknown(_) => true,
            Self::EventsDropped
            | Self::TooManyPaths
            | Self::OutOfMemory
            | Self::SystemCall(_)
            | Self::TooManyEvents
            | Self::TimedOut => false,
        }
    }

    // <llm-prose>
    /// Returns whether some changes may never get a hint. Otherwise, their events are
    /// only late.
    // </llm-prose>
    pub fn loses_events(self) -> bool {
        match self {
            Self::EventsDropped
            | Self::TooManyPaths
            | Self::OutOfMemory
            | Self::LossUnknown(_)
            | Self::SystemCall(_) => true,
            Self::TooManyEvents | Self::TimedOut => false,
        }
    }
}

// <llm-prose>
/// What `Platform::stat` found at a path.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Looked {
    // <llm-prose>
    /// The system clock reading just before the stat (see
    /// `Stat::is_racy_when_observed_at`).
    // </llm-prose>
    pub observed: Timestamp,
    pub stat: Stat,
    pub coverage: Coverage,
    pub mount: MountState,
}

// <llm-prose>
/// Whether a path may belong to another file system than when the platform last looked.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountState {
    // <llm-prose>
    /// The file system appears unchanged. macOS and illumos always return this because
    /// their mount events become hints.
    // </llm-prose>
    Same,
    // <llm-prose>
    /// Something may have been mounted or unmounted here, or on Windows the root path
    /// resolves to a different directory. Everything at and below the path counts as
    /// changed.
    // </llm-prose>
    Replaced,
}

// <llm-prose>
/// The device-less file ID returned by a directory listing, split into two halves.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ListedId {
    pub ino: Ino,
    pub ino_high: InoHigh,
}

impl ListedId {
    // <llm-prose>
    /// Splits a little-endian 128-bit file ID (the kernel's byte order). Callers see the
    /// low 64 bits as the inode number.
    // </llm-prose>
    pub fn from_le_bytes(bytes: [u8; 16]) -> Self {
        let id = u128::from_le_bytes(bytes);
        Self { ino: Ino(id as u64), ino_high: InoHigh((id >> 64) as u64) }
    }

    pub fn of(id: FileId) -> Self {
        Self { ino: id.ino, ino_high: id.ino_high }
    }
}

// <llm-prose>
/// Why `Platform::list` didn't read a directory.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListError {
    // <llm-prose>
    /// The directory's file system doesn't report every change, and `full_crawls` refuses
    /// that.
    // </llm-prose>
    NeedsFullCrawls,
    Failed(Errno),
}

impl From<Errno> for ListError {
    fn from(error: Errno) -> Self {
        Self::Failed(error)
    }
}

// <llm-prose>
/// What `Platform::list` found in a directory.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub stat: Stat,
    pub names: BTreeSet<Name>,
    // <llm-prose>
    /// File IDs for listed names when available, populated only on Windows and only on
    /// file systems where listing IDs match stat IDs.
    ///
    /// The engine uses these to detect a rename over an existing name, because the rename
    /// event can carry an old path for the directory.
    // </llm-prose>
    pub ids: BTreeMap<Name, ListedId>,
    pub coverage: Coverage,
    pub mount: MountState,
}

// <llm-prose>
/// The interface each operating system implements for the engine.
///
/// [`barrier`](Self::barrier) turns events into hints. [`stat`](Self::stat) and
/// [`list`](Self::list) read the file system and set up watches.
// </llm-prose>
pub trait Platform {
    // <llm-prose>
    /// The open root directory for relative paths, along with any other per-sync state
    /// such as other open directories.
    // </llm-prose>
    type Root;

    // <llm-prose>
    /// Reads the system clock and a monotonic time for detecting system clock setbacks.
    // </llm-prose>
    fn moment(&mut self) -> Moment;

    // <llm-prose>
    /// Opens whichever directory the root path currently resolves to, which may differ
    /// from the last sync.
    // </llm-prose>
    fn open_root(&mut self) -> Result<Self::Root, Errno>;

    // <llm-prose>
    /// Gathers events and appends hints for them.
    ///
    /// After `Ok(())`, every reported change that finished before the call has a hint
    /// from this call or an earlier one. Note that macOS can't fully guarantee this: when
    /// the system falls far behind, an event can arrive late and its hint will appear on
    /// a later call.
    // </llm-prose>
    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier;

    // <llm-prose>
    /// How often [`has_arrived`](Self::has_arrived) must be called during activity.
    ///
    /// This is `None` when the operating system notifies watchy of arriving events, which
    /// is everywhere except Windows. Callers may poll less often once a root is quiet,
    /// provided the system's event buffer can't overflow in that interval.
    // </llm-prose>
    const TICK: Option<Duration> = None;

    // <llm-prose>
    /// Returns whether [`peek`](Self::peek) would find an event or an ended watch.
    ///
    /// This doesn't touch any file system, so it never waits on one. It can miss changes
    /// with no event.
    // </llm-prose>
    fn has_arrived(&mut self) -> bool {
        false
    }

    // <llm-prose>
    /// Checks for changes without waiting for events and returns whether a sync is due.
    ///
    /// The next [`barrier`](Self::barrier) returns what this finds. It doesn't look at
    /// any file, but it calls the file system, which can be slow. It also returns `true`
    /// after the watch ends. Don't call `peek` again before a sync succeeds.
    // </llm-prose>
    fn peek(&mut self) -> bool {
        false
    }

    // <llm-prose>
    /// Collects hints like [`barrier`](Self::barrier) without waiting for events that
    /// haven't arrived yet.
    ///
    /// Only macOS overrides this, because other barriers don't wait for events.
    // </llm-prose>
    fn collect_hints(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.barrier(hints)
    }

    // <llm-prose>
    /// Stats a path and reports its [`Coverage`].
    ///
    /// For non-directories, this also sets up any watch needed for later changes. Because
    /// [`list`](Self::list) watches directories, the engine ignores `Coverage::Events`
    /// returned here for a directory.
    // </llm-prose>
    fn stat(&mut self, root: &mut Self::Root, path: &RelPath) -> Result<Looked, Errno>;

    // <llm-prose>
    /// Returns whether an event can be the only sign of another file system at or above
    /// the root. If so, lost events make the engine count everything as changed.
    // </llm-prose>
    fn can_miss_new_root(&self) -> bool {
        false
    }

    // <llm-prose>
    /// Returns whether an event can use a name absent from directory listings, such as a
    /// short name like `LONGFI~1.TXT` on Windows.
    ///
    /// When `true`, the engine stats that name once and finds the file's real names by
    /// ID.
    // </llm-prose>
    fn has_unlisted_names(&self) -> bool {
        false
    }

    // <llm-prose>
    /// Lists a directory.
    ///
    /// The platform must start watching the directory before reading its names and
    /// metadata, so any change missed during the read still generates an event.
    ///
    /// The platform must refuse a directory as soon as it knows the file system. A
    /// network file system can be large or unresponsive, and a later error would hide the
    /// refusal.
    // </llm-prose>
    fn list(
        &mut self,
        root: &mut Self::Root,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError>;

    // <llm-prose>
    /// Appends hints generated by the platform itself without making system calls.
    ///
    /// The engine calls this after every `barrier`, `collect_hints`, `open_root`, `stat`,
    /// and `list`. A platform emits one when it stops watching a directory that still
    /// exists, and the engine records each as `Uncovered::Unregistered`.
    // </llm-prose>
    fn take_own_hints(&mut self, _hints: &mut Vec<Hint>) {}

    // <llm-prose>
    /// Returns whether [`next_changed_dirs`](Self::next_changed_dirs) would return
    /// `Some`, without looking at any file.
    // </llm-prose>
    fn has_changed_dirs(&self) -> bool {
        false
    }

    // <llm-prose>
    /// Returns the next batch of directories with changes (whether or not an event
    /// arrived), or `None` when none remain.
    ///
    /// Results only go up to where the last `barrier`, `collect_hints`, or `peek` found
    /// the end of the platform's change source. Only Windows overrides this.
    // </llm-prose>
    fn next_changed_dirs(&mut self) -> Option<ChangedDirs> {
        None
    }

    // <llm-prose>
    /// Stops watching `path` and discards any state for it.
    ///
    /// The engine calls this when removing a path from the view or when statting a path
    /// below the root fails.
    // </llm-prose>
    fn forget(&mut self, path: &RelPath);

    // <llm-prose>
    /// Stops watching a directory `path` that stays in the view.
    ///
    /// Platforms that detect mounts by mount ID override this to retain the directory's
    /// ID so they can tell a new mount from the old one.
    // </llm-prose>
    fn stop_watching(&mut self, path: &RelPath) {
        self.forget(path);
    }

    fn watcher_stats(&self) -> WatcherStats;
}

// <llm-prose>
/// One batch returned by [`Platform::next_changed_dirs`].
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangedDirs {
    // <llm-prose>
    /// Changed directories mapped to the files in them that changed.
    ///
    /// A `FileId` here can belong to a directory outside the root or one not yet in the
    /// view.
    // </llm-prose>
    Ids(BTreeMap<FileId, ChangedFiles>),
    // <llm-prose>
    /// The platform lost track, so any directory or file may have changed.
    // </llm-prose>
    All,
}

impl ChangedDirs {
    pub fn none() -> Self {
        Self::Ids(BTreeMap::new())
    }
}

// <llm-prose>
/// The files that changed in one directory, identified by their listing IDs. A deleted
/// file doesn't appear in the listing.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangedFiles {
    Ids(BTreeSet<ListedId>),
    // <llm-prose>
    /// File IDs were dropped to save memory, so every file in the directory counts as
    /// changed.
    // </llm-prose>
    Many,
}

impl ChangedFiles {
    pub fn none() -> Self {
        Self::Ids(BTreeSet::new())
    }

    pub fn add(&mut self, file: ListedId) {
        match self {
            Self::Ids(files) => {
                files.insert(file);
            }
            Self::Many => {}
        }
    }

    pub fn merge(&mut self, other: Self) {
        match (&mut *self, other) {
            (Self::Ids(files), Self::Ids(others)) => files.extend(others),
            (Self::Many, Self::Ids(_) | Self::Many) | (Self::Ids(_), Self::Many) => {
                *self = Self::Many;
            }
        }
    }

    // <llm-prose>
    /// Returns how many IDs are stored (`0` for [`Many`](Self::Many)).
    // </llm-prose>
    pub fn ids(&self) -> usize {
        match self {
            Self::Ids(files) => files.len(),
            Self::Many => 0,
        }
    }
}

// <llm-prose>
/// Statistics about how watchy watches a root.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatcherStats {
    // <llm-prose>
    /// Number of files and directories registered with the kernel (inotify watches,
    /// directories in a kqueue, or event port associations).
    // </llm-prose>
    pub watches: usize,
    // <llm-prose>
    /// Maximum registrations this root can hold, or `None` when there is no per-root
    /// limit (only illumos event ports have one).
    // </llm-prose>
    pub capacity: Option<usize>,
    // <llm-prose>
    /// Total events read since the watch began, including both FSEvents and the kqueue on
    /// macOS.
    // </llm-prose>
    pub events: u64,
    pub journal: JournalUse,
    // <llm-prose>
    /// Present only on Windows, and only after the root's OS handles have been opened.
    // </llm-prose>
    pub windows: Option<WindowsStats>,
}

// <llm-prose>
/// Volume information and losses of the volume's change journal for a root on Windows.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsStats {
    pub file_system: FileSystem,
    // <llm-prose>
    /// Whether a listing omitted file IDs that the file system supports. A filter driver
    /// can cause this.
    // </llm-prose>
    pub listings_without_ids: bool,
    pub journal_losses: JournalLosses,
}

// <llm-prose>
/// The file system reported by a root's volume.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSystem {
    Ntfs,
    Refs,
    // <llm-prose>
    /// Any other file system. Watchy assumes deletions may have no events and listings
    /// carry no file IDs.
    // </llm-prose>
    Other,
    // <llm-prose>
    /// Querying the volume's file system failed with this error. Watchy treats it like
    /// [`Other`](Self::Other).
    // </llm-prose>
    Unknown(Errno),
}

impl FileSystem {
    // <llm-prose>
    /// Returns whether every deletion generates an event.
    ///
    /// NTFS does (measured). ReFS generates none while another handle to the file is
    /// open.
    // </llm-prose>
    pub fn reports_every_delete(self) -> bool {
        match self {
            Self::Ntfs => true,
            Self::Refs | Self::Other | Self::Unknown(_) => false,
        }
    }

    // <llm-prose>
    /// Returns whether watchy requests each file's 128-bit ID in directory listings.
    ///
    /// This is enabled only where listing IDs were measured to match stat IDs.
    // </llm-prose>
    pub fn lists_stat_ids(self) -> bool {
        match self {
            Self::Ntfs | Self::Refs => true,
            Self::Other | Self::Unknown(_) => false,
        }
    }
}

// <llm-prose>
/// How often a root lost track of the journal, by reason. Each loss makes the next sync
/// look at every file, which is slow.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalLosses {
    // <llm-prose>
    /// The journal was deleted and recreated.
    // </llm-prose>
    pub made_again: u64,
    // <llm-prose>
    /// The journal dropped records before watchy read them. A larger journal or more
    /// frequent queries avoid this.
    // </llm-prose>
    pub dropped_records: u64,
    // <llm-prose>
    /// The journal's next USN was before watchy's position.
    // </llm-prose>
    pub behind: u64,
    // <llm-prose>
    /// A journal call failed and marked the journal [`JournalUse::Unusable`].
    // </llm-prose>
    pub failed: u64,
    // <llm-prose>
    /// A previously unusable journal started working again.
    // </llm-prose>
    pub came_back: u64,
}

// <llm-prose>
/// Which journal operation failed.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalStep {
    // <llm-prose>
    /// Querying the journal's ID and USN range.
    // </llm-prose>
    Ask,
    Read,
}

// <llm-prose>
/// Whether a root reads its volume's change journal.
///
/// Only Windows does, so this is `NotNeeded` elsewhere and while a Windows root's OS
/// handles aren't open.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JournalUse {
    #[default]
    NotNeeded,
    Reading,
    // <llm-prose>
    /// The journal call in `step` failed with `error`.
    ///
    /// On ReFS, the next check then finds deletions without an event. A change whose
    /// event had a wrong path or no path can be missed.
    // </llm-prose>
    Unusable {
        step: JournalStep,
        error: Errno,
    },
}

// <llm-prose>
/// Called when a name may have been created, deleted, renamed, mounted, or unmounted.
///
/// Everything at `path` counts as changed because the kernel reuses device numbers. We
/// reread it even with a matching inode number, because another process can move a
/// directory away and back while watchy reads below it.
// </llm-prose>
pub(crate) fn push_name_hints(hints: &mut Vec<Hint>, path: &RelPath) {
    if let Some(parent) = path.parent() {
        hints.push(Hint {
            path: parent,
            scope: Scope::Listing,
            evidence: Evidence::Look,
        });
    }
    hints.push(Hint {
        path: path.clone(),
        scope: Scope::Subtree,
        evidence: Evidence::Event,
    });
}

// <llm-prose>
/// Stops after `queued` bytes or events rather than draining the queue, because other
/// processes can keep filling it.
///
/// If a read fails, the caller must still use `events`, because the kernel won't deliver
/// them again.
// </llm-prose>
pub(crate) fn read_queued<T, F>(
    queued: usize,
    events: &mut Vec<T>,
    mut read: F,
) -> Result<(), Errno>
where
    F: FnMut(&mut Vec<T>) -> Result<usize, Errno>,
{
    let mut taken = 0;
    while taken < queued {
        match read(events)? {
            0 => break,
            count => taken += count,
        }
    }
    Ok(())
}
