// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The Windows `Platform` implementation, built on `ReadDirectoryChangesW`.
//!
//! Watchy holds a handle on the root and asks the kernel for changes below it. Completed
//! requests arrive as a _packet_ on an I/O completion port. The thread changing a file
//! queues the packet inside its own system call, except when the kernel holds an event
//! back (see `Action::RenamedOld`).
//!
//! The kernel can report that events were lost, and watchy then runs a crawl. If a
//! request fails in another way, the watch is _dead_ and every barrier fails until
//! `open_root` reopens the root. Because an event can have a wrong path or be missing,
//! watchy also reads the volume's change journal (see `docs/design.md`).
// </llm-prose>

mod journal;

pub use journal::{JournalBatch, JournalId, JournalRecord, JournalState, Usn};

use crate::{
    clock::Moment,
    errno::{Errno, ErrnoKind},
    path::{Name, RelPath},
    platform::{
        Barrier, ChangedDirs, Coverage, FileSystem, Hint, Listed, ListedId, Looked,
        LossReason, MountState, Platform, Scope, WatcherStats, WindowsStats,
        push_name_hints,
    },
    stat::{FileId, FileKind, Stat, Timestamp},
    store::Evidence,
    uncovered::Uncovered,
};
use journal::JournalReader;
use std::{collections::BTreeMap, mem, time::Duration};

// <llm-prose>
/// The change a `WindowsEvent` reports for a path.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Added,
    Removed,
    // <llm-prose>
    /// A file's contents or metadata changed, or a directory's metadata or child names
    /// changed.
    // </llm-prose>
    Modified,
    // <llm-prose>
    /// The path was renamed away, and the kernel holds this event back until the next
    /// event (normally `RenamedNew`).
    // </llm-prose>
    RenamedOld,
    RenamedNew,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsEvent {
    pub action: Action,
    pub path: RelPath,
}

// <llm-prose>
/// The outcome of a completed request.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Events(Vec<WindowsEvent>),
    // <llm-prose>
    /// Events were lost, but the watch still works.
    // </llm-prose>
    Lost,
    // <llm-prose>
    /// The request failed for a reason that doesn't report lost events, for example
    /// because the root is being deleted.
    // </llm-prose>
    Failed(Errno),
}

// <llm-prose>
/// One entry in a directory listing.
///
/// NTFS short names such as `LONGFI~1.TXT` aren't listed, even though events report them
/// when a program uses them (see `Platform::has_unlisted_names`).
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsEntry {
    pub name: Name,
    // <llm-prose>
    /// The file's ID, if the file system lists 128-bit IDs.
    // </llm-prose>
    pub id: Option<ListedId>,
}

// <llm-prose>
/// System calls used by the Windows platform.
///
/// Implementations must report these cases as lost events (`Packet::Lost`):
///
/// - The kernel's notice that its buffer overflowed.
/// - A zero-byte packet, or a record that doesn't fit in the buffer.
/// - An event with an unknown action, or a name that isn't a `RelPath`.
///
/// A canceled request or a packet that doesn't belong to the outstanding request must be
/// reported as `Packet::Failed`, which ends the watch.
// </llm-prose>
pub trait WindowsSys {
    fn now(&mut self) -> Timestamp;
    // <llm-prose>
    /// Returns elapsed time since an arbitrary fixed point, including time spent asleep
    /// (see `DirSys::uptime`).
    // </llm-prose>
    fn uptime(&mut self) -> Duration;
    // <llm-prose>
    /// Stats whatever is now at the root's path, without using a handle.
    // </llm-prose>
    fn stat_root_path(&mut self) -> Result<Stat, Errno>;
    // <llm-prose>
    /// Opens a handle to the root's path and returns what it opened.
    ///
    /// Any open handle must be closed first. On failure, no handle is left open.
    // </llm-prose>
    fn open_handles(&mut self) -> Result<OpenedRoot, Errno>;
    // <llm-prose>
    /// Closes the handle if open. `take_packet` never returns a packet from a request
    /// that was outstanding on it.
    // </llm-prose>
    fn close_handles(&mut self);
    // <llm-prose>
    /// Starts a request if none is outstanding.
    ///
    /// If the system refuses it, the watch has ended: every later `start_request` fails
    /// too, while lookups keep working until `close_handles`.
    // </llm-prose>
    fn start_request(&mut self) -> Result<(), Errno>;
    // <llm-prose>
    /// Takes the outstanding request's packet from the port without blocking.
    ///
    /// Returns `None` only when no request is outstanding or the port reports no packet
    /// is ready. Any other port error must return `Packet::Failed`, so a broken port
    /// doesn't look like a quiet tree.
    // </llm-prose>
    fn take_packet(&mut self) -> Option<Packet>;
    // <llm-prose>
    /// Stats `path` relative to the root handle without following links or leaving a
    /// handle open.
    // </llm-prose>
    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno>;
    // <llm-prose>
    /// Lists the directory at `path`, returning its metadata from before the listing. A
    /// name can appear twice if the directory changes during the listing.
    // </llm-prose>
    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno>;
    // <llm-prose>
    /// Returns the volume's change journal ID, oldest record, and next `Usn`.
    // </llm-prose>
    fn journal_state(&mut self) -> Result<JournalState, Errno>;
    // <llm-prose>
    /// Reads one batch from `journal` starting at `from` without blocking for new
    /// records.
    ///
    /// The batch holds the file and parent directory of each record (see `JournalBatch`).
    /// Fails if the journal has a different ID, has dropped the record at `from`, or has
    /// a record that can't be interpreted.
    // </llm-prose>
    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno>;
}

// <llm-prose>
/// Details about the directory opened by `WindowsSys::open_handles`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedRoot {
    pub id: FileId,
    pub file_system: FileSystem,
}

// <llm-prose>
/// Root metadata captured by `Windows::open_root` and returned by the sync's first `stat`
/// of the root.
// </llm-prose>
#[derive(Debug)]
pub struct WindowsRoot {
    seen: Option<(Timestamp, Stat)>,
}

// <llm-prose>
/// The Windows `Platform` implementation.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Windows<S> {
    sys: S,
    watch: Watch,
    root: Option<FileId>,
    is_root_new: bool,
    peeked: Vec<Hint>,
    has_peeked_loss: bool,
    arrived: Option<Packet>,
    journal: JournalReader,
    file_system: Option<FileSystem>,
    listings_without_ids: bool,
    events: u64,
}

impl<S: WindowsSys> Windows<S> {
    pub fn new(sys: S) -> Self {
        Self {
            sys,
            watch: Watch::Unopened,
            root: None,
            is_root_new: false,
            peeked: Vec::new(),
            has_peeked_loss: false,
            arrived: None,
            journal: JournalReader::new(),
            file_system: None,
            listings_without_ids: false,
            events: 0,
        }
    }

