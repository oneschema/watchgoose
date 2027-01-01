// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A model of Linux's inotify.
//!
//! The model may generate fewer events than the real kernel, but it mustn't generate
//! extra ones. Otherwise a test could pass even when gander depends on an event that a
//! real kernel never generates.
// </llm-prose>

use crate::{
    dirs::{DirHandle, SimDirs},
    fs::{Dirent, EIO, ENOENT, ENOSPC, Effect, Place, SimFs},
    owed::{Report, Sign},
    platform::SimPlatform,
    world::SharedWorld,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    mem,
};
use watchgoose_core::{
    errno::Errno,
    inotify::{Inotify, InotifyEvent, InotifySys, MountRead, Wd},
    path::RelPath,
    stat::Ino,
};

const EVENT_BYTES: usize = 32;
// <llm-prose>
// This is far fewer than the real kernel returns, so a test can change files between two
// reads.
// </llm-prose>
const EVENTS_PER_READ: usize = 2;

#[derive(Clone, Debug)]
pub struct InotifyKernel {
    watches: BTreeMap<Wd, Ino>,
    next_wd: i32,
    queue: VecDeque<InotifyEvent>,
    pub queue_limit: usize,
    pub watch_limit: usize,
    pub failing_watches: usize,
    pub deleted_dirs_are_open: bool,
    // <llm-prose>
    // The real kernel doesn't signal renames above a mount point, so renames don't set
    // this.
    // </llm-prose>
    mount_table_changed: bool,
    unread_mounts: BTreeSet<Place>,
    pub(crate) listing: Option<RelPath>,
    // <llm-prose>
    /// Records the directory gander last put an inotify watch on at each path. Gander
    /// attributes its events to that path even if the directory moved since.
    // </llm-prose>
    pub(crate) watched_as: BTreeMap<RelPath, Ino>,
    // <llm-prose>
    /// Holds paths where something was mounted and unmounted before gander read the mount
    /// table, which generates no event (a known limit).
    // </llm-prose>
    pub(crate) unseen_mounts: BTreeSet<RelPath>,
}

impl InotifyKernel {
    pub fn watch_count(&self) -> usize {
        self.watches.len()
    }

    pub fn take_events(&mut self) -> Vec<InotifyEvent> {
        self.queue.drain(..).collect()
    }

    pub fn add_watch(&mut self, ino: Ino) -> Result<Wd, Errno> {
        if let Some(wd) = self.wd_of(ino) {
            return Ok(wd);
        }
        if self.failing_watches > 0 {
            self.failing_watches -= 1;
            return Err(ENOSPC);
        }
        if self.watches.len() >= self.watch_limit {
            return Err(ENOSPC);
        }
        let wd = Wd(self.next_wd);
        self.next_wd += 1;
        self.watches.insert(wd, ino);
        Ok(wd)
    }

    pub(crate) fn deliver(&mut self, fs: &SimFs, effect: &Effect) {
        match effect {
            Effect::Created(entry) | Effect::Linked(entry) => {
                self.name_changed(fs, entry);
            }
            Effect::Removed { entry, freed } => {
                self.name_changed(fs, entry);
                if *freed {
                    self.inode_freed(fs, entry.ino);
                }
            }
            Effect::Renamed { from, to, replaced } => {
                self.name_changed(fs, from);
                self.name_changed(fs, to);
                self.self_moved(to.ino);
                if let Some(replaced) = replaced
                    && replaced.freed
                {
                    self.inode_freed(fs, replaced.entry.ino);
                }
            }
            Effect::Exchanged { a, b } => {
                for (from, to) in [(a, b), (b, a)] {
                    self.name_changed(fs, from);
                    self.name_changed(fs, to);
                    self.self_moved(from.ino);
                }
            }
            Effect::Written(entry) | Effect::WrittenWhileOpen(entry) => {
                self.child_changed(fs, entry);
            }
            // <llm-prose>
            // The real kernel generates an event here, but gander needs it only for
            // writes through `mmap`, which the simulation doesn't have.
            // </llm-prose>
            Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => {}
            Effect::AttributesChanged(entry) => {
                self.child_changed(fs, entry);
                if fs.entries(entry.ino).is_ok()
                    && let Some(wd) = self.wd_of(entry.ino)
                {
                    self.push(InotifyEvent::SelfChanged { wd });
                }
            }
            // <llm-prose>
            // inotify generates no event for a mount. An unmount generates events for
            // inotify watches on the unmounted file system, whose inodes the simulation
            // has deleted.
            // </llm-prose>
            Effect::MountChanged(entry) => {
                self.mount_table_changed = true;
                let place = entry.place();
                // <llm-prose>
                // The signal for a mount can arrive late, after it's already unmounted.
                // </llm-prose>
                let is_late = fs.inode(entry.ino).is_none();
                if fs.is_mounted(entry) {
                    self.unread_mounts.insert(place);
                } else if self.unread_mounts.remove(&place) || is_late {
                    self.unseen_mounts.extend(fs.paths_in_root(&place));
                }
                let mut gone = Vec::new();
                self.watches.retain(|wd, ino| {
                    let is_there = fs.inode(*ino).is_some();
                    if !is_there {
                        gone.push(*wd);
                    }
                    is_there
                });
                for wd in gone {
                    self.push(InotifyEvent::Unmounted { wd });
                    self.push(InotifyEvent::Ignored { wd });
                }
            }
        }
    }

