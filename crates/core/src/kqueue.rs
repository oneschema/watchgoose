// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Directory registrations on a macOS kqueue.
//!
//! FSEvents can deliver late events and never reports some deleted files, so gander also
//! registers directories with a kqueue. When a name in a registered directory is created,
//! deleted, or renamed, the kernel posts a note before that system call returns.
//!
//! A subdirectory is registered only if its parent is. If `a` is renamed, the kernel
//! posts no note for `a/b`, but the note for `a` ends both registrations.
// </llm-prose>

use crate::{
    directory_fds::{DirectoryFd, DirectoryFds, OwnerId},
    errno::Errno,
    path::RelPath,
    platform::{Hint, Scope, push_name_hints, read_queued},
    stat::Timestamp,
    store::Evidence,
};
use std::{collections::BTreeMap, ops::Bound, task::Waker};

// <llm-prose>
/// Identifies one registration. IDs are never reused.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistrationId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Note {
    Dir {
        id: RegistrationId,
        kind: NoteKind,
    },
    // <llm-prose>
    /// Something on this machine was mounted, unmounted, or had its mount options
    /// changed. Gander requests this because a mount point gets no note of its own.
    // </llm-prose>
    MountsChanged,
    // <llm-prose>
    /// The roots sharing a `DirectoryFds` are over its limit. `DirectoryFds` wakes each
    /// root with this note because only a root's own sync can end its registrations.
    // </llm-prose>
    Woken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoteKind {
    // <llm-prose>
    /// A name in the directory was created, deleted, renamed, or replaced, something was
    /// mounted on a subdirectory, or the directory's metadata changed.
    // </llm-prose>
    Changed,
    // <llm-prose>
    /// The directory was renamed, deleted, or replaced. `watchgoose-sys` also maps notes
    /// with unknown flags here to be safe.
    // </llm-prose>
    Moved,
    // <llm-prose>
    /// The directory's file system was unmounted.
    // </llm-prose>
    Revoked,
}

// <llm-prose>
/// The kqueue interface used by gander, where `Dir` represents an open directory.
// </llm-prose>
pub trait KqueueSys<Dir> {
    // <llm-prose>
    /// Registers `dir`, even if its path no longer resolves to it.
    ///
    /// Closing `dir` ends the registration and discards unread notes, so keep `dir` open
    /// until `unregister`.
    // </llm-prose>
    fn register(&mut self, id: RegistrationId, dir: &Dir) -> Result<(), Errno>;

    // <llm-prose>
    /// Ends the registration and discards its unread notes.
    // </llm-prose>
    fn unregister(&mut self, id: RegistrationId, dir: &Dir);

    // <llm-prose>
    /// Returns the number of unread notes in the queue, possibly overcounting.
    ///
    /// The queue holds at most one `MountsChanged`, one `Woken`, and one note per
    /// registered directory. Changes to a directory coalesce into its note, keeping the
    /// most severe kind: `Revoked`, then `Moved`, then `Changed`.
    // </llm-prose>
    fn waiting(&mut self) -> Result<usize, Errno>;

    // <llm-prose>
    /// Appends one batch of dequeued notes to `notes` without blocking and returns the
    /// count.
    ///
    /// The queue is FIFO, and coalescing a new change into a note preserves its position,
    /// so reading as many notes as `waiting` reported drains every note that was queued
    /// then.
    // </llm-prose>
    fn read_notes(&mut self, notes: &mut Vec<Note>) -> Result<usize, Errno>;

    // <llm-prose>
    /// Returns a `Waker` that any thread can call to post `Note::Woken` to the queue.
    // </llm-prose>
    fn waker(&self) -> Waker;
}