    pub fn sys(&mut self) -> &mut S {
        &mut self.sys
    }

    fn collect(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        match self.watch {
            // <llm-prose>
            // Before the first `open_root`, there's nothing to collect and the engine
            // crawls anyway.
            // </llm-prose>
            Watch::Unopened => return Ok(()),
            Watch::Dead(error) => return Err(LossReason::SystemCall(error)),
            Watch::Live => {}
        }
        let mut barrier = Ok(());
        match self.take_packets(hints, &mut barrier) {
            Ok(()) => {
                self.journal.ask(&mut self.sys);
                barrier
            }
            Err(error) => {
                self.watch = Watch::Dead(error);
                Err(LossReason::SystemCall(error))
            }
        }
    }

    // <llm-prose>
    /// An `Err` return means the watch is dead, whereas lost events fail only `barrier`.
    // </llm-prose>
    fn take_packets(
        &mut self,
        hints: &mut Vec<Hint>,
        barrier: &mut Barrier,
    ) -> Result<(), Errno> {
        if let Some(packet) = self.arrived.take() {
            self.read_packet(packet, hints, barrier)?;
        }
        for _ in 0..2 {
            self.sys.start_request()?;
            let Some(packet) = self.sys.take_packet() else { return Ok(()) };
            self.read_packet(packet, hints, barrier)?;
        }
        self.sys.start_request()
    }

    fn read_packet(
        &mut self,
        packet: Packet,
        hints: &mut Vec<Hint>,
        barrier: &mut Barrier,
    ) -> Result<(), Errno> {
        match packet {
            Packet::Failed(error) => return Err(error),
            Packet::Lost => *barrier = Err(LossReason::EventsDropped),
            Packet::Events(events) if events.is_empty() => {
                *barrier = Err(LossReason::EventsDropped);
            }
            Packet::Events(events) => {
                self.events += events.len() as u64;
                for event in events {
                    push_hints(hints, &event);
                }
            }
        }
        Ok(())
    }

    fn reopen(&mut self, found: &Stat) -> Result<(), Errno> {
        self.sys.close_handles();
        self.arrived = None;
        self.journal.stop();
        let started = self.sys.open_handles().and_then(|opened| {
            let OpenedRoot { id, file_system } = opened;
            self.file_system = Some(file_system);
            if id != found.id {
                self.sys.close_handles();
                return Err(TRY_AGAIN);
            }
            // <llm-prose>
            // Windows records no events before the first request, so we start it before
            // the engine crawls.
            // </llm-prose>
            self.sys.start_request()
        });
        match started {
            Ok(()) => {
                self.watch = Watch::Live;
                // <llm-prose>
                // We record the journal's next `Usn` after starting the first request and
                // before the engine crawls, so the crawl sees any change below that
                // position and also catches anything the old handle's journal had
                // reported.
                // </llm-prose>
                self.journal.start(&mut self.sys);
                let old_root = self.root.replace(found.id);
                self.is_root_new |= old_root.is_some_and(|old| old != found.id);
                Ok(())
            }
            Err(error) => {
                self.watch = Watch::Dead(error);
                Err(error)
            }
        }
    }

    fn mount_state(&mut self, path: &RelPath) -> MountState {
        if path.is_root() && mem::take(&mut self.is_root_new) {
            MountState::Replaced
        } else {
            MountState::Same
        }
    }
}

impl<S: WindowsSys> Platform for Windows<S> {
    type Root = WindowsRoot;

    fn moment(&mut self) -> Moment {
        Moment::new(self.sys.uptime(), self.sys.now(), self.sys.uptime())
    }

    // <llm-prose>
    /// Verifies that the root's path still leads to the watched directory, reopening the
    /// handle if it changed or the watch is dead.
    ///
    /// If the path is missing, isn't a directory, or access is denied, this returns that
    /// error and the caller gives up the root. Any other error fails only this sync.
    // </llm-prose>
    fn open_root(&mut self) -> Result<WindowsRoot, Errno> {
        // <llm-prose>
        // An older form of Windows delete keeps the root's name in use until our handles
        // are closed.
        // </llm-prose>
        if let Watch::Dead(_) = self.watch {
            self.sys.close_handles();
        }
        let observed = self.sys.now();
        let found = self.sys.stat_root_path()?;
        if found.kind != FileKind::Dir {
            return Err(NOT_A_DIRECTORY);
        }
        match self.watch {
            Watch::Live if self.root == Some(found.id) => {}
            Watch::Live | Watch::Unopened | Watch::Dead(_) => self.reopen(&found)?,
        }
        // <llm-prose>
        // The handles match the directory `found` came from, so this stat is as good as
        // one through the handle.
        // </llm-prose>
        Ok(WindowsRoot { seen: Some((observed, found)) })
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        hints.append(&mut self.peeked);
        let has_peeked_loss = mem::take(&mut self.has_peeked_loss);
        self.collect(hints)?;
        if has_peeked_loss { Err(LossReason::EventsDropped) } else { Ok(()) }
    }

    const TICK: Option<Duration> = Some(Duration::from_millis(50));

    fn has_arrived(&mut self) -> bool {
        match self.watch {
            Watch::Unopened => return false,
            Watch::Dead(_) => return true,
            Watch::Live => {}
        }
        // <llm-prose>
        // Taking a packet reads an in-memory queue, while starting the next request calls
        // the file system, so `peek` and the barrier handle that.
        // </llm-prose>
        if self.arrived.is_none() {
            self.arrived = self.sys.take_packet();
        }
        self.arrived.is_some()
    }

    fn peek(&mut self) -> bool {
        match self.watch {
            Watch::Unopened => return false,
            Watch::Dead(_) => return true,
            Watch::Live => {}
        }
        let before = self.peeked.len();
        let mut hints = mem::take(&mut self.peeked);
        let barrier = self.collect(&mut hints);
        self.peeked = hints;
        self.has_peeked_loss |= barrier == Err(LossReason::EventsDropped);
        let has_news = self.peeked.len() > before || barrier.is_err();
        if self.peeked.len() > MOST_PEEKED_HINTS {
            self.peeked.clear();
            self.has_peeked_loss = true;
        }
        has_news
    }

    fn stat(&mut self, root: &mut WindowsRoot, path: &RelPath) -> Result<Looked, Errno> {
        let seen = if path.is_root() { root.seen.take() } else { None };
        let (observed, stat) = match seen {
            Some(seen) => seen,
            None => (self.sys.now(), self.sys.stat(path)?),
        };
        let mount = self.mount_state(path);
        Ok(Looked { observed, stat, coverage: Coverage::Events, mount })
    }

