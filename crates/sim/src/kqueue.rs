// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A model of the macOS kqueue.
//!
//! Gander registers only directories, so writing to a file doesn't post a note.
// </llm-prose>

use crate::{
    dirs::DirHandle,
    fs::{Dirent, ENOENT, Effect, SimFs},
    world::SharedWorld,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Wake, Waker},
};
use watchgoose_core::{
    errno::Errno,
    kqueue::{KqueueSys, Note, NoteKind, RegistrationId},
    stat::Ino,
};

// <llm-prose>
// We keep this small so a test can make a change between two `read_notes` calls.
// </llm-prose>
const SOURCES_PER_READ: usize = 2;

#[derive(Clone, Debug, Default)]
pub struct KqueueKernel {
    registrations: BTreeMap<RegistrationId, Registered>,
    // <llm-prose>
    /// Like the real kernel, we queue at most one note per source and keep the most
    /// severe kind.
    // </llm-prose>
    queue: VecDeque<(Source, NoteKind)>,
    wakeups: Wakeups,
}

impl KqueueKernel {
    pub fn registration_count(&self) -> usize {
        self.registrations.len()
    }

    pub(crate) fn waiting_for(&self, ino: Ino) -> Option<NoteKind> {
        let is_about = |source: &Source| match source {
            Source::Dir(id) => self.registrations[id].ino == ino,
            Source::Mounts | Source::Waker => false,
        };
        let kinds = self.queue.iter().filter(|(source, _)| is_about(source));
        kinds.map(|(_, kind)| *kind).max()
    }

    pub fn is_readable(&self) -> bool {
        !self.queue.is_empty() || self.wakeups.0.0.load(Ordering::Relaxed)
    }

    pub(crate) fn has_mount_note(&self) -> bool {
        self.queue.iter().any(|(source, _)| *source == Source::Mounts)
    }

    pub fn take_notes(&mut self) -> Vec<Note> {
        self.take(usize::MAX)
    }

    pub fn register(&mut self, id: RegistrationId, ino: Ino) {
        self.registrations.insert(id, Registered { ino, exists: true });
    }

    fn take(&mut self, sources: usize) -> Vec<Note> {
        let count = self.queue.len().min(sources);
        let read = self.queue.drain(..count).map(|(source, kind)| match source {
            Source::Dir(id) => Note::Dir { id, kind },
            Source::Mounts => Note::MountsChanged,
            Source::Waker => Note::Woken,
        });
        read.collect()
    }

    pub(crate) fn deliver(
        &mut self,
        fs: &SimFs,
        effect: &Effect,
        hides_mounts_from_parent: bool,
    ) {
        match effect {
            Effect::Created(entry) | Effect::Linked(entry) => {
                self.names_changed(fs, entry);
            }
            Effect::Removed { entry, freed } => {
                self.names_changed(fs, entry);
                if *freed {
                    self.dir_is_gone(entry.ino, NoteKind::Moved);
                }
            }
            Effect::Renamed { from, to, replaced } => {
                self.names_changed(fs, from);
                self.names_changed(fs, to);
                if let Some(replaced) = replaced
                    && replaced.freed
                {
                    self.dir_is_gone(replaced.entry.ino, NoteKind::Moved);
                }
                self.post_to(to.ino, NoteKind::Moved);
            }
            Effect::Exchanged { a, b } => {
                self.names_changed(fs, a);
                self.names_changed(fs, b);
                self.post_to(a.ino, NoteKind::Moved);
                self.post_to(b.ino, NoteKind::Moved);
            }
            Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => {}
            Effect::AttributesChanged(entry) => {
                self.post_to(entry.ino, NoteKind::Changed);
            }
            // <llm-prose>
            // On macOS, the mount point gets no note, while its parent directory got one
            // with every mount method we tried.
            // </llm-prose>
            Effect::MountChanged(entry) => {
                if fs.is_mounted(entry) && !hides_mounts_from_parent {
                    self.names_changed(fs, entry);
                }
                let registered = self.registrations.values();
                let gone: Vec<Ino> = registered
                    .filter(|dir| dir.exists && fs.inode(dir.ino).is_none())
                    .map(|dir| dir.ino)
                    .collect();
                for ino in gone {
                    self.dir_is_gone(ino, NoteKind::Revoked);
                }
                self.post(Source::Mounts, NoteKind::Changed);
            }
        }
    }

