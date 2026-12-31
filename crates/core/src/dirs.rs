// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Defines the system calls watchy uses to read a directory tree and the open directories
//! it keeps for them.
// </llm-prose>

use crate::{
    errno::Errno,
    path::{Name, RelPath},
    stat::{FileKind, Stat, Timestamp},
};
use std::{
    collections::{BTreeSet, HashMap},
    time::Duration,
};

const ENOTDIR: Errno = Errno::from_unix(20);

// <llm-prose>
/// The system calls watchy uses to read a directory tree.
///
/// Path lookups must not follow symlinks below the root, because a symlink can point
/// outside the root. If `a` is a symlink to `/etc`, a lookup of `a/passwd` fails with
/// `ENOTDIR`.
// </llm-prose>
pub trait DirSys {
    // <llm-prose>
    /// An open directory, usually a file descriptor. It still refers to the same
    /// directory after a rename or deletion.
    // </llm-prose>
    type Dir;
    // <llm-prose>
    /// An in-progress directory listing.
    // </llm-prose>
    type Reader;

    fn now(&mut self) -> Timestamp;
    // <llm-prose>
    /// Returns the monotonic time since an arbitrary fixed point.
    ///
    /// It must include time the machine spent asleep, or watchy can miss that the system
    /// clock was set back after a sleep.
    // </llm-prose>
    fn uptime(&mut self) -> Duration;
    fn open_root(&mut self) -> Result<Self::Dir, Errno>;
    // <llm-prose>
    /// Opens the directory at `path` below `start` so watchy can watch and list it.
    ///
    /// An empty `path` means `start` itself. Without read permission, either this or
    /// `start_reading` fails with `EACCES`.
    // </llm-prose>
    fn open_dir(&mut self, start: &Self::Dir, path: &RelPath)
    -> Result<Self::Dir, Errno>;
    // <llm-prose>
    /// Opens the directory at `path` below `root` only to stat its entries. This must
    /// work without read permission.
    // </llm-prose>
    fn open_parent(
        &mut self,
        root: &Self::Dir,
        path: &RelPath,
    ) -> Result<Self::Dir, Errno>;
    // <llm-prose>
    /// Returns the metadata of `name` in `dir`, without following symlinks.
    // </llm-prose>
    fn stat_in(&mut self, dir: &Self::Dir, name: &Name) -> Result<Found, Errno>;
    fn stat_dir(&mut self, dir: &Self::Dir) -> Result<Found, Errno>;
    // <llm-prose>
    /// Starts a listing at the first entry of `dir`.
    ///
    /// On Linux, this must reopen the directory, because on btrfs a descriptor lists only
    /// the names that existed when it was opened.
    // </llm-prose>
    fn start_reading(&mut self, dir: &Self::Dir) -> Result<Self::Reader, Errno>;
    // <llm-prose>
    /// Returns the next batch of entries, excluding `.` and `..`, or `None` at the end of
    /// the directory.
    ///
    /// Any name that exists for the whole listing must appear in some batch, because
    /// watchy treats a missing name as deleted.
    // </llm-prose>
    fn read_dir(
        &mut self,
        reader: &mut Self::Reader,
    ) -> Result<Option<Vec<Entry>>, Errno>;
    fn event_support(&mut self, dir: &Self::Dir) -> Result<EventSupport, Errno>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Name,
    // <llm-prose>
    /// Metadata returned with the name by the listing.
    ///
    /// Set this only if it is identical to what `stat_in` would return. For a mount point
    /// on macOS, a listing can report the metadata of the directory underneath the mount.
    // </llm-prose>
    pub found: Option<Found>,
}

// <llm-prose>
/// The result of a stat: a file's metadata and the mount its path is on.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub stat: Stat,
    // <llm-prose>
    /// Only Linux fills this in, because inotify doesn't report mounts. It's `None` if
    /// the kernel doesn't provide it, for example before Linux 5.8.
    // </llm-prose>
    pub mount: Option<Mount>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mount {
    pub id: MountId,
    // <llm-prose>
    /// Whether the path is a mount point.
    // </llm-prose>
    pub is_root: bool,
}

// <llm-prose>
/// The kernel's ID for one mount.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountId {
    // <llm-prose>
    /// An ID that isn't reused until the system restarts. Linux has had these since
    /// version 6.8.
    // </llm-prose>
    Unique(u64),
    // <llm-prose>
    /// A later mount can get the same ID.
    // </llm-prose>
    Reusable(u64),
}