    fn list(&mut self, _root: &mut WindowsRoot, path: &RelPath) -> Result<Listed, Errno> {
        let (stat, entries) = self.sys.list(path)?;
        let mount = self.mount_state(path);
        let ids: BTreeMap<Name, ListedId> = entries
            .iter()
            .filter_map(|entry| Some((entry.name.clone(), entry.id?)))
            .collect();
        let file_system = self.file_system.expect("`open_root` has opened the handles");
        if file_system.lists_stat_ids() && ids.is_empty() && !entries.is_empty() {
            self.listings_without_ids = true;
        }
        let names = entries.into_iter().map(|entry| entry.name).collect();
        let coverage = if file_system.reports_every_delete() {
            Coverage::Events
        } else {
            Coverage::Uncovered(Uncovered::UnreportedDeletes)
        };
        Ok(Listed { stat, names, ids, coverage, mount })
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn has_unlisted_names(&self) -> bool {
        true
    }

    fn has_changed_dirs(&self) -> bool {
        self.journal.has_unread()
    }

    fn next_changed_dirs(&mut self) -> Option<ChangedDirs> {
        let dev = self.root?.dev;
        self.journal.next_part(&mut self.sys, dev)
    }

    fn watcher_stats(&self) -> WatcherStats {
        let watches = match self.watch {
            Watch::Live => 1,
            Watch::Unopened | Watch::Dead(_) => 0,
        };
        let windows = self.file_system.map(|file_system| WindowsStats {
            file_system,
            listings_without_ids: self.listings_without_ids,
            journal_losses: self.journal.losses,
        });
        WatcherStats {
            watches,
            capacity: None,
            events: self.events,
            journal: self.journal.usage(),
            windows,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Watch {
    Unopened,
    Live,
    // <llm-prose>
    /// A request or an open failed.
    ///
    /// A failed request doesn't close the handles, because a running sync still uses
    /// them, and the next `open_root` closes them. Every barrier fails with this error
    /// until `open_root` succeeds in opening them again.
    // </llm-prose>
    Dead(Errno),
}

const MOST_PEEKED_HINTS: usize = 1 << 16;

// <llm-prose>
// Win32's `ERROR_DIRECTORY` and `ERROR_BUSY`. `TRY_AGAIN` uses `ErrnoKind::Other` so
// queries retry it.
// </llm-prose>
const NOT_A_DIRECTORY: Errno = Errno::new(ErrnoKind::Gone, 267);
const TRY_AGAIN: Errno = Errno::new(ErrnoKind::Other, 170);

// <llm-prose>
/// A `Modified` event doesn't distinguish files from directories, so it gets one hint
/// that works for both. As a result, a modified file counts as changed even if its
/// metadata is unchanged.
// </llm-prose>
fn push_hints(hints: &mut Vec<Hint>, event: &WindowsEvent) {
    match event.action {
        Action::Added | Action::Removed | Action::RenamedOld | Action::RenamedNew => {
            push_name_hints(hints, &event.path);
        }
        Action::Modified => hints.push(Hint {
            path: event.path.clone(),
            scope: Scope::Listing,
            evidence: Evidence::Names,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        journal::{JOURNAL_RETRY_INTERVAL, LONGEST_JOURNAL_PAUSE},
        *,
    };
    use crate::{
        errno::JOURNAL_STUCK,
        platform::{ChangedFiles, JournalLosses, JournalStep, JournalUse},
        stat::{DeviceId, Gid, Ino, InoHigh, Permissions, Uid},
    };
    use std::collections::{BTreeSet, VecDeque};

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        StatRootPath,
        OpenHandles,
        CloseHandles,
        StartRequest,
        TakePacket,
        Stat(RelPath),
        List(RelPath),
        JournalState,
        ReadJournal(JournalId, Usn),
    }

    #[derive(Debug)]
    struct FakeSys {
        calls: Vec<Call>,
        root_path: Result<Stat, Errno>,
        handles: Result<OpenedRoot, Errno>,
        starts: VecDeque<Result<(), Errno>>,
        packets: VecDeque<Packet>,
        entries: Vec<WindowsEntry>,
        journal_states: VecDeque<Result<JournalState, Errno>>,
        journal_batches: VecDeque<Result<JournalBatch, Errno>>,
        uptime: Duration,
    }

    impl FakeSys {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                root_path: Ok(dir(1)),
                handles: Ok(OpenedRoot { id: dir(1).id, file_system: FileSystem::Ntfs }),
                starts: VecDeque::new(),
                packets: VecDeque::new(),
                entries: Vec::new(),
                journal_states: VecDeque::new(),
                journal_batches: VecDeque::new(),
                uptime: Duration::ZERO,
            }
        }

        fn replace_root(&mut self, ino: u64) {
            self.root_path = Ok(dir(ino));
            self.handles =
                Ok(OpenedRoot { id: dir(ino).id, file_system: FileSystem::Ntfs });
        }
    }

    impl WindowsSys for FakeSys {
        fn now(&mut self) -> Timestamp {
            NOW
        }

        fn uptime(&mut self) -> Duration {
            self.uptime
        }

        fn stat_root_path(&mut self) -> Result<Stat, Errno> {
            self.calls.push(Call::StatRootPath);
            self.root_path
        }

        fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
            self.calls.push(Call::OpenHandles);
            self.handles
        }

        fn close_handles(&mut self) {
            self.calls.push(Call::CloseHandles);
        }

        fn start_request(&mut self) -> Result<(), Errno> {
            self.calls.push(Call::StartRequest);
            self.starts.pop_front().unwrap_or(Ok(()))
        }

        fn take_packet(&mut self) -> Option<Packet> {
            self.calls.push(Call::TakePacket);
            self.packets.pop_front()
        }

        fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
            self.calls.push(Call::Stat(path.clone()));
            Ok(dir(1))
        }

        fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
            self.calls.push(Call::List(path.clone()));
            Ok((dir(1), self.entries.clone()))
        }

        fn journal_state(&mut self) -> Result<JournalState, Errno> {
            self.calls.push(Call::JournalState);
            self.journal_states.pop_front().unwrap_or(Err(NO_JOURNAL))
        }

        fn read_journal(
            &mut self,
            journal: JournalId,
            from: Usn,
        ) -> Result<JournalBatch, Errno> {
            self.calls.push(Call::ReadJournal(journal, from));
            self.journal_batches.pop_front().unwrap_or(Err(NO_JOURNAL))
        }
    }

    const NOW: Timestamp = Timestamp { secs: 1_000, nanos: 0 };
    const ROOT_BEING_DELETED: Errno = Errno::new(ErrnoKind::Busy, 303);
    const NOT_FOUND: Errno = Errno::new(ErrnoKind::Gone, 2);
    const NO_JOURNAL: Errno = Errno::new(ErrnoKind::Other, 1179);

