// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Simulated illumos event ports.
//!
//! An association fires at most once. The kernel can also remove one on its own, and it
//! queues that event after taking the association off the file.
// </llm-prose>

use crate::{
    dirs::{DirHandle, SimDirs},
    fs::{Dirent, EIO, ENOENT, Effect, IMAGE_TIME, Object, SimFs},
    path::SimPath,
    platform::SimPlatform,
    world::SharedWorld,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    mem,
};
use watchgoose_core::{
    dirs::MountId,
    errno::Errno,
    path::RelPath,
    ports::{
        AssociationId, FailedAllocations, FoundBy, MountTableTime, PortEvent,
        PortEventKind, PortSys, Ports, Target,
    },
    stat::{FileId, FileKind, Ino, Stat, Timestamp},
};

const EVENTS_PER_READ: usize = 2;

#[derive(Clone, Debug)]
pub struct PortKernel {
    associations: BTreeMap<AssociationId, Association>,
    // <llm-prose>
    /// Associations for files gone after a `zfs rollback`. We keep them out of
    /// `associations` so a new file with the same inode number can't fire them.
    // </llm-prose>
    orphans: BTreeSet<AssociationId>,
    queue: VecDeque<Queued>,
    pub limit: usize,
    pub overflows: usize,
    pub failing_silently: usize,
    pub failing_allocations: usize,
    pub failing_comparisons: usize,
    pub failed_allocations: FailedAllocations,
    // <llm-prose>
    /// Records whether the kernel still had an association the first time gander tried to
    /// dissociate it.
    // </llm-prose>
    pub(crate) removals: BTreeMap<AssociationId, bool>,
    pub(crate) seen_failures: FailedAllocations,
    pub has_counter: bool,
    pub mount_table: MountTableTime,
    seen_mount_table: MountTableTime,
    unheard_mounts: BTreeSet<Object>,
    ever_mounted: BTreeSet<FileId>,
    pub(crate) sent: Vec<SentEvent>,
    // <llm-prose>
    /// Associations that gander removed while they had an unread event. Gander looks at
    /// the file itself afterward.
    // </llm-prose>
    pub(crate) thrown_away: BTreeSet<AssociationId>,
    // <llm-prose>
    /// Associations that lost an event about a mount or unmount.
    // </llm-prose>
    lost_mounts: BTreeSet<AssociationId>,
    // <llm-prose>
    /// The volume that each association's file is on.
    // </llm-prose>
    volumes: BTreeMap<AssociationId, MountId>,
    pub(crate) made: BTreeSet<AssociationId>,
    pub has_mount_table: bool,
    // <llm-prose>
    /// Pauses association removals halfway through so gander can run calls in between, as
    /// on a real machine if the thread renaming or deleting the file is preempted.
    // </llm-prose>
    pub stalls_removals: bool,
    // <llm-prose>
    /// `Some` during an unmount attempt, listing the files whose associations the kernel
    /// hasn't started removing yet.
    // </llm-prose>
    unmounting: Option<VecDeque<Ino>>,
    pub has_proc: bool,
    // <llm-prose>
    /// Set during a `Scheduled::entered_early` change so only inodes that had hooks when
    /// the change started generate events.
    // </llm-prose>
    pub hooked_on_entry: Option<BTreeSet<Ino>>,
}

impl PortKernel {
    pub fn association_count(&self) -> usize {
        self.associations.len() + self.orphans.len()
    }

    pub fn stop_failing(&mut self) {
        self.failing_silently = 0;
        self.failing_allocations = 0;
        self.failing_comparisons = 0;
    }

    pub fn take_events(&mut self) -> Vec<PortEvent> {
        self.queue.drain(..).map(|queued| queued.event).collect()
    }