// <llm-prose>
/// How much watchy can rely on events for a directory.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSupport {
    // <llm-prose>
    /// A local file system, such as ext4 or ZFS.
    // </llm-prose>
    Local,
    // <llm-prose>
    /// APFS on macOS, where watchy also registers directories with a kqueue (see
    /// [`crate::kqueue`]).
    ///
    /// When a create, delete, or rename in a registered directory returns, a note is
    /// already posted to the kqueue. HFS+ is only `Local`, because on HFS+ a failed
    /// rename can remove a name without generating a note.
    // </llm-prose>
    LocalWithNotes,
    // <llm-prose>
    /// Watchy doesn't rely on events here, and background checks periodically reread the
    /// directory. This applies to:
    ///
    /// - file systems where a file can change without this kernel knowing, such as NFS
    /// - file systems watchy doesn't recognize
    /// - on macOS, volumes other than the one holding watchy's cookie files
    // </llm-prose>
    Partial,
}

// <llm-prose>
/// The directories one sync keeps open so files can be statted by name.
///
/// Don't reuse an `OpenDirs` across syncs, because an open directory still refers to the
/// old directory after it is renamed and replaced.
// </llm-prose>
#[derive(Debug)]
pub struct OpenDirs<D> {
    root: D,
    open: Vec<OpenDir<D>>,
    // <llm-prose>
    /// Metadata read after this sync collected its events, so `stat` can reuse it.
    // </llm-prose>
    seen: HashMap<RelPath, Observation>,
}

impl<D> OpenDirs<D> {
    // <llm-prose>
    /// This keeps a deep tree from exhausting the process's descriptors.
    // </llm-prose>
    const LIMIT: usize = 8;

    pub(crate) fn open_root<S: DirSys<Dir = D>>(dirs: &mut S) -> Result<Self, Errno> {
        let root = dirs.open_root()?;
        let observed = dirs.now();
        let found = dirs.stat_dir(&root)?;
        if found.stat.kind != FileKind::Dir {
            return Err(ENOTDIR);
        }
        let look = Observation { observed, found };
        Ok(Self {
            root,
            open: Vec::new(),
            seen: HashMap::from([(RelPath::root(), look)]),
        })
    }

    // <llm-prose>
    /// `stat` uses the same open parent, so both resolve the name in the same directory,
    /// even if the parent's path now leads to a different one.
    // </llm-prose>
    pub(crate) fn open<S: DirSys<Dir = D>>(
        &mut self,
        dirs: &mut S,
        path: &RelPath,
    ) -> Result<D, Errno> {
        self.close(path);
        if let Some((parent, name)) = path.split_last()
            && let Some(at) = self.position(&parent)
        {
            return dirs.open_dir(&self.open[at].dir, &RelPath::root().join(&name));
        }
        dirs.open_dir(&self.root, path)
    }

    pub(crate) fn insert(&mut self, path: RelPath, dir: D) -> &D {
        self.close(&path);
        self.open.retain(|open| path.is_at_or_below(&open.path));
        if self.open.len() == Self::LIMIT {
            self.open.remove(0);
        }
        self.open.push(OpenDir { path, dir });
        &self.open.last().expect("a directory was just added").dir
    }

    pub(crate) fn close_all(&mut self) {
        self.open.clear();
    }

    fn close(&mut self, path: &RelPath) {
        self.open.retain(|open| !open.path.is_at_or_below(path));
    }

    fn position(&self, path: &RelPath) -> Option<usize> {
        self.open.iter().rposition(|open| open.path == *path)
    }

    // <llm-prose>
    /// Metadata in `seen` is returned only once, because the illumos code calls this
    /// twice to find a change in between.
    // </llm-prose>
    pub(crate) fn stat<S: DirSys<Dir = D>>(
        &mut self,
        dirs: &mut S,
        path: &RelPath,
    ) -> Result<Observation, Errno> {
        if let Some(observation) = self.seen.remove(path) {
            return Ok(observation);
        }
        let observed = dirs.now();
        let found = match path.split_last() {
            None => dirs.stat_dir(&self.root)?,
            Some((parent, name)) => {
                if !parent.is_root() && self.position(&parent).is_none() {
                    let dir = dirs.open_parent(&self.root, &parent)?;
                    self.insert(parent.clone(), dir);
                }
                dirs.stat_in(self.dir(&parent), &name)?
            }
        };
        Ok(Observation { observed, found })
    }