    fn dir(ino: u64) -> Stat {
        Stat {
            kind: FileKind::Dir,
            id: FileId::from_unix(DeviceId(1), Ino(ino)),
            size: 0,
            permissions: Permissions::new(0o777),
            uid: Uid(0),
            gid: Gid(0),
            nlink: 1,
            mtime: Timestamp { secs: 0, nanos: 0 },
            ctime: Timestamp { secs: 0, nanos: 0 },
            birth: None,
        }
    }

    fn path(path: &str) -> RelPath {
        RelPath::new(path.as_bytes()).expect("the path is valid")
    }

    fn events(action: Action, at: &str) -> Packet {
        Packet::Events(vec![WindowsEvent { action, path: path(at) }])
    }

    fn name_hints(at: &str) -> Vec<Hint> {
        let mut hints = Vec::new();
        push_name_hints(&mut hints, &path(at));
        hints
    }

    fn opened() -> Windows<FakeSys> {
        let mut windows = Windows::new(FakeSys::new());
        windows.open_root().expect("the root opens");
        windows.sys.calls.clear();
        windows
    }

    fn later_in_the_sync() -> WindowsRoot {
        WindowsRoot { seen: None }
    }

    fn barrier(windows: &mut Windows<FakeSys>) -> (Barrier, Vec<Hint>, Vec<Call>) {
        let mut hints = Vec::new();
        let barrier = windows.barrier(&mut hints);
        (barrier, hints, mem::take(&mut windows.sys.calls))
    }

    // --- Deletions without events ---

    #[test]
    fn a_listing_is_uncovered_where_deletes_can_be_unreported() {
        let mut windows = opened();
        let mut root = later_in_the_sync();
        let listed =
            windows.list(&mut root, &RelPath::root()).expect("the listing works");
        assert_eq!(listed.coverage, Coverage::Events);

        let id = dir(2).id;
        windows.sys.root_path = Ok(dir(2));
        windows.sys.handles = Ok(OpenedRoot { id, file_system: FileSystem::Refs });
        windows.open_root().expect("the root opens");
        let listed =
            windows.list(&mut root, &RelPath::root()).expect("the listing works");
        let unreported = Coverage::Uncovered(Uncovered::UnreportedDeletes);
        assert_eq!(listed.coverage, unreported);
    }

    // --- The journal ---

    const JOURNAL: JournalId = JournalId(7);

    fn state(id: JournalId, first: i64, next: i64) -> Result<JournalState, Errno> {
        Ok(JournalState { id, first: Usn(first), next: Usn(next) })
    }

    const CHANGED_FILE: ListedId = ListedId { ino: Ino(900), ino_high: InoHigh(0) };

    fn batch(next: i64, parents: &[u64]) -> Result<JournalBatch, Errno> {
        let record = |ino: &u64| JournalRecord {
            file: CHANGED_FILE,
            parent: ListedId { ino: Ino(*ino), ino_high: InoHigh(0) },
        };
        Ok(JournalBatch {
            next: Usn(next),
            records: parents.iter().map(record).collect(),
        })
    }

    fn following_the_journal() -> Windows<FakeSys> {
        let mut sys = FakeSys::new();
        sys.handles = Ok(OpenedRoot { id: dir(1).id, file_system: FileSystem::Refs });
        sys.journal_states.push_back(state(JOURNAL, 0, 100));
        let mut windows = Windows::new(sys);
        windows.open_root().expect("the root opens");
        windows.sys.calls.clear();
        windows
    }

    fn sync_journal(windows: &mut Windows<FakeSys>) -> (Vec<Call>, ChangedDirs) {
        let (result, _, mut calls) = barrier(windows);
        assert_eq!(result, Ok(()));
        let dirs = taken(windows);
        calls.append(&mut windows.sys.calls);
        let is_about_journal = |call: &Call| match call {
            Call::JournalState | Call::ReadJournal(..) => true,
            Call::StatRootPath
            | Call::OpenHandles
            | Call::CloseHandles
            | Call::StartRequest
            | Call::TakePacket
            | Call::Stat(_)
            | Call::List(_) => false,
        };
        (calls.into_iter().filter(is_about_journal).collect(), dirs)
    }

    fn taken(windows: &mut Windows<FakeSys>) -> ChangedDirs {
        let mut all = ChangedDirs::none();
        while let Some(part) = windows.next_changed_dirs() {
            merge(&mut all, part);
        }
        assert!(!windows.has_changed_dirs(), "nothing is left");
        all
    }

    fn merge(all: &mut ChangedDirs, part: ChangedDirs) {
        match (&mut *all, part) {
            (ChangedDirs::Ids(dirs), ChangedDirs::Ids(others)) => {
                for (dir, files) in others {
                    dirs.entry(dir).or_insert_with(ChangedFiles::none).merge(files);
                }
            }
            (ChangedDirs::All, ChangedDirs::Ids(_) | ChangedDirs::All)
            | (ChangedDirs::Ids(_), ChangedDirs::All) => *all = ChangedDirs::All,
        }
    }

    fn ids(inos: &[u64]) -> ChangedDirs {
        let changed =
            |ino: &u64| (dir(*ino).id, ChangedFiles::Ids(BTreeSet::from([CHANGED_FILE])));
        ChangedDirs::Ids(inos.iter().map(changed).collect())
    }