    // <llm-prose>
    // Other machines make the changes in a remote directory, so this kernel doesn't see
    // them.
    // </llm-prose>
    fn names_changed(&mut self, fs: &SimFs, entry: &Dirent) {
        if !fs.is_remote(entry.dir) {
            self.post_to(entry.dir, NoteKind::Changed);
        }
    }

    fn dir_is_gone(&mut self, ino: Ino, kind: NoteKind) {
        self.post_to(ino, kind);
        for registered in self.registrations.values_mut().filter(|dir| dir.ino == ino) {
            registered.exists = false;
        }
    }

    fn post_to(&mut self, ino: Ino, kind: NoteKind) {
        let registered = self.registrations.iter();
        let ids: Vec<RegistrationId> = registered
            .filter(|(_, dir)| dir.exists && dir.ino == ino)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.post(Source::Dir(id), kind);
        }
    }

    fn post(&mut self, source: Source, kind: NoteKind) {
        match self.queue.iter_mut().find(|(queued, _)| *queued == source) {
            Some((_, earlier)) => *earlier = (*earlier).max(kind),
            None => self.queue.push_back((source, kind)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Registered {
    ino: Ino,
    // <llm-prose>
    /// Once `exists` is `false`, `post_to` skips the registration, because a new
    /// directory can reuse the inode number before gander calls `unregister`.
    // </llm-prose>
    exists: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Dir(RegistrationId),
    Mounts,
    Waker,
}

// <llm-prose>
/// A `Waker` can be called from any thread, while the simulated world isn't thread-safe,
/// so the next `waiting` call queues the note.
// </llm-prose>
#[derive(Debug, Default)]
struct Wakeups(Arc<WokenFlag>);

impl Wakeups {
    fn waker(&self) -> Waker {
        self.0.clone().into()
    }
}

impl Clone for Wakeups {
    fn clone(&self) -> Self {
        let is_woken = self.0.0.load(Ordering::Relaxed);
        Self(Arc::new(WokenFlag(AtomicBool::new(is_woken))))
    }
}

#[derive(Debug, Default)]
struct WokenFlag(AtomicBool);

impl Wake for WokenFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueId(pub usize);

#[derive(Clone, Debug)]
pub struct SimKqueue {
    world: SharedWorld,
    queue: QueueId,
}

impl SimKqueue {
    pub fn new(world: SharedWorld) -> Self {
        let queue = world.borrow_mut().add_kqueue();
        Self { world, queue }
    }
}

impl KqueueSys<DirHandle> for SimKqueue {
    fn register(&mut self, id: RegistrationId, dir: &DirHandle) -> Result<(), Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("register {id:?}"))?;
        let ino = dir.live_ino(&world.fs).ok_or(ENOENT)?;
        world.register(self.queue, id, ino);
        Ok(())
    }

    fn unregister(&mut self, id: RegistrationId, _dir: &DirHandle) {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // Gander closes the directory next, which ends the registration anyway, so we
        // ignore any injected error.
        // </llm-prose>
        let _ = world.enter_call(format_args!("unregister {id:?}"));
        let kqueue = world.kqueue(self.queue);
        kqueue.registrations.remove(&id);
        kqueue.queue.retain(|(source, _)| *source != Source::Dir(id));
    }

    fn waiting(&mut self) -> Result<usize, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("count notes"))?;
        let kqueue = world.kqueue(self.queue);
        if kqueue.wakeups.0.0.swap(false, Ordering::Relaxed) {
            kqueue.post(Source::Waker, NoteKind::Changed);
        }
        Ok(kqueue.queue.len())
    }

    fn read_notes(&mut self, notes: &mut Vec<Note>) -> Result<usize, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("read notes"))?;
        let read = world.kqueue(self.queue).take(SOURCES_PER_READ);
        let count = read.len();
        notes.extend(read);
        Ok(count)
    }

    fn waker(&self) -> Waker {
        self.world.borrow_mut().kqueue(self.queue).wakeups.waker()
    }
}
