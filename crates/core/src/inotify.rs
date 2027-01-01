// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The Linux platform, built on inotify.
//!
//! Gander adds an inotify watch to each directory and turns its events into barrier
//! hints. The kernel queues each event before the system call that caused it returns.
//!
//! Events don't report everything:
//!
//! - When the queue is full, the kernel drops events and gander crawls.
//! - Another machine's write to an NFS file generates no event, so gander marks such
//!   paths uncovered with `Uncovered::NoEvents`. As a result, every `Normal` query looks
//!   at them before answering, and background checks look at them too.
//! - Mounting a file system generates no event, so gander also reads the kernel's mount
//!   table and asks `statx` which mount each path is on.
// </llm-prose>

use crate::{
    clock::Moment,
    dirs::{DirSys, EventSupport, Found, MountId, Observation, OpenDirs, read_names},
    errno::Errno,
    full_crawls::FullCrawls,
    path::{Name, RelPath},
    platform::{
        Barrier, Coverage, Hint, ListError, Listed, Looked, LossReason, MountState,
        Platform, Scope, WatcherStats, push_name_hints, read_queued,
    },
    stat::FileKind,
    store::Evidence,
    uncovered::Uncovered,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    mem,
};

// <llm-prose>
/// A watch descriptor returned by the kernel for an inotify watch.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Wd(pub i32);

// <llm-prose>
/// An inotify event, simplified to the cases gander distinguishes.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InotifyEvent {
    // <llm-prose>
    /// A name in the watched directory was created, deleted, or moved.
    // </llm-prose>
    NameChanged { wd: Wd, name: Name },
    // <llm-prose>
    /// The contents or attributes of an entry in the watched directory changed, or a
    /// file there that was open for writing was closed.
    // </llm-prose>
    ChildChanged { wd: Wd, name: Name },
    // <llm-prose>
    /// The attributes of the watched directory itself changed.
    // </llm-prose>
    SelfChanged { wd: Wd },
    // <llm-prose>
    /// The watched directory was moved or deleted.
    // </llm-prose>
    SelfMoved { wd: Wd },
    // <llm-prose>
    /// The watched directory's file system was unmounted from its last mount point.
    /// `Ignored` follows for the same watch.
    // </llm-prose>
    Unmounted { wd: Wd },
    // <llm-prose>
    /// The kernel removed the inotify watch because the directory was deleted, its file
    /// system was unmounted, or gander called `remove_watch`.
    // </llm-prose>
    Ignored { wd: Wd },
    // <llm-prose>
    /// The queue overflowed and the kernel dropped events.
    // </llm-prose>
    Overflow,
}

// <llm-prose>
/// Abstracts inotify calls and reading the mount table so tests can simulate the kernel.
// </llm-prose>
pub trait InotifySys<Dir> {
    // <llm-prose>
    /// Watches `dir`. If it is already watched, possibly under another path, returns the
    /// same `Wd`.
    // </llm-prose>
    fn add_watch(&mut self, dir: &Dir) -> Result<Wd, Errno>;
    fn remove_watch(&mut self, wd: Wd);
    fn queued_bytes(&mut self) -> Result<usize, Errno>;
    // <llm-prose>
    /// Appends one batch of events to `events` without blocking, and returns the bytes
    /// read (0 if the queue is empty).
    // </llm-prose>
    fn read_events(&mut self, events: &mut Vec<InotifyEvent>) -> Result<usize, Errno>;
    // <llm-prose>
    /// Returns the mount points below the root, or `None` if no mount or unmount happened
    /// since the last successful call.
    ///
    /// With `MountRead::Always`, returns them anyway because the kernel doesn't signal
    /// every change, such as renaming a directory above a mount point.
    // </llm-prose>
    fn mounts(&mut self, read: MountRead) -> Result<Option<BTreeSet<RelPath>>, Errno>;
}

// <llm-prose>
/// When to read the mount table.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountRead {
    IfChanged,
    Always,
}