    // <llm-prose>
    /// Models `port_dissociate`, returning `true` if the kernel still had the
    /// association.
    ///
    /// A halfway-done removal still counts as present unless gander already read an event
    /// from it. Dissociating the association suppresses its removal event, but it still
    /// counts against `limit` until `finish_removal` drops it.
    // </llm-prose>
    pub fn dissociate(&mut self, id: AssociationId) -> bool {
        if self.orphans.remove(&id) {
            self.throw_event_away(id);
            return true;
        }
        let Some(association) = self.associations.get_mut(&id) else {
            // <llm-prose>
            // Gander doesn't use an event that ends an association while gander is
            // creating it, which is a known limit.
            // </llm-prose>
            if self.made.contains(&id) {
                self.note_thrown_away(id);
            }
            return false;
        };
        let was_armed = mem::replace(&mut association.armed, false);
        let is_removing = association.removing.is_some();
        if !is_removing {
            self.associations.remove(&id);
        }
        self.throw_event_away(id) || was_armed
    }

    fn throw_event_away(&mut self, id: AssociationId) -> bool {
        let had_event = self.queue.iter().any(|queued| queued.event.id == id);
        if had_event {
            self.note_thrown_away(id);
            self.queue.retain(|queued| queued.event.id != id);
        }
        had_event
    }

    fn note_thrown_away(&mut self, id: AssociationId) {
        self.thrown_away.insert(id);
        if self.mount_events().any(|queued| queued.event.id == id) {
            self.lost_mounts.insert(id);
        }
    }

    // <llm-prose>
    /// Returns whether an event that gander threw away was only about a volume that is gone
    /// again, or about a mount or unmount. Gander only notices those if a different file is at
    /// the path afterward (a known limit).
    // </llm-prose>
    pub(crate) fn was_about_volume(&self, fs: &SimFs, id: AssociationId) -> bool {
        self.lost_mounts.contains(&id) || !fs.has_volume(self.volumes[&id])
    }

    // <llm-prose>
    /// The association must have been made through `entry` itself, because one made
    /// through another hard link doesn't fire `Detached` when this name goes away.
    // </llm-prose>
    pub(crate) fn is_watched<K: SimPlatform>(
        &self,
        path: &RelPath,
        entry: &Dirent,
        known: &K,
    ) -> bool {
        let leads_here = |id| known.path_of(id) == Some(path);
        let current = known.association_id(path).filter(|id| leads_here(*id));
        let current = current.and_then(|id| self.associations.get(&id));
        current.is_some_and(|on| on.armed && on.entry == *entry)
            || self.queue.iter().any(|Queued { event, entry: about }| {
                about == entry && leads_here(event.id)
            })
    }

    // <llm-prose>
    /// An event for the moved directory's parent doesn't count, because it says nothing
    /// about `NameChange::contents`.
    // </llm-prose>
    pub(crate) fn reports_move(&self, effect: &Effect) -> bool {
        let Effect::Renamed { from, .. } = effect else { return false };
        let on_inode = self.on_inode(from.ino);
        on_inode.iter().any(|(_, on)| on.armed && on.entry == *from)
    }

    pub fn has_unseen_failures(&self) -> bool {
        self.failed_allocations != self.seen_failures
    }

    pub(crate) fn has_unseen_mounts(&self) -> bool {
        self.mount_table != self.seen_mount_table
    }

    pub(crate) fn has_mount_event(&self) -> bool {
        self.mount_events().next().is_some()
    }

    fn mount_events(&self) -> impl Iterator<Item = &Queued> {
        self.queue.iter().filter(|queued| match queued.event.kind {
            PortEventKind::MountChanged => true,
            PortEventKind::Modified
            | PortEventKind::AttributesOnly
            | PortEventKind::Detached => false,
        })
    }

    fn note_unheard_mount(&mut self, fs: &SimFs, entry: &Dirent) {
        let inside =
            fs.entries(entry.ino).unwrap_or_default().iter().map(|(_, ino)| *ino);
        let files = inside.chain([entry.ino]).filter_map(|ino| fs.object(ino));
        let files: Vec<Object> = files.collect();
        let id_of = |file: &Object| fs.stat_inode(file.ino).id;
        if self.mount_events().any(|queued| queued.entry.place() == entry.place()) {
            self.unheard_mounts.retain(|file| !files.contains(file));
        } else {
            // <llm-prose>
            // If no earlier file had the same `FileId`, the `stat` result is new, so
            // gander has to notice the file.
            // </llm-prose>
            let is_copy = |file: &&Object| self.ever_mounted.contains(&id_of(file));
            self.unheard_mounts.extend(files.iter().filter(is_copy));
        }
        self.ever_mounted.extend(files.iter().map(id_of));
    }