    #[test]
    fn a_volume_that_reports_every_deletion_has_its_journal_read_too() {
        let mut sys = FakeSys::new();
        sys.journal_states.push_back(state(JOURNAL, 0, 100));
        let mut windows = Windows::new(sys);
        windows.open_root().expect("the root opens");
        windows.sys.calls.clear();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 110));
        windows.sys.journal_batches.push_back(batch(110, &[5]));
        let calls = vec![Call::JournalState, Call::ReadJournal(JOURNAL, Usn(100))];
        assert_eq!(sync_journal(&mut windows), (calls, ids(&[5])));
        assert_eq!(windows.watcher_stats().journal, JournalUse::Reading);
    }

    #[test]
    fn the_barrier_reads_the_journal_up_to_its_next_number() {
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 130));
        windows.sys.journal_batches.extend([batch(110, &[5]), batch(131, &[6, 5])]);
        let calls = vec![
            Call::JournalState,
            Call::ReadJournal(JOURNAL, Usn(100)),
            Call::ReadJournal(JOURNAL, Usn(110)),
        ];
        assert_eq!(sync_journal(&mut windows), (calls, ids(&[5, 6, 5])));
        assert_eq!(taken(&mut windows), ids(&[]));

        windows.sys.journal_states.push_back(state(JOURNAL, 0, 131));
        assert_eq!(sync_journal(&mut windows), (vec![Call::JournalState], ids(&[])));
        assert_eq!(windows.watcher_stats().journal, JournalUse::Reading);
    }

    #[test]
    fn a_journal_that_isnt_where_we_left_it_makes_every_directory_count_as_changed() {
        let none = JournalLosses::default();
        let made_again = JournalLosses { made_again: 1, ..none };
        let gaps = [
            ("made again", state(JournalId(8), 0, 3), made_again),
            ("made again, at higher numbers", state(JournalId(8), 150, 200), made_again),
            (
                "dropped records",
                state(JOURNAL, 101, 400),
                JournalLosses { dropped_records: 1, ..none },
            ),
            ("behind us", state(JOURNAL, 0, 99), JournalLosses { behind: 1, ..none }),
        ];
        for (name, found, counted) in gaps {
            let mut windows = following_the_journal();
            let found_state = found.expect("the gaps are states");
            windows.sys.journal_states.push_back(found);
            assert_eq!(
                sync_journal(&mut windows),
                (vec![Call::JournalState], ChangedDirs::All),
                "{name}"
            );
            let stats = windows.watcher_stats().windows.expect("the handles were opened");
            assert_eq!(stats.journal_losses, counted, "{name}");

            windows.sys.journal_states.push_back(state(
                found_state.id,
                0,
                found_state.next.0 + 1,
            ));
            windows.sys.journal_batches.push_back(batch(found_state.next.0 + 1, &[9]));
            let calls = vec![
                Call::JournalState,
                Call::ReadJournal(found_state.id, found_state.next),
            ];
            assert_eq!(sync_journal(&mut windows), (calls, ids(&[9])), "{name}");
        }
    }

    #[test]
    fn a_root_that_cant_be_opened_again_reads_no_journal() {
        const DENIED: Errno = Errno::new(ErrnoKind::Denied, 5);
        let mut windows = following_the_journal();
        assert_eq!(windows.watcher_stats().journal, JournalUse::Reading);
        windows.sys.replace_root(2);
        windows.sys.handles = Err(DENIED);
        assert_eq!(windows.open_root().map(|_| ()), Err(DENIED));
        assert_eq!(windows.watcher_stats().journal, JournalUse::NotNeeded);
        assert!(!windows.has_changed_dirs());
    }

    #[test]
    fn a_listing_without_ids_shows_in_the_statistics_where_ids_are_expected() {
        let name = Name::new(b"f").expect("the name is valid");
        let entry = WindowsEntry { name, id: None };
        let lists_without_ids = |file_system| {
            let mut sys = FakeSys::new();
            sys.handles = Ok(OpenedRoot { id: dir(1).id, file_system });
            sys.entries = vec![entry.clone()];
            let mut windows = Windows::new(sys);
            windows.open_root().expect("the root opens");
            windows
                .list(&mut later_in_the_sync(), &path("d"))
                .expect("the directory is there");
            let stats = windows.watcher_stats().windows.expect("the handles were opened");
            assert_eq!(stats.file_system, file_system);
            stats.listings_without_ids
        };
        assert!(lists_without_ids(FileSystem::Ntfs));
        assert!(lists_without_ids(FileSystem::Refs));
        assert!(!lists_without_ids(FileSystem::Other));
    }

    #[test]
    fn a_read_that_fails_because_of_a_gap_doesnt_end_the_reading() {
        const ENTRY_DELETED: Errno = Errno::new(ErrnoKind::Other, 1181);
        let mut windows = following_the_journal();
        windows
            .sys
            .journal_states
            .extend([state(JOURNAL, 0, 130), state(JOURNAL, 120, 131)]);
        windows.sys.journal_batches.push_back(Err(ENTRY_DELETED));
        let calls = vec![
            Call::JournalState,
            Call::ReadJournal(JOURNAL, Usn(100)),
            Call::JournalState,
        ];
        assert_eq!(sync_journal(&mut windows), (calls, ChangedDirs::All));
        assert_eq!(windows.watcher_stats().journal, JournalUse::Reading);

        windows.sys.journal_states.push_back(state(JOURNAL, 120, 132));
        windows.sys.journal_batches.push_back(batch(132, &[9]));
        let calls = vec![Call::JournalState, Call::ReadJournal(JOURNAL, Usn(131))];
        assert_eq!(sync_journal(&mut windows), (calls, ids(&[9])));
    }

    #[test]
    fn a_journal_that_fails_is_asked_again_after_a_while() {
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(Err(NO_JOURNAL));
        assert_eq!(
            sync_journal(&mut windows),
            (vec![Call::JournalState], ChangedDirs::All)
        );

        windows.sys.uptime = JOURNAL_RETRY_INTERVAL - Duration::from_millis(1);
        assert_eq!(sync_journal(&mut windows), (vec![], ids(&[])));
        windows.sys.uptime = JOURNAL_RETRY_INTERVAL;
        assert_eq!(sync_journal(&mut windows), (vec![Call::JournalState], ids(&[])));
        assert_eq!(
            windows.watcher_stats().journal,
            JournalUse::Unusable { step: JournalStep::Ask, error: NO_JOURNAL }
        );

        const DENIED: Errno = Errno::new(ErrnoKind::Denied, 5);
        let probe = vec![Call::JournalState, Call::ReadJournal(JournalId(8), Usn(40))];
        windows.sys.uptime = JOURNAL_RETRY_INTERVAL * 2;
        windows.sys.journal_states.push_back(state(JournalId(8), 0, 40));
        windows.sys.journal_batches.push_back(Err(DENIED));
        assert_eq!(sync_journal(&mut windows), (probe.clone(), ids(&[])));
        assert_eq!(
            windows.watcher_stats().journal,
            JournalUse::Unusable { step: JournalStep::Read, error: DENIED }
        );

        windows.sys.uptime = JOURNAL_RETRY_INTERVAL * 3;
        windows.sys.journal_states.push_back(state(JournalId(8), 0, 40));
        windows.sys.journal_batches.push_back(batch(40, &[]));
        assert_eq!(sync_journal(&mut windows), (probe, ChangedDirs::All));
        windows.sys.journal_states.push_back(state(JournalId(8), 0, 41));
        windows.sys.journal_batches.push_back(batch(41, &[9]));
        let calls = vec![Call::JournalState, Call::ReadJournal(JournalId(8), Usn(40))];
        assert_eq!(sync_journal(&mut windows), (calls, ids(&[9])));
    }

    #[test]
    fn a_journal_that_comes_back_and_fails_at_once_is_left_alone_for_longer() {
        const DENIED: Errno = Errno::new(ErrnoKind::Denied, 5);
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(Err(NO_JOURNAL));
        assert_eq!(
            sync_journal(&mut windows),
            (vec![Call::JournalState], ChangedDirs::All)
        );
        for round in 0..=6 {
            let pause =
                (JOURNAL_RETRY_INTERVAL * 2u32.pow(round)).min(LONGEST_JOURNAL_PAUSE);
            comes_back_after(&mut windows, pause);
            windows.sys.journal_states.push_back(state(JOURNAL, 0, 60));
            windows.sys.journal_batches.push_back(Err(DENIED));
            windows.sys.journal_states.push_back(state(JOURNAL, 0, 60));
            let calls = vec![
                Call::JournalState,
                Call::ReadJournal(JOURNAL, Usn(50)),
                Call::JournalState,
            ];
            let failure = (calls, ChangedDirs::All);
            assert_eq!(sync_journal(&mut windows), failure, "round {round}");
            assert_eq!(
                windows.watcher_stats().journal,
                JournalUse::Unusable { step: JournalStep::Read, error: DENIED }
            );
        }

        comes_back_after(&mut windows, LONGEST_JOURNAL_PAUSE);
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 60));
        windows.sys.journal_batches.push_back(batch(60, &[5]));
        assert_eq!(sync_journal(&mut windows).1, ids(&[5]), "a read works");
        windows.sys.journal_states.push_back(Err(DENIED));
        assert_eq!(sync_journal(&mut windows).1, ChangedDirs::All);
        comes_back_after(&mut windows, JOURNAL_RETRY_INTERVAL);
    }

    fn comes_back_after(windows: &mut Windows<FakeSys>, pause: Duration) {
        let failed_at = windows.sys.uptime;
        windows.sys.uptime = failed_at + pause - Duration::from_millis(1);
        assert_eq!(sync_journal(windows), (vec![], ids(&[])), "before {pause:?}");
        windows.sys.uptime = failed_at + pause;
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 50));
        windows.sys.journal_batches.push_back(batch(50, &[]));
        let probe = vec![Call::JournalState, Call::ReadJournal(JOURNAL, Usn(50))];
        assert_eq!(sync_journal(windows), (probe, ChangedDirs::All), "after {pause:?}");
    }

    #[test]
    fn a_journal_that_fails_makes_every_directory_count_as_changed_once() {
        const DENIED: Errno = Errno::new(ErrnoKind::Denied, 5);
        let stuck = Errno::new(ErrnoKind::Other, JOURNAL_STUCK);
        type Trouble = (Result<JournalState, Errno>, Option<Result<JournalBatch, Errno>>);
        let troubles: [(Trouble, JournalStep, Errno); 3] = [
            ((Err(DENIED), None), JournalStep::Ask, DENIED),
            ((state(JOURNAL, 0, 130), Some(Err(DENIED))), JournalStep::Read, DENIED),
            ((state(JOURNAL, 0, 130), Some(batch(100, &[5]))), JournalStep::Read, stuck),
        ];
        for ((found, read), step, error) in troubles {
            let mut windows = following_the_journal();
            windows.sys.journal_states.push_back(found);
            windows.sys.journal_batches.extend(read);
            assert_eq!(sync_journal(&mut windows).1, ChangedDirs::All);
            let stats = windows.watcher_stats();
            assert_eq!(stats.journal, JournalUse::Unusable { step, error });
            let losses = stats.windows.expect("the handles were opened").journal_losses;
            assert_eq!(losses, JournalLosses { failed: 1, ..JournalLosses::default() });

            assert_eq!(sync_journal(&mut windows), (vec![], ids(&[])));
        }
    }

    #[test]
    fn a_volume_without_a_journal_isnt_asked_in_each_barrier() {
        let mut sys = FakeSys::new();
        sys.handles = Ok(OpenedRoot { id: dir(1).id, file_system: FileSystem::Refs });
        let mut windows = Windows::new(sys);
        windows.open_root().expect("the root opens");
        assert_eq!(sync_journal(&mut windows), (vec![Call::JournalState], ids(&[])));
        assert_eq!(
            windows.watcher_stats().journal,
            JournalUse::Unusable { step: JournalStep::Ask, error: NO_JOURNAL }
        );
        assert_eq!(sync_journal(&mut windows), (vec![], ids(&[])));
    }

    #[test]
    fn a_peek_asks_the_journal() {
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 101));
        windows.sys.journal_batches.push_back(batch(101, &[5]));
        assert!(!windows.peek());
        assert_eq!(taken(&mut windows), ids(&[5]));
    }

    #[test]
    fn a_collection_during_a_sync_reads_no_record() {
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 110));
        windows.sys.journal_batches.push_back(batch(110, &[5]));
        let mut hints = Vec::new();
        assert_eq!(windows.collect_hints(&mut hints), Ok(()));
        let calls = mem::take(&mut windows.sys.calls);
        assert!(!calls.contains(&Call::ReadJournal(JOURNAL, Usn(100))), "{calls:?}");
        assert!(windows.has_changed_dirs());
        assert_eq!(taken(&mut windows), ids(&[5]));
    }

    #[test]
    fn each_part_is_one_read_of_the_journal() {
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 120));
        windows.sys.journal_batches.extend([batch(110, &[5]), batch(120, &[6])]);
        let (result, _, calls) = barrier(&mut windows);
        assert_eq!(result, Ok(()));
        assert!(!calls.contains(&Call::ReadJournal(JOURNAL, Usn(100))));
        assert!(windows.has_changed_dirs());
        assert_eq!(windows.next_changed_dirs(), Some(ids(&[5])));
        assert_eq!(windows.sys.calls, [Call::ReadJournal(JOURNAL, Usn(100))]);
        assert_eq!(windows.next_changed_dirs(), Some(ids(&[6])));
        assert_eq!(windows.next_changed_dirs(), None);
        assert!(!windows.has_changed_dirs());
    }

    #[test]
    fn a_directory_keeps_the_id_of_each_changed_file() {
        let record = |file: u64| JournalRecord {
            file: ListedId { ino: Ino(file), ino_high: InoHigh(3) },
            parent: ListedId { ino: Ino(5), ino_high: InoHigh(0) },
        };
        let mut windows = following_the_journal();
        windows.sys.journal_states.push_back(state(JOURNAL, 0, 110));
        let records = (0..1000).map(record).collect();
        windows
            .sys
            .journal_batches
            .push_back(Ok(JournalBatch { next: Usn(110), records }));
        let calls = vec![Call::JournalState, Call::ReadJournal(JOURNAL, Usn(100))];
        let all = ChangedFiles::Ids((0..1000).map(|file| record(file).file).collect());
        let expected = ChangedDirs::Ids(BTreeMap::from([(dir(5).id, all)]));
        assert_eq!(sync_journal(&mut windows), (calls, expected));
    }

    // --- Peeking ---

    #[test]
    fn a_peek_that_finds_nothing_only_looks_at_the_port() {
        let mut windows = opened();
        assert!(!windows.peek());
        let calls = vec![Call::StartRequest, Call::TakePacket];
        assert_eq!(mem::take(&mut windows.sys.calls), calls);
    }

    #[test]
    fn asking_for_a_packet_only_looks_at_the_port_and_keeps_it() {
        let mut windows = opened();
        assert!(!windows.has_arrived());
        windows.sys.packets.push_back(events(Action::Added, "a"));
        assert!(windows.has_arrived());
        assert!(windows.has_arrived(), "it is still there");
        let calls = mem::take(&mut windows.sys.calls);
        assert_eq!(calls, [Call::TakePacket, Call::TakePacket]);
        windows.sys.packets.push_back(events(Action::Added, "b"));
        assert!(windows.peek());
        assert!(!windows.has_arrived());
        windows.sys.packets.push_back(events(Action::Added, "c"));
        assert!(windows.has_arrived());
        let hints = [name_hints("a"), name_hints("b"), name_hints("c")].concat();
        let (barrier, found, _) = barrier(&mut windows);
        assert_eq!((barrier, found), (Ok(()), hints));
    }

    #[test]
    fn a_failure_that_has_arrived_fails_the_next_barrier() {
        for (packet, failure) in [
            (Packet::Lost, LossReason::EventsDropped),
            (Packet::Failed(NOT_FOUND), LossReason::SystemCall(NOT_FOUND)),
        ] {
            let mut windows = opened();
            windows.sys.packets.push_back(packet);
            assert!(windows.has_arrived());
            let (barrier, _, _) = barrier(&mut windows);
            assert_eq!(barrier, Err(failure));
        }
    }

    #[test]
    fn what_a_peek_finds_is_in_the_next_barrier() {
        let mut windows = opened();
        windows.sys.packets.push_back(events(Action::Added, "a"));
        assert!(windows.peek());
        assert!(!windows.peek(), "nothing new");
        windows.sys.packets.push_back(events(Action::Added, "b"));
        assert!(windows.peek());
        windows.sys.packets.push_back(events(Action::Added, "c"));
        let hints = [name_hints("a"), name_hints("b"), name_hints("c")].concat();
        let (barrier, found, _) = barrier(&mut windows);
        assert_eq!((barrier, found), (Ok(()), hints));
        let (barrier, found, _) = self::barrier(&mut windows);
        assert_eq!((barrier, found), (Ok(()), Vec::new()));
    }

    #[test]
    fn a_loss_that_a_peek_finds_fails_the_next_barrier() {
        let mut windows = opened();
        windows.sys.packets.push_back(Packet::Lost);
        assert!(windows.peek());
        let (barrier, _, _) = barrier(&mut windows);
        assert_eq!(barrier, Err(LossReason::EventsDropped));
        let (barrier, _, _) = self::barrier(&mut windows);
        assert_eq!(barrier, Ok(()));
    }

    #[test]
    fn a_dead_watch_makes_a_sync_due() {
        let mut windows = opened();
        windows.sys.packets.push_back(Packet::Failed(NOT_FOUND));
        assert!(windows.peek(), "the watch dies in this peek");
        windows.sys.calls.clear();
        assert!(windows.peek());
        assert_eq!(windows.sys.calls, Vec::new(), "a dead watch has nothing to look at");
        let (barrier, _, _) = barrier(&mut windows);
        assert_eq!(barrier, Err(LossReason::SystemCall(NOT_FOUND)));
        windows.open_root().expect("the root opens again");
        assert!(!windows.peek(), "the new watch is quiet");
    }

    #[test]
    fn peeked_hints_that_nobody_takes_become_a_loss() {
        let mut windows = opened();
        for _ in 0..=MOST_PEEKED_HINTS / 2 {
            windows.sys.packets.push_back(events(Action::Added, "a"));
            assert!(windows.peek());
        }
        let (barrier, found, _) = barrier(&mut windows);
        assert_eq!((barrier, found), (Err(LossReason::EventsDropped), Vec::new()));
    }

    // --- The barrier ---

    #[test]
    fn the_first_sync_opens_the_handles_and_starts_a_request() {
        let mut windows = Windows::new(FakeSys::new());
        assert_eq!(barrier(&mut windows), (Ok(()), Vec::new(), Vec::new()));
        let mut root = windows.open_root().expect("the root opens");
        let calls = [
            Call::StatRootPath,
            Call::CloseHandles,
            Call::OpenHandles,
            Call::StartRequest,
            Call::JournalState,
        ];
        assert_eq!(windows.sys.calls, calls);
        let looked =
            windows.stat(&mut root, &RelPath::root()).expect("the root is there");
        assert_eq!((looked.observed, looked.mount), (NOW, MountState::Same));
        assert_eq!(windows.sys.calls, calls);
        windows.stat(&mut root, &RelPath::root()).expect("the root is there");
        assert_eq!(windows.sys.calls.last(), Some(&Call::Stat(RelPath::root())));
    }

    #[test]
    fn a_quiet_barrier_only_looks_at_the_port() {
        let mut windows = opened();
        let calls = vec![Call::StartRequest, Call::TakePacket];
        assert_eq!(barrier(&mut windows), (Ok(()), Vec::new(), calls));
    }

    // <llm-prose>
    // A third packet is left for the next barrier so a busy tree can't stall this one.
    // </llm-prose>
    #[test]
    fn a_barrier_takes_two_packets_and_leaves_a_request() {
        let mut windows = opened();
        windows.sys.packets = VecDeque::from([
            events(Action::Added, "a"),
            events(Action::Removed, "d/b"),
            events(Action::Added, "later"),
        ]);
        let hints = [name_hints("a"), name_hints("d/b")].concat();
        let calls = vec![
            Call::StartRequest,
            Call::TakePacket,
            Call::StartRequest,
            Call::TakePacket,
            Call::StartRequest,
        ];
        assert_eq!(barrier(&mut windows), (Ok(()), hints, calls));

        let calls = vec![
            Call::StartRequest,
            Call::TakePacket,
            Call::StartRequest,
            Call::TakePacket,
        ];
        assert_eq!(barrier(&mut windows), (Ok(()), name_hints("later"), calls));
    }

    #[test]
    fn each_action_gives_its_hints() {
        for action in
            [Action::Added, Action::Removed, Action::RenamedOld, Action::RenamedNew]
        {
            let mut windows = opened();
            windows.sys.packets = VecDeque::from([events(action, "d/a")]);
            assert_eq!(barrier(&mut windows).1, name_hints("d/a"), "{action:?}");
        }
        let mut windows = opened();
        windows.sys.packets = VecDeque::from([events(Action::Modified, "d/a")]);
        let modified =
            Hint { path: path("d/a"), scope: Scope::Listing, evidence: Evidence::Names };
        assert_eq!(barrier(&mut windows).1, [modified]);
    }

    // --- Lost events ---

    #[test]
    fn lost_events_fail_one_barrier() {
        let mut windows = opened();
        windows.sys.packets = VecDeque::from([Packet::Lost, events(Action::Added, "a")]);
        let (failed, hints, _) = barrier(&mut windows);
        assert_eq!((failed, hints), (Err(LossReason::EventsDropped), name_hints("a")));
        assert_eq!(barrier(&mut windows).0, Ok(()));
    }

    #[test]
    fn a_packet_without_events_counts_as_a_loss() {
        let mut windows = opened();
        windows.sys.packets = VecDeque::from([Packet::Events(Vec::new())]);
        assert_eq!(barrier(&mut windows).0, Err(LossReason::EventsDropped));
    }

    // --- A dead watch ---

    #[test]
    fn a_dead_watch_fails_every_barrier_until_the_root_is_opened_again() {
        let dead = Err(LossReason::SystemCall(ROOT_BEING_DELETED));
        let kill: [fn(&mut FakeSys); 2] = [
            |sys| sys.packets = VecDeque::from([Packet::Failed(ROOT_BEING_DELETED)]),
            |sys| {
                sys.packets = VecDeque::from([events(Action::Added, "a")]);
                sys.starts = VecDeque::from([Err(ROOT_BEING_DELETED)]);
            },
        ];
        for kill in kill {
            let mut windows = opened();
            kill(&mut windows.sys);
            assert_eq!(barrier(&mut windows).0, dead);
            assert_eq!(barrier(&mut windows), (dead, Vec::new(), Vec::new()));

            windows.sys.packets.clear();
            windows.open_root().expect("the root opens");
            let calls = [
                Call::CloseHandles,
                Call::StatRootPath,
                Call::CloseHandles,
                Call::OpenHandles,
                Call::StartRequest,
                Call::JournalState,
            ];
            assert_eq!(mem::take(&mut windows.sys.calls), calls);
            assert_eq!(barrier(&mut windows).0, Ok(()));
            let looked = windows
                .stat(&mut later_in_the_sync(), &RelPath::root())
                .expect("the root is there");
            assert_eq!(looked.mount, MountState::Same);
        }
    }

    // --- The root ---

    #[test]
    fn a_root_that_is_gone_fails_without_touching_the_watch() {
        let not_a_dir = Stat { kind: FileKind::File, ..dir(1) };
        for (found, expected) in [
            (Err(NOT_FOUND), NOT_FOUND),
            (Err(ROOT_BEING_DELETED), ROOT_BEING_DELETED),
            (Ok(not_a_dir), NOT_A_DIRECTORY),
        ] {
            let mut windows = opened();
            windows.sys.root_path = found;
            assert_eq!(windows.open_root().map(|_| ()), Err(expected));
            assert_eq!(mem::take(&mut windows.sys.calls), [Call::StatRootPath]);
            assert_eq!(barrier(&mut windows).0, Ok(()));
        }
    }

    #[test]
    fn another_directory_at_the_roots_path_is_watched_and_reported_once() {
        let mut windows = opened();
        windows.open_root().expect("the root opens");
        assert_eq!(mem::take(&mut windows.sys.calls), [Call::StatRootPath]);

        windows.sys.replace_root(2);
        windows.open_root().expect("the root opens");
        let calls = [
            Call::StatRootPath,
            Call::CloseHandles,
            Call::OpenHandles,
            Call::StartRequest,
            Call::JournalState,
        ];
        assert_eq!(mem::take(&mut windows.sys.calls), calls);
        let below = windows
            .stat(&mut later_in_the_sync(), &path("a"))
            .expect("the path is there");
        assert_eq!(below.mount, MountState::Same);
        let listed = windows
            .list(&mut later_in_the_sync(), &RelPath::root())
            .expect("the root is there");
        assert_eq!(listed.mount, MountState::Replaced);
        let looked = windows
            .stat(&mut later_in_the_sync(), &RelPath::root())
            .expect("the root is there");
        assert_eq!(looked.mount, MountState::Same);
    }

    #[test]
    fn a_new_root_is_reported_after_a_dead_watch_too() {
        let mut windows = opened();
        windows.sys.packets = VecDeque::from([Packet::Failed(ROOT_BEING_DELETED)]);
        assert!(barrier(&mut windows).0.is_err());
        windows.sys.handles = Err(ROOT_BEING_DELETED);
        assert_eq!(windows.open_root().map(|_| ()), Err(ROOT_BEING_DELETED));
        let dead = Err(LossReason::SystemCall(ROOT_BEING_DELETED));
        assert_eq!(barrier(&mut windows).0, dead);

        windows.sys.replace_root(2);
        windows.open_root().expect("the root opens");
        let looked = windows
            .stat(&mut later_in_the_sync(), &RelPath::root())
            .expect("the root is there");
        assert_eq!(looked.mount, MountState::Replaced);
    }

    #[test]
    fn a_handle_on_another_directory_than_the_stat_found_fails_the_sync() {
        let mut windows = opened();
        windows.sys.root_path = Ok(dir(2));
        windows.sys.handles =
            Ok(OpenedRoot { id: dir(1).id, file_system: FileSystem::Ntfs });
        assert_eq!(windows.open_root().map(|_| ()), Err(TRY_AGAIN));
        let calls = [
            Call::StatRootPath,
            Call::CloseHandles,
            Call::OpenHandles,
            Call::CloseHandles,
        ];
        assert_eq!(mem::take(&mut windows.sys.calls), calls);
        assert_eq!(barrier(&mut windows).0, Err(LossReason::SystemCall(TRY_AGAIN)));
    }

    // --- Listings ---

    #[test]
    fn a_name_that_a_listing_has_twice_counts_once() {
        let name = |name: &str| Name::new(name.as_bytes()).expect("the name is valid");
        let entry = |long: &str| WindowsEntry { name: name(long), id: None };
        let mut windows = opened();
        windows.sys.entries = vec![entry("b"), entry("Long name.txt"), entry("b")];
        let listed = windows
            .list(&mut later_in_the_sync(), &path("d"))
            .expect("the directory is there");
        let expected = Listed {
            ids: Default::default(),
            stat: dir(1),
            names: [name("Long name.txt"), name("b")].into(),
            coverage: Coverage::Events,
            mount: MountState::Same,
        };
        assert_eq!(listed, expected);
        assert_eq!(windows.sys.calls, [Call::List(path("d"))]);
    }
}