// <llm-prose>
/// The Linux [`Platform`], using `D` to read the tree and `S` for inotify and the mount
/// table.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Inotify<D, S> {
    dirs: D,
    sys: S,
    watches: Watches,
    mounts: BTreeSet<RelPath>,
    // <llm-prose>
    /// Mount IDs of the root and each mount point below it, recorded from stat calls.
    // </llm-prose>
    mount_ids: BTreeMap<RelPath, MountId>,
    // <llm-prose>
    /// Paths where a stat saw a mount not explained by `mounts`. The next barrier forces
    /// a mount table read and treats these paths as replaced even if the new table omits
    /// them, because the mount may have disappeared before the read.
    // </llm-prose>
    on_unlisted_mounts: BTreeSet<RelPath>,
    had_root_watch: bool,
    events: u64,
}

impl<D: DirSys, S: InotifySys<D::Dir>> Inotify<D, S> {
    pub fn new(dirs: D, sys: S) -> Self {
        Self {
            dirs,
            sys,
            watches: Watches::default(),
            mounts: BTreeSet::new(),
            mount_ids: BTreeMap::new(),
            on_unlisted_mounts: BTreeSet::new(),
            had_root_watch: false,
            events: 0,
        }
    }

    fn read_mounts(&mut self, hints: &mut Vec<Hint>) -> Result<(), Errno> {
        let read = if self.on_unlisted_mounts.is_empty() {
            MountRead::IfChanged
        } else {
            MountRead::Always
        };
        let mounts = self.sys.mounts(read)?;
        let root = RelPath::root();
        let has_root_watch = self.watches.by_path.contains_key(&root);
        let had_root_watch = mem::replace(&mut self.had_root_watch, has_root_watch);
        let Some(mounts) = mounts else { return Ok(()) };
        let added_or_removed = self.mounts.symmetric_difference(&mounts);
        for path in added_or_removed.chain(&self.on_unlisted_mounts) {
            push_name_hints(hints, path);
        }
        // <llm-prose>
        // A mount point in both tables may have been unmounted and remounted in between.
        // A stat catches that only with a unique mount ID. Before Linux 6.8, a reusable
        // ID can repeat.
        // </llm-prose>
        for path in self.mounts.intersection(&mounts) {
            match self.mount_ids.get(path) {
                Some(MountId::Unique(_)) => hints.push(Hint {
                    path: path.clone(),
                    scope: Scope::Stat,
                    evidence: Evidence::Look,
                }),
                Some(MountId::Reusable(_)) | None => push_name_hints(hints, path),
            }
        }
        // <llm-prose>
        // The mount table doesn't show whether something else is mounted at the root. An
        // `Unmounted` event usually does, but only if the root stayed watched the whole
        // time.
        // </llm-prose>
        if self.can_miss_new_root() && !(had_root_watch && has_root_watch) {
            push_name_hints(hints, &root);
        }
        self.mounts = mounts;
        self.on_unlisted_mounts.clear();
        Ok(())
    }

    fn note_mount(&mut self, path: &RelPath, found: &Found) -> MountState {
        let Some(mount) = found.mount else { return MountState::Same };
        let (before, is_listed) = if path.is_root() {
            let before = self.mount_ids.insert(path.clone(), mount.id);
            // <llm-prose>
            // The root is always on a mount, so its first stat isn't a mount change.
            // </llm-prose>
            (before.or(Some(mount.id)), true)
        } else if mount.is_root {
            let before = self.mount_ids.insert(path.clone(), mount.id);
            (before, self.mounts.contains(path))
        } else {
            // <llm-prose>
            // A non-mount path should be on its parent's mount. If it isn't, our mount
            // records are out of date.
            // </llm-prose>
            (self.mount_ids.remove(path), self.mount_above(path) == Some(mount.id))
        };
        if !is_listed {
            self.on_unlisted_mounts.insert(path.clone());
        }
        let now = (path.is_root() || mount.is_root).then_some(mount.id);
        if before == now { MountState::Same } else { MountState::Replaced }
    }