#[derive(Debug)]
pub(crate) struct Registrations<K, D> {
    kqueue: Option<OwnedKqueue<K>>,
    // <llm-prose>
    /// If a directory is in this map, so are all of its ancestors.
    // </llm-prose>
    by_path: BTreeMap<RelPath, Registered<D>>,
    // <llm-prose>
    /// The last entry is the newest registration, which has no registered descendants.
    // </llm-prose>
    paths: BTreeMap<RegistrationId, RelPath>,
    next_id: RegistrationId,
    fds: DirectoryFds,
    // <llm-prose>
    /// Hints for directories that gander _gave up_ by ending their registrations. Ending
    /// a registration discards unread notes, so gander still has to look at those
    /// directories.
    // </llm-prose>
    given_up: Vec<Hint>,
    pub(crate) notes: u64,
}

impl<K: KqueueSys<D>, D> Registrations<K, D> {
    pub(crate) fn new(sys: Option<K>, fds: DirectoryFds) -> Self {
        let kqueue = sys.map(|sys| {
            let owner = fds.add_owner(sys.waker());
            OwnedKqueue { sys, owner }
        });
        Self {
            kqueue,
            by_path: BTreeMap::new(),
            paths: BTreeMap::new(),
            next_id: RegistrationId(1),
            fds,
            given_up: Vec::new(),
            notes: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.by_path.len()
    }

    pub(crate) fn contains(&self, path: &RelPath) -> bool {
        self.by_path.contains_key(path)
    }

    pub(crate) fn dir_at(&self, path: &RelPath) -> Option<&D> {
        self.by_path.get(path).map(|registered| &registered.dir)
    }

    fn is_below_registered(&self, path: &RelPath) -> bool {
        path.parent().is_none_or(|parent| self.contains(&parent))
    }

    // <llm-prose>
    /// Panics if `path` is already registered. Because this can fail silently, callers
    /// check with `contains`.
    // </llm-prose>
    pub(crate) fn add(&mut self, path: &RelPath, dir: D) {
        assert!(!self.contains(path), "the old registration is given up first");
        if !self.is_below_registered(path) {
            return;
        }
        let Some(OwnedKqueue { sys, .. }) = &mut self.kqueue else { return };
        let Some(fd) = self.fds.take() else { return };
        let id = self.next_id;
        self.next_id = RegistrationId(id.0 + 1);
        if sys.register(id, &dir).is_ok() {
            self.paths.insert(id, path.clone());
            self.by_path.insert(path.clone(), Registered { id, dir, _fd: fd });
        }
    }

    pub(crate) fn give_up(&mut self, path: &RelPath) {
        for path in self.forget(path) {
            self.given_up.push(Hint {
                path,
                scope: Scope::Shallow,
                evidence: Evidence::Names,
            });
        }
    }

    // <llm-prose>
    /// Unlike `give_up`, this records no hints, so it's for a directory that is gone or
    /// can't be statted.
    // </llm-prose>
    pub(crate) fn forget(&mut self, top: &RelPath) -> Vec<RelPath> {
        let doomed = paths_below(&self.by_path, top);
        for path in &doomed {
            let registered = self.by_path.remove(path).expect("the path was just found");
            self.paths.remove(&registered.id);
            let kqueue = self.kqueue.as_mut().expect("something was registered");
            kqueue.sys.unregister(registered.id, &registered.dir);
        }
        doomed
    }

    // <llm-prose>
    /// Call this only when the process has run out of file descriptors, because it always
    /// lowers the shared limit and gives up a quarter of this root's registrations
    /// (rounded up).
    // </llm-prose>
    pub(crate) fn make_room(&mut self, now: Timestamp) {
        let own = self.len().div_ceil(4);
        self.fds.run_out(now);
        for _ in 0..own {
            self.give_up_newest();
        }
        self.fds.wake_owners_if_over_limit();
    }

    fn give_up_newest(&mut self) {
        let newest = self.paths.last_key_value().map(|(_, path)| path.clone());
        self.give_up(&newest.expect("something is registered"));
    }

    pub(crate) fn take_own_hints(&mut self, hints: &mut Vec<Hint>) {
        hints.append(&mut self.given_up);
    }

    // <llm-prose>
    /// Pushes hints for all notes queued before this call. Directories given up here
    /// leave their hints for `take_own_hints`.
    // </llm-prose>
    pub(crate) fn drain(
        &mut self,
        now: Timestamp,
        hints: &mut Vec<Hint>,
    ) -> Result<(), Errno> {
        self.fds.recover(now);
        let drained = self.read_waiting(hints);
        while self.fds.is_over_limit() && self.len() > 0 {
            self.give_up_newest();
        }
        // <llm-prose>
        // A failed drain may have missed a note that a directory was replaced, and a stat
        // can't always catch that because a new directory can reuse the inode number.
        // </llm-prose>
        if drained.is_err() {
            self.give_up(&RelPath::root());
        }
        drained
    }

    fn read_waiting(&mut self, hints: &mut Vec<Hint>) -> Result<(), Errno> {
        let Some(OwnedKqueue { sys, .. }) = &mut self.kqueue else { return Ok(()) };
        let waiting = sys.waiting()?;
        let mut notes = Vec::new();
        let outcome = read_queued(waiting, &mut notes, |notes| sys.read_notes(notes));
        // <llm-prose>
        // Earlier reads already dequeued these notes, so we process them even after a
        // failure. A crawl doesn't make up for a lost `Revoked` note, because a new file
        // system can look like the unmounted one.
        // </llm-prose>
        self.notes += notes.len() as u64;
        for note in notes {
            self.push_hints(note, hints);
        }
        outcome
    }

    fn push_hints(&mut self, note: Note, hints: &mut Vec<Hint>) {
        let (id, kind) = match note {
            Note::Dir { id, kind } => (id, kind),
            // <llm-prose>
            // This note doesn't say where the mount changed, and we don't rely on the
            // mount point's parent getting a note.
            // </llm-prose>
            Note::MountsChanged => {
                hints.extend(self.by_path.keys().map(|path| Hint {
                    path: path.clone(),
                    scope: Scope::Stat,
                    evidence: Evidence::Look,
                }));
                return;
            }
            Note::Woken => return,
        };
        let Some(path) = self.paths.get(&id).cloned() else { return };
        match kind {
            NoteKind::Changed => hints.push(Hint {
                path,
                scope: Scope::Shallow,
                evidence: Evidence::Names,
            }),
            // <llm-prose>
            // In the meantime, gander may have read a different directory at `path`, or a
            // new file system that looks like the old one may now be there.
            // </llm-prose>
            NoteKind::Moved | NoteKind::Revoked => {
                push_name_hints(hints, &path);
                self.give_up(&path);
            }
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl<K: KqueueSys<D> + Clone, D: Clone> Clone for Registrations<K, D> {
    fn clone(&self) -> Self {
        let kqueue = self.kqueue.clone();
        let owner =
            kqueue.as_ref().map(|OwnedKqueue { sys, owner }| (*owner, sys.waker()));
        let (fds, taken) = self.fds.separate_copy(owner, self.len());
        let by_path = self.by_path.iter().zip(taken).map(
            |((path, Registered { id, dir, .. }), fd)| {
                (path.clone(), Registered { id: *id, dir: dir.clone(), _fd: fd })
            },
        );
        Self {
            kqueue,
            by_path: by_path.collect(),
            paths: self.paths.clone(),
            next_id: self.next_id,
            fds,
            given_up: self.given_up.clone(),
            notes: self.notes,
        }
    }
}

impl<K, D> Drop for Registrations<K, D> {
    fn drop(&mut self) {
        if let Some(OwnedKqueue { owner, .. }) = &self.kqueue {
            self.fds.remove_owner(*owner);
        }
    }
}

fn paths_below<T>(map: &BTreeMap<RelPath, T>, top: &RelPath) -> Vec<RelPath> {
    let paths = map.range((Bound::Included(top), Bound::Unbounded)).map(|(path, _)| path);
    paths.take_while(|path| path.is_at_or_below(top)).cloned().collect()
}

#[derive(Clone, Debug)]
struct OwnedKqueue<K> {
    sys: K,
    owner: OwnerId,
}

// <llm-prose>
/// `dir` must come before `_fd` so it is closed before `_fd` stops counting it.
// </llm-prose>
#[derive(Debug)]
struct Registered<D> {
    id: RegistrationId,
    dir: D,
    _fd: DirectoryFd,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory_fds::OpenFileLimits;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::Wake,
    };

    const ERROR: Errno = Errno::from_unix(5);

    fn path(path: &str) -> RelPath {
        RelPath::new(path.as_bytes()).expect("path is valid")
    }

    fn shallow(path: &RelPath) -> Hint {
        Hint { path: path.clone(), scope: Scope::Shallow, evidence: Evidence::Names }
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp { secs, nanos: 0 }
    }

    #[derive(Clone, Debug, Default)]
    struct FailsLater {
        note: Option<Note>,
    }

    impl KqueueSys<()> for FailsLater {
        fn register(&mut self, _id: RegistrationId, _dir: &()) -> Result<(), Errno> {
            Ok(())
        }

        fn unregister(&mut self, _id: RegistrationId, _dir: &()) {}

        fn waiting(&mut self) -> Result<usize, Errno> {
            Ok(2)
        }

        fn read_notes(&mut self, notes: &mut Vec<Note>) -> Result<usize, Errno> {
            notes.push(self.note.take().ok_or(ERROR)?);
            Ok(1)
        }

        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }
    }

    #[test]
    fn notes_from_before_a_failure_count() {
        for kind in [NoteKind::Changed, NoteKind::Moved, NoteKind::Revoked] {
            let note = Some(Note::Dir { id: RegistrationId(2), kind });
            let sys = FailsLater { note };
            let fds = DirectoryFds::at_most(5);
            let mut registrations = Registrations::new(Some(sys), fds.clone());
            let [root, a, a_b, b] = ["", "a", "a/b", "b"].map(path);
            for path in [&root, &a, &a_b, &b] {
                registrations.add(path, ());
            }
            let mut hints = Vec::new();
            assert_eq!(registrations.drain(at(0), &mut hints), Err(ERROR));
            assert_eq!(registrations.notes, 1);
            registrations.take_own_hints(&mut hints);
            let mut expected = Vec::new();
            let given_up = match kind {
                NoteKind::Changed => {
                    expected.push(shallow(&a));
                    [&root, &a, &a_b, &b]
                }
                NoteKind::Moved | NoteKind::Revoked => {
                    push_name_hints(&mut expected, &a);
                    [&a, &a_b, &root, &b]
                }
            };
            expected.extend(given_up.map(shallow));
            assert_eq!(hints, expected);
            assert_eq!((registrations.len(), fds.used()), (0, 0));
        }
    }

    #[test]
    fn a_directory_is_only_registered_below_a_registered_one() {
        let fds = DirectoryFds::at_most(5);
        let mut registrations = Registrations::new(Some(FailsLater::default()), fds);
        let [root, a, a_b] = ["", "a", "a/b"].map(path);
        for (path, is_registered) in
            [(&root, true), (&a_b, false), (&a, true), (&a_b, true)]
        {
            registrations.add(path, ());
            assert_eq!(registrations.contains(path), is_registered, "{path:?}");
        }
    }

    #[test]
    fn directories_that_are_given_up_are_looked_at() {
        let fds = DirectoryFds::at_most(9);
        let sys = Some(FailsLater::default());
        let mut registrations = Registrations::new(sys, fds.clone());
        let all = ["", "a", "a/b", "b", "b/c"].map(path);
        for path in &all {
            registrations.add(path, ());
        }
        registrations.give_up(&all[1]);
        assert_eq!((registrations.len(), fds.used()), (3, 3));
        registrations.make_room(at(0));
        assert_eq!((registrations.len(), fds.limit()), (2, 2));
        let mut hints = Vec::new();
        registrations.take_own_hints(&mut hints);
        assert_eq!(hints, [&all[1], &all[2], &all[4]].map(shallow));
    }

    #[test]
    fn nothing_is_registered_without_a_kqueue() {
        let fds = DirectoryFds::at_most(0);
        assert!(fds.is_off() && !DirectoryFds::at_most(1).is_off());
        assert!(!DirectoryFds::automatic().is_off());
        let mut registrations = Registrations::<FailsLater, ()>::new(None, fds);
        let root = RelPath::root();
        registrations.add(&root, ());
        assert!(!registrations.contains(&root));
        let mut hints = Vec::new();
        assert_eq!((registrations.drain(at(0), &mut hints), hints), (Ok(()), Vec::new()));
    }

    #[test]
    fn a_copy_of_the_registrations_has_its_own_limit() {
        let all = ["", "a", "b"].map(path);
        let original = || {
            let fds = DirectoryFds::at_most(4);
            let mut original = Registrations::new(Some(FailsLater::default()), fds);
            for path in &all {
                original.add(path, ());
            }
            original.give_up(&all[2]);
            original.add(&all[2], ());
            original
        };
        let count = |registrations: &Registrations<FailsLater, ()>| {
            let fds = &registrations.fds;
            (registrations.len(), fds.used(), fds.limit(), fds.owners())
        };
        let whole = (3, 3, 4, vec![OwnerId(0)]);

        let mut first = original();
        let mut copy = first.clone();
        assert_eq!((count(&first), count(&copy)), (whole.clone(), whole.clone()));
        let mut hints = Vec::new();
        copy.take_own_hints(&mut hints);
        assert_eq!(hints, [shallow(&all[2])]);
        drop(copy);
        assert_eq!(count(&first), whole);
        let copy = first.clone();
        first.forget(&all[1]);
        first.fds.run_out(at(0));
        assert_eq!(count(&first), (2, 2, 1, vec![OwnerId(0)]));
        assert_eq!(count(&copy), whole);

        let first = original();
        let mut copy = first.clone();
        copy.add(&path("c"), ());
        copy.forget(&all[1]);
        copy.forget(&all[2]);
        assert_eq!(count(&copy), (2, 2, 4, vec![OwnerId(0)]));
        assert_eq!(count(&first), whole);
        let fds = first.fds.clone();
        drop(first);
        assert_eq!((fds.used(), fds.owners()), (0, Vec::new()));
        assert_eq!(count(&copy), (2, 2, 4, vec![OwnerId(0)]));
    }

    #[test]
    #[should_panic(expected = "no other root shares the limit")]
    fn registrations_with_a_shared_limit_arent_copied() {
        let fds = DirectoryFds::at_most(4);
        let [one, _two] = [(); 2].map(|()| {
            Registrations::<_, ()>::new(Some(FailsLater::default()), fds.clone())
        });
        let _ = one.clone();
    }

    #[derive(Debug, Default)]
    struct Wakeups(AtomicUsize);

    impl Wake for Wakeups {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn owners_hear_that_they_have_too_many() {
        let fds = DirectoryFds::at_most(1_000);
        let wakeups = Arc::new(Wakeups::default());
        let count = || wakeups.0.load(Ordering::Relaxed);
        let owner = fds.add_owner(wakeups.clone().into());
        let taken: Vec<_> = (0..100).map(|_| fds.take()).collect();
        let fit = |process| fds.fit(OpenFileLimits { process, system: None });
        fit(200);
        assert_eq!((fds.limit(), count()), (150, 0));
        fit(100);
        assert_eq!(
            (fds.limit(), count()),
            (75, 1),
            "the process may open fewer files now"
        );

        fit(10_240);
        let sys = Some(FailsLater::default());
        let mut other = Registrations::new(sys, fds.clone());
        other.make_room(at(0));
        assert_eq!((fds.limit(), count()), (75, 2));
        fds.remove_owner(owner);
        other.make_room(at(0));
        assert_eq!(count(), 2, "the watch is over");
        drop(taken);
    }
}