    pub(crate) fn names_change(&self, entry: &Dirent, path: &RelPath) -> bool {
        path.parent().is_some_and(|parent| self.is_watched_as(entry.dir, &parent))
    }

    pub(crate) fn reports(&self, fs: &SimFs, effect: &Effect) -> Vec<Report> {
        let (Effect::Written(entry)
        | Effect::WrittenWhileOpen(entry)
        | Effect::AttributesChanged(entry)) = effect
        else {
            return Vec::new();
        };
        let is_other_file = fs.is_mounted(entry) && !fs.is_covered_by(entry.ino, entry);
        if is_other_file || fs.is_remote(entry.dir) {
            return Vec::new();
        }
        let mut paths = fs.paths_in_root(&entry.place());
        paths.retain(|path| self.names_change(entry, path));
        paths.into_iter().map(|path| Report { path, sign: Sign::Named }).collect()
    }

    pub(crate) fn is_watched_as(&self, ino: Ino, path: &RelPath) -> bool {
        self.is_watched(ino) && self.watched_as.get(path) == Some(&ino)
    }

    pub fn is_watched(&self, ino: Ino) -> bool {
        self.wd_of(ino).is_some()
    }

    fn wd_of(&self, ino: Ino) -> Option<Wd> {
        self.watches.iter().find(|(_, watched)| **watched == ino).map(|(wd, _)| *wd)
    }

    fn name_changed(&mut self, fs: &SimFs, entry: &Dirent) {
        if let Some(wd) = self.wd_reporting(fs, entry.dir) {
            self.push(InotifyEvent::NameChanged { wd, name: entry.name.clone() });
        }
    }

    // <llm-prose>
    // A directory's inotify watch doesn't report changes to something mounted on an
    // entry, but still reports changes to the hidden original.
    // </llm-prose>
    fn child_changed(&mut self, fs: &SimFs, entry: &Dirent) {
        if (!fs.is_mounted(entry) || fs.is_covered_by(entry.ino, entry))
            && let Some(wd) = self.wd_reporting(fs, entry.dir)
        {
            self.push(InotifyEvent::ChildChanged { wd, name: entry.name.clone() });
        }
    }

    // <llm-prose>
    // A directory on a network file system is _remote_. Other machines make changes in
    // it, so this kernel generates no events for them.
    //
    // The model still generates events about the directory itself, which no test compares
    // with a real network file system.
    // </llm-prose>
    fn wd_reporting(&self, fs: &SimFs, dir: Ino) -> Option<Wd> {
        if fs.is_remote(dir) { None } else { self.wd_of(dir) }
    }

    fn self_moved(&mut self, ino: Ino) {
        if let Some(wd) = self.wd_of(ino) {
            self.push(InotifyEvent::SelfMoved { wd });
        }
    }

    fn inode_freed(&mut self, fs: &SimFs, ino: Ino) {
        if let Some(wd) = self.wd_of(ino) {
            // <llm-prose>
            // The real kernel generates `SelfMoved` and `Ignored` only once nothing keeps
            // the deleted directory or any file below it open.
            //
            // The model skips them if such a file is open, but it doesn't wait while
            // gander itself keeps the directory open. If gander removes the inotify watch
            // then, the real kernel never generates `SelfMoved`, unlike the model.
            // </llm-prose>
            if !self.deleted_dirs_are_open && !fs.is_above_open_file(ino) {
                self.push(InotifyEvent::SelfMoved { wd });
                self.push(InotifyEvent::Ignored { wd });
            }
            self.watches.remove(&wd);
        }
    }