    // <llm-prose>
    /// Returns whether a mismatch on this file is excused because a mount or unmount
    /// generated no event.
    ///
    /// This is a known limit if both files have the same inode number, size, and
    /// timestamps. Only files that still have `IMAGE_TIME` are excused, so gander has to
    /// notice once one changes.
    // </llm-prose>
    pub(crate) fn is_unheard_copy(&self, fs: &SimFs, stat: &Stat) -> bool {
        fs.object_of(stat).is_some_and(|file| self.unheard_mounts.contains(&file))
            && stat.mtime == IMAGE_TIME
            && stat.ctime == IMAGE_TIME
    }

    // <llm-prose>
    /// The real kernel removes associations inside the triggering system call, so `World`
    /// treats that call as unfinished while this is true.
    // </llm-prose>
    pub(crate) fn has_removals(&self) -> bool {
        self.unmounting.is_some() || self.is_removing()
    }

    fn is_removing(&self) -> bool {
        self.associations.values().any(|association| association.removing.is_some())
    }

    pub(crate) fn finish_removal(&mut self) {
        let mut associations = self.associations.iter();
        let removing = associations.find_map(|(id, on)| Some((*id, on.removing?)));
        if let Some((id, kind)) = removing {
            self.end(id, kind);
        }
        if self.is_removing() {
            return;
        }
        match self.unmounting.as_mut().and_then(VecDeque::pop_front) {
            Some(ino) => self.changed(ino, PortEventKind::MountChanged),
            None => {
                self.unmounting = None;
                self.stalls_removals = false;
            }
        }
    }

    fn allocate(&mut self) -> bool {
        if self.failing_allocations == 0 {
            return true;
        }
        self.failing_allocations -= 1;
        self.failed_allocations.0 += 1;
        false
    }

    pub fn associate(
        &mut self,
        fs: &SimFs,
        id: AssociationId,
        path: &RelPath,
        entry: Dirent,
        expected: &Stat,
    ) {
        assert!(!self.associations.contains_key(&id), "an ID is never used again");
        // <llm-prose>
        // As with the real `port_associate`, this reports no error if nothing is watched.
        // During an unmount attempt, a file gets a new association only if it already has
        // one that the kernel isn't removing.
        // </llm-prose>
        let is_hooked = || self.watched_inodes().any(|ino| ino == entry.ino);
        let is_refused = self.unmounting.is_some() && !is_hooked();
        if !self.allocate() || is_refused {
            return;
        }
        if self.is_full() {
            self.overflows += 1;
            return;
        }
        let current = fs.stat_inode(entry.ino);
        let file = fs.object(entry.ino).expect("the file was just looked up");
        let volume = fs.inode(entry.ino).expect("the file was just looked up").mount.id;
        self.volumes.insert(id, volume);
        let path = path.clone();
        let association = Association { entry, file, path, armed: true, removing: None };
        self.associations.insert(id, association);
        self.made.insert(id);
        if self.failing_comparisons > 0 {
            self.failing_comparisons -= 1;
        } else if current.mtime != expected.mtime {
            self.fire(id, PortEventKind::Modified);
        } else if current.ctime != expected.ctime {
            self.fire(id, PortEventKind::AttributesOnly);
        }
    }