    // <llm-prose>
    // A mount point below the root is uncovered because events don't report every change
    // to it. For example, a mounted file has no watch, and its directory's watch gets no
    // events for writes to it.
    //
    // We also check `self.mounts` because `found` can't always detect a mount, such as in
    // a sandbox that blocks `statx`.
    // </llm-prose>
    fn coverage(&self, path: &RelPath, found: &Found) -> Coverage {
        let is_mount_root = found.mount.is_some_and(|mount| mount.is_root);
        if !path.is_root() && (is_mount_root || self.mounts.contains(path)) {
            Coverage::Uncovered(Uncovered::MountPoint)
        } else {
            Coverage::Events
        }
    }

    fn mount_above(&self, path: &RelPath) -> Option<MountId> {
        if self.mount_ids.len() == 1 {
            return self.mount_ids.get(&RelPath::root()).copied();
        }
        path.ancestors().find_map(|ancestor| self.mount_ids.get(&ancestor).copied())
    }

    fn drain(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let queued = self.sys.queued_bytes().map_err(LossReason::SystemCall)?;
        let mut events = Vec::new();
        let read =
            read_queued(queued, &mut events, |events| self.sys.read_events(events));
        // <llm-prose>
        // Even if a read fails, we still process the events we got. The kernel won't
        // deliver them again, and a crawl can miss a change that leaves a file's metadata
        // unchanged.
        // </llm-prose>
        self.events += events.len() as u64;
        let dropped = events.contains(&InotifyEvent::Overflow);
        for event in events {
            self.push_hints(event, hints);
        }
        self.watches.detached.clear();
        read.map_err(LossReason::SystemCall)?;
        if dropped { Err(LossReason::EventsDropped) } else { Ok(()) }
    }

    fn push_hints(&mut self, event: InotifyEvent, hints: &mut Vec<Hint>) {
        match event {
            InotifyEvent::NameChanged { wd, name } => {
                for dir in self.watches.paths_of(wd) {
                    push_name_hints(hints, &dir.join(&name));
                }
            }
            InotifyEvent::ChildChanged { wd, name } => {
                for dir in self.watches.paths_of(wd) {
                    hints.push(Hint {
                        path: dir.join(&name),
                        scope: Scope::Stat,
                        evidence: Evidence::Event,
                    });
                }
            }
            InotifyEvent::SelfChanged { wd } => {
                for dir in self.watches.paths_of(wd) {
                    hints.push(Hint {
                        path: dir.clone(),
                        scope: Scope::Stat,
                        evidence: Evidence::Event,
                    });
                }
            }
            // <llm-prose>
            // After `Unmounted`, another file system may be mounted in its place and look
            // identical. This event can be the only sign, because mounts above the root
            // aren't in `self.mounts` and before Linux 6.8 the new mount ID may equal the
            // old one.
            // </llm-prose>
            InotifyEvent::SelfMoved { wd } | InotifyEvent::Unmounted { wd } => {
                for dir in self.watches.paths_of(wd) {
                    push_name_hints(hints, dir);
                }
            }
            InotifyEvent::Ignored { wd } => {
                for dir in self.watches.remove_wd(wd) {
                    push_name_hints(hints, &dir);
                }
            }
            InotifyEvent::Overflow => {}
        }
    }

    fn detach(&mut self, path: &RelPath) {
        if let Some(unused) = self.watches.detach(path) {
            self.sys.remove_watch(unused);
        }
    }
}

impl<D: DirSys, S: InotifySys<D::Dir>> Platform for Inotify<D, S> {
    type Root = OpenDirs<D::Dir>;

    fn moment(&mut self) -> Moment {
        Moment::now(&mut self.dirs)
    }

    fn open_root(&mut self) -> Result<OpenDirs<D::Dir>, Errno> {
        OpenDirs::open_root(&mut self.dirs)
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.read_mounts(hints).map_err(LossReason::SystemCall)?;
        self.drain(hints)
    }

    fn stat(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
    ) -> Result<Looked, Errno> {
        let Observation { observed, found } = root.stat(&mut self.dirs, path)?;
        let mount = self.note_mount(path, &found);
        if found.stat.kind != FileKind::Dir {
            self.detach(path);
        }
        let coverage = self.coverage(path, &found);
        Ok(Looked { observed, stat: found.stat, coverage, mount })
    }