    // <llm-prose>
    /// On illumos, the event-port code relies on `stat` to open the parent directory, so
    /// it uses `read_names`, which drops the metadata.
    // </llm-prose>
    pub(crate) fn read_entries<S: DirSys<Dir = D>>(
        &mut self,
        dirs: &mut S,
        path: &RelPath,
    ) -> Result<BTreeSet<Name>, Errno> {
        let mut reader = dirs.start_reading(self.dir(path))?;
        let mut names = Vec::new();
        loop {
            let observed = dirs.now();
            let Some(batch) = dirs.read_dir(&mut reader)? else {
                return Ok(names.into_iter().collect());
            };
            for Entry { name, found } in batch {
                let child = path.join(&name);
                match found {
                    Some(found) => {
                        self.seen.insert(child, Observation { observed, found })
                    }
                    None => self.seen.remove(&child),
                };
                names.push(name);
            }
        }
    }

    pub(crate) fn dir(&self, path: &RelPath) -> &D {
        match self.position(path) {
            Some(at) => &self.open[at].dir,
            None => {
                assert!(path.is_root(), "every other directory is opened first");
                &self.root
            }
        }
    }
}

#[derive(Debug)]
struct OpenDir<D> {
    path: RelPath,
    dir: D,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Observation {
    // <llm-prose>
    /// The time taken before reading `found`. A time taken after could make a recent
    /// write look old, and watchy could miss a second write.
    // </llm-prose>
    pub(crate) observed: Timestamp,
    pub(crate) found: Found,
}

pub(crate) fn read_names<D: DirSys>(
    dirs: &mut D,
    dir: &D::Dir,
) -> Result<BTreeSet<Name>, Errno> {
    let mut reader = dirs.start_reading(dir)?;
    let mut names = Vec::new();
    while let Some(batch) = dirs.read_dir(&mut reader)? {
        names.extend(batch.into_iter().map(|entry| entry.name));
    }
    Ok(names.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stat::{DeviceId, FileId, Gid, Ino, Permissions, Uid};
    use std::mem;

    #[derive(Debug)]
    struct SlowDirs {
        clock: i64,
        listed_metadata: bool,
    }

    impl SlowDirs {
        fn look(&mut self) -> Found {
            let time = Timestamp { secs: self.clock, nanos: 0 };
            self.clock += 10;
            let stat = Stat {
                kind: FileKind::File,
                id: FileId::from_unix(DeviceId(1), Ino(1)),
                size: 0,
                permissions: Permissions::new(0o644),
                uid: Uid(0),
                gid: Gid(0),
                nlink: 1,
                mtime: time,
                ctime: time,
                birth: None,
            };
            Found { stat, mount: None }
        }
    }

    impl DirSys for SlowDirs {
        type Dir = ();
        type Reader = bool;

        fn now(&mut self) -> Timestamp {
            Timestamp { secs: self.clock, nanos: 0 }
        }

        fn uptime(&mut self) -> Duration {
            Duration::ZERO
        }

        fn open_root(&mut self) -> Result<(), Errno> {
            Ok(())
        }

        fn open_dir(&mut self, _root: &(), _path: &RelPath) -> Result<(), Errno> {
            Ok(())
        }

        fn open_parent(&mut self, _root: &(), _path: &RelPath) -> Result<(), Errno> {
            Ok(())
        }

        fn stat_in(&mut self, _dir: &(), _name: &Name) -> Result<Found, Errno> {
            Ok(self.look())
        }

        fn stat_dir(&mut self, _dir: &()) -> Result<Found, Errno> {
            Ok(self.look())
        }

        fn start_reading(&mut self, _dir: &()) -> Result<bool, Errno> {
            Ok(true)
        }

        fn read_dir(&mut self, is_first: &mut bool) -> Result<Option<Vec<Entry>>, Errno> {
            if !mem::take(is_first) {
                return Ok(None);
            }
            let found = self.look();
            let found = self.listed_metadata.then_some(found);
            let name = Name::new(b"file").expect("name is valid");
            Ok(Some(vec![Entry { name, found }]))
        }

        fn event_support(&mut self, _dir: &()) -> Result<EventSupport, Errno> {
            Ok(EventSupport::Local)
        }
    }

    #[test]
    fn an_observation_has_a_time_from_before_the_look() {
        let file = RelPath::new(b"file").expect("path is valid");
        for listed_metadata in [false, true] {
            let mut dirs = SlowDirs { clock: 100, listed_metadata };
            let mut open = OpenDirs { root: (), open: Vec::new(), seen: HashMap::new() };
            let names = open
                .read_entries(&mut dirs, &RelPath::root())
                .expect("the directory is readable");
            assert_eq!(names.len(), 1);
            let Observation { observed, found } =
                open.stat(&mut dirs, &file).expect("the file is there");
            assert_eq!(observed, found.stat.ctime, "listed_metadata: {listed_metadata}");
        }
    }
}