    pub(crate) fn deliver(&mut self, fs: &SimFs, effect: &Effect) {
        match effect {
            // <llm-prose>
            // The real kernel generates no event for a new file if the directory's mtime
            // didn't advance. See `event-port-create-mtime` in
            // `docs/platform-defects.md`.
            // </llm-prose>
            Effect::Created(entry) => {
                let is_file = fs.stat_inode(entry.ino).kind == FileKind::File;
                if !is_file || fs.has_later_mtime(entry.dir) {
                    self.dir_changed(fs, entry.dir);
                }
            }
            Effect::Linked(entry) => {
                self.changed(entry.ino, PortEventKind::AttributesOnly);
                self.dir_changed(fs, entry.dir);
            }
            Effect::Removed { entry, freed } => {
                self.dir_changed(fs, entry.dir);
                if *freed {
                    self.forget_inode(entry.ino);
                }
            }
            Effect::Renamed { from, to, replaced } => {
                if let Some(replaced) = replaced {
                    self.detach(&replaced.entry);
                    if replaced.freed {
                        self.forget_inode(replaced.entry.ino);
                    }
                }
                self.detach(from);
                self.dir_changed(fs, to.dir);
                self.dir_changed(fs, from.dir);
            }
            Effect::Exchanged { .. } => {
                assert!(
                    self.associations.is_empty(),
                    "scenarios for illumos don't exchange names, because it can't"
                );
            }
            Effect::MountChanged(entry) => {
                let covered =
                    self.watched_inodes().filter(|ino| fs.is_covered_by(*ino, entry));
                let gone = self.watched_inodes().filter(|ino| fs.inode(*ino).is_none());
                let ended: BTreeSet<Ino> = covered.chain(gone).collect();
                for ino in ended {
                    self.changed(ino, PortEventKind::MountChanged);
                }
                self.mount_table.0.nanos += 1;
                self.note_unheard_mount(fs, entry);
            }
            // <llm-prose>
            // Even a failed unmount attempt removes every association.
            //
            // With only one association, a badly timed `port_dissociate` keeps gander
            // from hearing about the attempt, which is a known limit. We disable stalling
            // in that case so tests don't fail on it.
            // </llm-prose>
            Effect::UnmountAttempted => {
                self.stalls_removals &= self.associations.len() > 1;
                self.unmounting = Some(self.hooked_inodes().into_iter().collect());
            }
            Effect::ClosedAfterWrite(_) | Effect::ClosedAfterDelete(_) => {}
            // <llm-prose>
            // A `zfs rollback` generates no events. Only the mount table's time changes,
            // because ZFS reapplies the mount options.
            // </llm-prose>
            Effect::RolledBack => {
                self.mount_table.0.nanos += 1;
                let gone = self.associations.extract_if(.., |_, on| !fs.exists(on.file));
                self.orphans.extend(gone.map(|(id, _)| id));
            }
            Effect::Written(entry) | Effect::WrittenWhileOpen(entry) => {
                self.inode_changed(fs, entry, PortEventKind::Modified);
            }
            Effect::WrittenWithoutName(ino) => {
                self.changed(*ino, PortEventKind::Modified);
            }
            Effect::AttributesChanged(entry) => {
                self.inode_changed(fs, entry, PortEventKind::AttributesOnly);
            }
        }
    }

    fn is_full(&self) -> bool {
        let is_gone =
            |queued: &&Queued| !self.associations.contains_key(&queued.event.id);
        let events = self.queue.iter().filter(is_gone).count();
        self.association_count() + events >= self.limit
    }

    // <llm-prose>
    /// The name may still exist when this runs, because ZFS generates delete events
    /// before deleting it.
    // </llm-prose>
    pub(crate) fn detach(&mut self, entry: &Dirent) {
        for (id, association) in self.on_inode(entry.ino) {
            let used = association.entry == *entry;
            let kind = if used {
                PortEventKind::Detached
            } else {
                PortEventKind::AttributesOnly
            };
            self.fire(id, kind);
        }
    }

    fn dir_changed(&mut self, fs: &SimFs, dir: Ino) {
        if !fs.is_remote(dir) {
            self.changed(dir, PortEventKind::Modified);
        }
    }

    // <llm-prose>
    /// A local volume can be mounted in a remote directory, and changes to its root
    /// generate events.
    // </llm-prose>
    fn inode_changed(&mut self, fs: &SimFs, entry: &Dirent, kind: PortEventKind) {
        if !(fs.is_remote(entry.dir) && fs.is_remote(entry.ino)) {
            self.changed(entry.ino, kind);
        }
    }

    fn changed(&mut self, ino: Ino, kind: PortEventKind) {
        for (id, _) in self.on_inode(ino) {
            self.fire(id, kind);
        }
    }

    // <llm-prose>
    // A new file can reuse this inode number, so we drop its old associations.
    // Associations the kernel is still removing stay because their events haven't been
    // queued yet.
    // </llm-prose>
    fn forget_inode(&mut self, ino: Ino) {
        self.associations.retain(|_, on| on.entry.ino != ino || on.removing.is_some());
    }