    // <llm-prose>
    // The real kernel drops an event identical to the last one in the queue.
    // </llm-prose>
    fn push(&mut self, event: InotifyEvent) {
        if self.queue.back() == Some(&event) {
            return;
        }
        if self.queue.len() < self.queue_limit {
            self.queue.push_back(event);
        } else if self.queue.back() != Some(&InotifyEvent::Overflow) {
            self.queue.push_back(InotifyEvent::Overflow);
        }
    }
}

impl Default for InotifyKernel {
    fn default() -> Self {
        Self {
            watches: BTreeMap::new(),
            next_wd: 1,
            queue: VecDeque::new(),
            queue_limit: usize::MAX,
            watch_limit: usize::MAX,
            failing_watches: 0,
            deleted_dirs_are_open: false,
            mount_table_changed: true,
            unread_mounts: BTreeSet::new(),
            listing: None,
            watched_as: BTreeMap::new(),
            unseen_mounts: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SimInotify {
    world: SharedWorld,
}

impl SimInotify {
    pub fn new(world: SharedWorld) -> Self {
        Self { world }
    }
}

impl InotifySys<DirHandle> for SimInotify {
    fn add_watch(&mut self, dir: &DirHandle) -> Result<Wd, Errno> {
        let mut world = self.world.borrow_mut();
        let entered = world.enter_call(format_args!("inotify_add_watch"));
        let path = world.inotify.listing.take();
        if let Some(path) = &path {
            world.inotify.watched_as.remove(path);
        }
        entered?;
        let ino = dir.live_ino(&world.fs).ok_or(ENOENT)?;
        let wd = world.inotify.add_watch(ino)?;
        if let Some(path) = path {
            world.inotify.watched_as.insert(path, ino);
        }
        Ok(wd)
    }

    fn remove_watch(&mut self, wd: Wd) {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // The real call fails only if the inotify watch is already gone, so we ignore
        // errors.
        // </llm-prose>
        let _ = world.enter_call(format_args!("inotify_rm_watch {wd:?}"));
        if let Some(ino) = world.inotify.watches.remove(&wd) {
            world.inotify.watched_as.retain(|_, watched| *watched != ino);
            world.inotify.push(InotifyEvent::Ignored { wd });
        }
    }

    fn queued_bytes(&mut self) -> Result<usize, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("FIONREAD"))?;
        Ok(world.inotify.queue.len() * EVENT_BYTES)
    }

    fn read_events(&mut self, events: &mut Vec<InotifyEvent>) -> Result<usize, Errno> {
        let mut world = self.world.borrow_mut();
        let entered = world.enter_call(format_args!("read inotify"));
        let count = world.inotify.queue.len().min(EVENTS_PER_READ);
        if let Err(error) = entered {
            // <llm-prose>
            // The real `read_events` returns `EIO` when parsing fails, losing the
            // unparsed events because the kernel has already removed them from its queue.
            // </llm-prose>
            if error == EIO {
                world.inotify.queue.drain(..count);
            }
            return Err(error);
        }
        let read: Vec<InotifyEvent> = world.inotify.queue.drain(..count).collect();
        let overflows = read.iter().filter(|event| **event == InotifyEvent::Overflow);
        world.overflows_read += overflows.count();
        events.extend(read);
        Ok(count * EVENT_BYTES)
    }

    fn mounts(&mut self, read: MountRead) -> Result<Option<BTreeSet<RelPath>>, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("read mount table"))?;
        let changed = mem::replace(&mut world.inotify.mount_table_changed, false);
        Ok(match read {
            MountRead::IfChanged if !changed => None,
            MountRead::IfChanged | MountRead::Always => {
                // <llm-prose>
                // The signal for an unmount can arrive late too.
                // </llm-prose>
                for place in mem::take(&mut world.inotify.unread_mounts) {
                    if !world.fs.has_mount_at(&place) {
                        let paths = world.fs.paths_in_root(&place);
                        world.inotify.unseen_mounts.extend(paths);
                    }
                }
                Some(world.mounts_in_root())
            }
        })
    }
}

impl SimPlatform for Inotify<SimDirs, SimInotify> {}