    fn can_miss_new_root(&self) -> bool {
        match self.mount_ids.get(&RelPath::root()) {
            Some(MountId::Unique(_)) => false,
            Some(MountId::Reusable(_)) | None => true,
        }
    }

    fn list(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        // <llm-prose>
        // If opening fails, the directory keeps its watch because its events can be the
        // only sign of changes like a file created and deleted again.
        // </llm-prose>
        let dir = root.open(&mut self.dirs, path)?;
        let dir = root.insert(path.clone(), dir);
        // <llm-prose>
        // We add the watch before statting or listing so any change they miss still
        // generates an event.
        // </llm-prose>
        let refused = match self.sys.add_watch(dir) {
            Ok(wd) => {
                if let Some(unused) = self.watches.attach(path, wd) {
                    self.sys.remove_watch(unused);
                }
                None
            }
            Err(error) => {
                self.detach(path);
                Some(error)
            }
        };
        let support = self.dirs.event_support(dir)?;
        if support == EventSupport::Partial && full_crawls.refuses(path) {
            return Err(ListError::NeedsFullCrawls);
        }
        let found = self.dirs.stat_dir(dir)?;
        let mount = self.note_mount(path, &found);
        let coverage = match (refused, support) {
            (_, EventSupport::Partial) => Coverage::Uncovered(Uncovered::NoEvents),
            (Some(error), EventSupport::Local | EventSupport::LocalWithNotes) => {
                Coverage::Uncovered(Uncovered::Refused(error))
            }
            (None, EventSupport::Local | EventSupport::LocalWithNotes) => {
                self.coverage(path, &found)
            }
        };
        let names = read_names(&mut self.dirs, dir)?;
        Ok(Listed { stat: found.stat, names, ids: Default::default(), coverage, mount })
    }

    fn forget(&mut self, path: &RelPath) {
        self.mount_ids.remove(path);
        self.detach(path);
    }

    fn stop_watching(&mut self, path: &RelPath) {
        self.detach(path);
    }

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats {
            watches: self.watches.by_path.len(),
            events: self.events,
            ..WatcherStats::default()
        }
    }
}

// <llm-prose>
/// Several paths can share one inotify watch because `add_watch` returns the same `Wd`
/// for the same directory, for example after a bind mount.
// </llm-prose>
#[derive(Clone, Debug, Default)]
struct Watches {
    owners: BTreeSet<(Wd, RelPath)>,
    by_path: HashMap<RelPath, Wd>,
    // <llm-prose>
    /// Pairs removed since events were last read, kept so events queued before then still
    /// reach these paths.
    // </llm-prose>
    detached: BTreeSet<(Wd, RelPath)>,
}

impl Watches {
    fn paths_of(&self, wd: Wd) -> impl Iterator<Item = &RelPath> {
        paths_with(&self.owners, wd).chain(paths_with(&self.detached, wd))
    }

    fn attach(&mut self, path: &RelPath, wd: Wd) -> Option<Wd> {
        let unused = match self.by_path.get(path) {
            Some(old) if *old == wd => None,
            Some(_) | None => self.detach(path),
        };
        self.owners.insert((wd, path.clone()));
        self.by_path.insert(path.clone(), wd);
        unused
    }

    fn detach(&mut self, path: &RelPath) -> Option<Wd> {
        let wd = self.by_path.remove(path)?;
        let pair = (wd, path.clone());
        self.owners.remove(&pair);
        self.detached.insert(pair);
        paths_with(&self.owners, wd).next().is_none().then_some(wd)
    }

    fn remove_wd(&mut self, wd: Wd) -> Vec<RelPath> {
        let paths: Vec<RelPath> = paths_with(&self.owners, wd).cloned().collect();
        for path in &paths {
            self.detach(path);
        }
        paths
    }
}

fn paths_with(pairs: &BTreeSet<(Wd, RelPath)>, wd: Wd) -> impl Iterator<Item = &RelPath> {
    let pairs = pairs.range((wd, RelPath::root())..);
    pairs.take_while(move |(other, _)| *other == wd).map(|(_, path)| path)
}