    // <llm-prose>
    /// Inodes with _hooks_ that report changes. `port_associate` attaches them, they
    /// don't report a change already in progress, and they stay until the association is
    /// removed.
    // </llm-prose>
    pub(crate) fn hooked_inodes(&self) -> BTreeSet<Ino> {
        self.watched_inodes().collect()
    }

    fn watched_inodes(&self) -> impl Iterator<Item = Ino> {
        let watched = self.associations.values().filter(|on| on.removing.is_none());
        watched.map(|association| association.entry.ino)
    }

    fn on_inode(&self, ino: Ino) -> Vec<(AssociationId, Association)> {
        if self.hooked_on_entry.as_ref().is_some_and(|hooked| !hooked.contains(&ino)) {
            return Vec::new();
        }
        self.associations
            .iter()
            .filter(|(_, on)| on.entry.ino == ino && on.removing.is_none())
            .map(|(id, association)| (*id, association.clone()))
            .collect()
    }

    fn fire(&mut self, id: AssociationId, kind: PortEventKind) {
        let association = self.associations.get_mut(&id).expect("the association exists");
        match kind {
            PortEventKind::Detached | PortEventKind::MountChanged => {
                association.removing = Some(kind);
                if !self.stalls_removals {
                    self.end(id, kind);
                }
            }
            PortEventKind::Modified | PortEventKind::AttributesOnly => {
                let entry = association.entry.clone();
                if mem::replace(&mut association.armed, false) {
                    self.sent.push(SentEvent {
                        id,
                        path: association.path.clone(),
                        changed: Some(entry.ino),
                    });
                    self.queue.push_back(Queued { event: PortEvent { id, kind }, entry });
                }
            }
        }
    }

    // <llm-prose>
    // The removal event replaces any unread event from the association, and isn't queued
    // if gander already read an event or dissociated the association.
    //
    // The real kernel creates this event while the association still counts against
    // `limit`, so the event is dropped if the port is full or allocation fails.
    // </llm-prose>
    fn end(&mut self, id: AssociationId, kind: PortEventKind) {
        let association = &self.associations[&id];
        let entry = association.entry.clone();
        let path = association.path.clone();
        let was_armed = association.armed;
        let queued = self.queue.iter().position(|queued| queued.event.id == id);
        if let Some(queued) = queued {
            self.queue.remove(queued);
        }
        let is_full = self.is_full();
        if was_armed || queued.is_some() {
            self.overflows += usize::from(is_full);
            if self.allocate() && !is_full {
                self.sent.push(SentEvent { id, path, changed: None });
                self.queue.push_back(Queued { event: PortEvent { id, kind }, entry });
            }
        }
        self.associations.remove(&id);
    }
}

impl Default for PortKernel {
    fn default() -> Self {
        Self {
            associations: BTreeMap::new(),
            orphans: BTreeSet::new(),
            queue: VecDeque::new(),
            limit: usize::MAX,
            overflows: 0,
            sent: Vec::new(),
            thrown_away: BTreeSet::new(),
            lost_mounts: BTreeSet::new(),
            volumes: BTreeMap::new(),
            made: BTreeSet::new(),
            failing_silently: 0,
            failing_allocations: 0,
            failing_comparisons: 0,
            failed_allocations: FailedAllocations(0),
            removals: BTreeMap::new(),
            seen_failures: FailedAllocations(0),
            has_counter: true,
            mount_table: MountTableTime(Timestamp { secs: 1, nanos: 0 }),
            seen_mount_table: MountTableTime(Timestamp { secs: 1, nanos: 0 }),
            has_mount_table: true,
            unheard_mounts: BTreeSet::new(),
            ever_mounted: BTreeSet::new(),
            stalls_removals: false,
            unmounting: None,
            has_proc: true,
            hooked_on_entry: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SentEvent {
    pub(crate) id: AssociationId,
    pub(crate) path: RelPath,
    // <llm-prose>
    /// `None` if the name changed instead of a file.
    // </llm-prose>
    pub(crate) changed: Option<Ino>,
}

#[derive(Clone, Debug)]
struct Association {
    entry: Dirent,
    file: Object,
    // <llm-prose>
    /// The path gander assumes events are about, even if the entry was already elsewhere
    /// when gander created the association.
    // </llm-prose>
    path: RelPath,
    armed: bool,
    removing: Option<PortEventKind>,
}

// <llm-prose>
/// We keep `entry` here because the association may be gone.
// </llm-prose>
#[derive(Clone, Debug)]
struct Queued {
    event: PortEvent,
    entry: Dirent,
}

#[derive(Clone, Debug)]
pub struct SimPorts {
    world: SharedWorld,
}

impl SimPorts {
    pub fn new(world: SharedWorld) -> Self {
        Self { world }
    }
}

impl PortSys<DirHandle> for SimPorts {
    fn associate(
        &mut self,
        id: AssociationId,
        target: Target<'_, DirHandle>,
        expected: &Stat,
    ) -> Result<FoundBy, Errno> {
        let Target { dir, name, path } = target;
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("port_associate {path:?}"))?;
        let found_by =
            if world.ports.has_proc { FoundBy::Directory } else { FoundBy::Path };
        let look_up = |fs: &SimFs| {
            let entry = match (found_by, name) {
                (FoundBy::Path, _) => fs.dirent(&SimPath::in_root(path)),
                (FoundBy::Directory, Some(name)) => {
                    fs.entry_in(dir.live_ino(fs).ok_or(ENOENT)?, name)
                }
                (FoundBy::Directory, None) => {
                    fs.entry_of_dir(dir.live_ino(fs).ok_or(ENOENT)?)
                }
            }?;
            let file = fs.object(entry.ino).ok_or(ENOENT)?;
            Ok::<_, Errno>((entry, file))
        };
        let found = look_up(&world.fs)?;
        // <llm-prose>
        // The real kernel looks up the name twice, and returns success without watching
        // anything if the second lookup fails or finds another file.
        // </llm-prose>
        world.wait();
        let is_same = look_up(&world.fs).is_ok_and(|again| again == found);
        if !is_same {
            return Ok(found_by);
        }
        if world.ports.failing_silently > 0 {
            world.ports.failing_silently -= 1;
            return Ok(found_by);
        }
        let world = &mut *world;
        world.ports.associate(&world.fs, id, path, found.0, expected);
        Ok(found_by)
    }

    fn capacity(&self) -> usize {
        self.world.borrow().ports.limit
    }

    fn failed_allocations(&mut self) -> Result<FailedAllocations, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("read the counter"))?;
        if !world.ports.has_counter {
            return Err(EIO);
        }
        world.ports.seen_failures = world.ports.failed_allocations;
        Ok(world.ports.failed_allocations)
    }

    fn mount_table_time(&mut self) -> Result<MountTableTime, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("stat the mount table"))?;
        if !world.ports.has_mount_table {
            return Err(EIO);
        }
        world.ports.seen_mount_table = world.ports.mount_table;
        Ok(world.ports.mount_table)
    }

    fn dissociate(&mut self, id: AssociationId) -> bool {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // `dissociate` returns `bool`, so it can't report an injected fault.
        // </llm-prose>
        let _ = world.enter_call(format_args!("port_dissociate {id:?}"));
        let was_there = world.ports.dissociate(id);
        world.ports.removals.entry(id).or_insert(was_there);
        was_there
    }

    fn read_events(&mut self, events: &mut Vec<PortEvent>) -> Result<usize, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("port_getn"))?;
        let count = world.ports.queue.len().min(EVENTS_PER_READ);
        let read = world.ports.queue.drain(..count);
        events.extend(read.map(|queued| queued.event));
        Ok(count)
    }
}

impl SimPlatform for Ports<SimDirs, SimPorts> {
    fn association_id(&self, path: &RelPath) -> Option<AssociationId> {
        self.association_id(path)
    }

    fn is_settled(&self, path: &RelPath) -> bool {
        self.is_settled(path)
    }

    fn path_of(&self, id: AssociationId) -> Option<&RelPath> {
        self.path_of(id)
    }
}
