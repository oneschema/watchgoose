// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The simulated kernel's in-memory file system.
//!
//! The system clock and uptime move only when an `Op` moves them.
// </llm-prose>

use crate::path::SimPath;
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    time::Duration,
};
use unicode_normalization::UnicodeNormalization;
use watchgoose_core::{
    dirs::{Mount, MountId},
    errno::Errno,
    path::{Name, RelPath},
    platform::ListedId,
    stat::{
        DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat, Timestamp, Uid,
    },
};

pub const EPERM: Errno = Errno::from_unix(1);
pub const ENOENT: Errno = Errno::from_unix(2);
pub const EIO: Errno = Errno::from_unix(5);
pub const EBADF: Errno = Errno::from_unix(9);
pub const EACCES: Errno = Errno::from_unix(13);
pub const EBUSY: Errno = Errno::from_unix(16);
pub const EEXIST: Errno = Errno::from_unix(17);
pub const EXDEV: Errno = Errno::from_unix(18);
pub const ENOTDIR: Errno = Errno::from_unix(20);
pub const EISDIR: Errno = Errno::from_unix(21);
pub const EINVAL: Errno = Errno::from_unix(22);
pub const EMFILE: Errno = Errno::from_unix(24);
pub const ENOSPC: Errno = Errno::from_unix(28);
pub const ENOTEMPTY: Errno = Errno::from_unix(39);
pub const ELOOP: Errno = Errno::from_unix(40);

// <llm-prose>
/// The top directory of the simulated file system.
///
/// Gander watches `root` inside it so tests can also change files outside the watched
/// tree.
// </llm-prose>
pub const TOP: Ino = Ino(1);

// <llm-prose>
/// How `SimFs` matches entry names.
///
/// Both variants preserve case. `Insensitive` ignores case only for ASCII letters, and
/// ignores Unicode normalization like APFS.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseRule {
    Sensitive,
    Insensitive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InodeReuse {
    // <llm-prose>
    /// Tests choose this to simulate another process keeping every deleted directory
    /// open.
    // </llm-prose>
    Never,
    AtOnce,
    // <llm-prose>
    /// Reuses an inode number only after the system clock has moved past the deletion
    /// time, so a new file doesn't normally share both the inode number and ctime of a
    /// deleted one.
    ///
    /// The illumos tests need this, because gander may notice a new file at a path only
    /// if one of the two differs.
    // </llm-prose>
    WithNewTimestamp,
}

#[derive(Clone, Debug)]
pub struct Inode {
    pub body: Body,
    pub permissions: Permissions,
    pub nlink: u64,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    mtime_before: Timestamp,
    pub version: Version,
    generation: Generation,
    pub mount: Mount,
    is_remote: bool,
}

// <llm-prose>
/// Stands in for a file's contents. Every write assigns a new version, even when `stat`
/// doesn't change.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Generation(u64);

// <llm-prose>
/// Identifies one file across inode reuse. An `Ino` alone can later belong to another
/// file, so the checker records excuses with `Object`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Object {
    pub ino: Ino,
    generation: Generation,
}

#[derive(Clone, Debug)]
pub enum Body {
    File,
    Symlink,
    Dir { entries: Vec<(Name, Ino)> },
}

// <llm-prose>
/// An operation on `SimFs`. Paths are relative to `TOP`, so paths inside the watched tree
/// start with `root/`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Create(SimPath),
    Mkdir(SimPath),
    Symlink(SimPath),
    Link(SimPath, SimPath),
    Remove(SimPath),
    Rename(SimPath, SimPath),
    Exchange(SimPath, SimPath),
    Write(SimPath),
    // <llm-prose>
    /// Writes to a file without changing its timestamps, as a write through a memory
    /// mapping can on Windows.
    ///
    /// Fails with `EPERM` if the file has several hard links, because gander can't find
    /// the other hard links after such a write (a known limit).
    // </llm-prose>
    WriteKeepingTimes(SimPath),
    // <llm-prose>
    /// The first `Open` that succeeds gets `Descriptor(0)`, the next gets
    /// `Descriptor(1)`, and so on.
    // </llm-prose>
    Open(SimPath),
    // <llm-prose>
    /// Does nothing once the file's last hard link is removed, because the write can't be
    /// observed.
    // </llm-prose>
    WriteOpen(Descriptor),
    Close(Descriptor),
    Chmod(SimPath, Permissions),
    // <llm-prose>
    /// On illumos, creating a file in a directory with an mtime in the future generates
    /// no event.
    // </llm-prose>
    SetMtimeAhead(SimPath, Duration),
    // <llm-prose>
    /// Advances uptime and the system clock. If `SimFs::clock_drift` is nonzero, the
    /// system clock advances by slightly more or less.
    // </llm-prose>
    AdvanceClock(Duration),
    TurnBackClock(Duration),
    SetClockAhead(Duration),
    // <llm-prose>
    /// Mounts a new file system over a file or directory, hiding what was there until
    /// `Unmount`.
    ///
    /// Over a file, the mount is one empty file. Over a directory, the mount has an empty
    /// file for each entry of that directory, even for subdirectories.
    // </llm-prose>
    Mount(SimPath),
    Unmount(SimPath),
    // <llm-prose>
    /// No files change, but illumos still removes the associations on the file system.
    // </llm-prose>
    FailToUnmount,
    // <llm-prose>
    /// `World` handles this and `SimFs` ignores it.
    // </llm-prose>
    FailInPorts(PortFailure, usize),
    TakeSnapshot,
    // <llm-prose>
    /// Reverts every file and its timestamps to the last snapshot without generating any
    /// events, like `zfs rollback`.
    // </llm-prose>
    RollBack,
}

impl Op {
    // <llm-prose>
    /// Returns `true` if this `Op` normally succeeds with no effects. Tests treat any
    /// other `Op` that has no effects as a no-op.
    // </llm-prose>
    pub fn is_silent(&self) -> bool {
        match self {
            Self::AdvanceClock(_)
            | Self::TurnBackClock(_)
            | Self::SetClockAhead(_)
            | Self::FailInPorts(..)
            | Self::TakeSnapshot
            | Self::Open(_)
            | Self::Close(_) => true,
            Self::Create(_)
            | Self::Mkdir(_)
            | Self::Symlink(_)
            | Self::Link(..)
            | Self::Remove(_)
            | Self::Rename(..)
            | Self::Exchange(..)
            | Self::Write(_)
            | Self::WriteKeepingTimes(_)
            | Self::WriteOpen(_)
            | Self::Chmod(..)
            | Self::SetMtimeAhead(..)
            | Self::Mount(_)
            | Self::Unmount(_)
            | Self::FailToUnmount
            | Self::RollBack => false,
        }
    }
}

// <llm-prose>
/// Timestamp given to mounted file systems. Real file system images often have fixed
/// timestamps, so two mounted in turn can look identical to `stat`.
// </llm-prose>
pub const IMAGE_TIME: Timestamp = Timestamp { secs: 1, nanos: 0 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartsPerMillion(pub i32);

impl PartsPerMillion {
    fn applied_to(self, step: Duration) -> Duration {
        let difference = step.mul_f64(f64::from(self.0.unsigned_abs()) / 1e6);
        if self.0 < 0 { step - difference } else { step + difference }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortFailure {
    // <llm-prose>
    /// The kernel runs out of memory, so a new association, or the event of one that the
    /// kernel removes, is lost.
    // </llm-prose>
    Allocation,
    // <llm-prose>
    /// The kernel watches the file but skips the timestamp comparison, so a change
    /// between gander's `stat` and the call generates no event.
    // </llm-prose>
    Comparison,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileIds {
    Ntfs,
    Refs,
}

// <llm-prose>
/// Extracts the inode number from `id`. No inode has number 0, so a low half of 0 means a
/// directory with ReFS's ID shape.
// </llm-prose>
pub fn ino_of(id: FileId) -> Ino {
    if id.ino == Ino(0) { Ino(id.ino_high.0) } else { id.ino }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor(pub usize);

// <llm-prose>
/// Entries stay in `SimFs::open` after `Op::Close`, because `Descriptor` indexes into it.
// </llm-prose>
#[derive(Clone, Debug)]
struct OpenFile {
    file: Object,
    // <llm-prose>
    /// `dir` and `name` follow renames and exchanges. Once the opened entry is removed,
    /// both keep their last values even if the file has other hard links.
    // </llm-prose>
    dir: Object,
    name: Name,
    is_name_removed: bool,
    made_in: Option<Object>,
    has_written: bool,
    is_closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirent {
    pub dir: Ino,
    pub name: Name,
    pub ino: Ino,
}

impl Dirent {
    pub fn place(&self) -> Place {
        Place { dir: self.dir, name: self.name.clone() }
    }
}

// <llm-prose>
/// A name in a directory, whether or not it exists. Without an inode number, it stays the
/// same when a mount changes what the name refers to.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub(crate) dir: Ino,
    pub(crate) name: Name,
}

impl Place {
    fn with(self, ino: Ino) -> Dirent {
        Dirent { dir: self.dir, name: self.name, ino }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub entry: Dirent,
    pub freed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Created(Dirent),
    Linked(Dirent),
    Removed {
        entry: Dirent,
        freed: bool,
    },
    Renamed {
        from: Dirent,
        to: Dirent,
        replaced: Option<Replaced>,
    },
    Exchanged {
        a: Dirent,
        b: Dirent,
    },
    Written(Dirent),
    // <llm-prose>
    /// The `Dirent` tracks renames and exchanges of the opened entry, and keeps its last
    /// value if that entry is removed.
    // </llm-prose>
    WrittenWhileOpen(Dirent),
    // <llm-prose>
    /// Like `WrittenWhileOpen`, except the opened entry's directory has been deleted
    /// while the file still exists under another name.
    // </llm-prose>
    WrittenWithoutName(Ino),
    ClosedAfterWrite(Ino),
    // <llm-prose>
    /// The last descriptor closed for a file whose last name was removed while open. The
    /// `Ino` is the directory where the file was created. If that directory is gone,
    /// there is no effect.
    // </llm-prose>
    ClosedAfterDelete(Ino),
    AttributesChanged(Dirent),
    // <llm-prose>
    /// The `Dirent` has the inode that the name now refers to.
    // </llm-prose>
    MountChanged(Dirent),
    UnmountAttempted,
    RolledBack,
}

// <llm-prose>
/// Mount points aren't saved, because a snapshot and a rollback both fail while anything
/// is mounted.
// </llm-prose>
#[derive(Clone, Debug)]
struct Snapshot {
    inodes: BTreeMap<Ino, Inode>,
    free: BTreeMap<Ino, Timestamp>,
}

// <llm-prose>
/// The simulated file system.
///
/// File timestamps are rounded down to a multiple of `granularity`, so two writes can
/// give a file the same mtime and ctime.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct SimFs {
    inodes: BTreeMap<Ino, Inode>,
    free: BTreeMap<Ino, Timestamp>,
    next_ino: u64,
    case: CaseRule,
    now: Duration,
    uptime: Duration,
    // <llm-prose>
    /// How much faster the system clock runs than uptime during `Op::AdvanceClock`.
    // </llm-prose>
    pub clock_drift: PartsPerMillion,
    granularity: Duration,
    next_id: u64,
    pub inode_reuse: InodeReuse,
    reuse_mount_ids: bool,
    // <llm-prose>
    /// When true, some directories created by `Op::Mkdir` are _remote_, as if on a
    /// network file system.
    ///
    /// A new directory is remote if its parent is, or if its inode number is 1 modulo 3.
    // </llm-prose>
    pub has_remote_dirs: bool,
    // <llm-prose>
    /// When true, renaming over a name that differs in case keeps the new spelling, as on
    /// Windows (measured on ReFS), rather than the replaced one, as on APFS.
    // </llm-prose>
    pub keeps_given_spelling: bool,
    pub file_ids: FileIds,
    // <llm-prose>
    // Maps each mount point to the inode it hides.
    // </llm-prose>
    mounts: BTreeMap<Place, Ino>,
    snapshot: Option<Snapshot>,
    open: Vec<OpenFile>,
    // <llm-prose>
    /// Maps each file to the directory where it was created. Renames don't change it.
    // </llm-prose>
    made_in: BTreeMap<Ino, Object>,
    // <llm-prose>
    /// Ancestor directories of an open file, which the kernel can't free even after they
    /// are deleted. The file's parent isn't stored here because `open` already records
    /// it.
    // </llm-prose>
    above_open: BTreeSet<Ino>,
}

impl SimFs {
    pub(crate) fn ignores_case(&self) -> bool {
        match self.case {
            CaseRule::Sensitive => false,
            CaseRule::Insensitive => true,
        }
    }

    pub fn new(case: CaseRule, granularity: Duration) -> Self {
        let top = Inode {
            body: Body::Dir { entries: Vec::new() },
            permissions: Permissions::new(0o755),
            nlink: 2,
            mtime: Timestamp { secs: 0, nanos: 0 },
            ctime: Timestamp { secs: 0, nanos: 0 },
            mtime_before: Timestamp { secs: 0, nanos: 0 },
            version: Version(0),
            generation: Generation(0),
            mount: Mount { id: MountId::Unique(0), is_root: false },
            is_remote: false,
        };
        Self {
            inodes: BTreeMap::from([(TOP, top)]),
            free: BTreeMap::new(),
            next_ino: 2,
            case,
            now: Duration::from_secs(1_000_000),
            uptime: Duration::from_secs(1_000),
            clock_drift: PartsPerMillion(0),
            granularity,
            next_id: 1,
            inode_reuse: InodeReuse::AtOnce,
            reuse_mount_ids: false,
            has_remote_dirs: false,
            keeps_given_spelling: false,
            file_ids: FileIds::Ntfs,
            mounts: BTreeMap::new(),
            snapshot: None,
            open: Vec::new(),
            made_in: BTreeMap::new(),
            above_open: BTreeSet::new(),
        }
    }

    pub fn uptime(&self) -> Duration {
        self.uptime
    }

    pub fn now(&self) -> Timestamp {
        to_timestamp(self.now)
    }

    pub(crate) fn is_remote(&self, dir: Ino) -> bool {
        self.inodes.get(&dir).is_some_and(|inode| inode.is_remote)
    }

    pub(crate) fn has_later_mtime(&self, dir: Ino) -> bool {
        self.inodes.get(&dir).is_some_and(|inode| inode.mtime > inode.mtime_before)
    }

    pub fn is_mounted(&self, entry: &Dirent) -> bool {
        self.has_mount_at(&entry.place())
    }

    pub(crate) fn has_mount_at(&self, place: &Place) -> bool {
        self.mounts.contains_key(place)
    }

    pub(crate) fn paths_in_root(&self, place: &Place) -> Vec<RelPath> {
        let paths = self.paths_of_name(place.dir, &place.name).into_iter();
        paths.filter_map(|path| path.relative_to_root()).collect()
    }

    pub(crate) fn is_covered_by(&self, ino: Ino, entry: &Dirent) -> bool {
        self.mounts.get(&entry.place()) == Some(&ino)
    }

    pub fn mount_points(&self) -> Vec<SimPath> {
        self.mounts
            .keys()
            .flat_map(|place| self.paths_of_name(place.dir, &place.name))
            .collect()
    }

    pub fn live_paths(&self) -> Vec<(SimPath, Ino)> {
        let mut found = Vec::new();
        let mut pending = vec![(SimPath::top(), TOP)];
        while let Some((dir_path, dir)) = pending.pop() {
            for (name, ino) in self.entries(dir).unwrap_or_default() {
                let entry = (dir_path.join(name), *ino);
                pending.push(entry.clone());
                found.push(entry);
            }
        }
        found.sort();
        found
    }

    pub(crate) fn live_paths_in_root(&self) -> BTreeMap<RelPath, Ino> {
        let live = self.live_paths().into_iter();
        live.filter_map(|(path, ino)| Some((path.relative_to_root()?, ino))).collect()
    }

    pub(crate) fn paths_below(&self, top: Ino) -> Vec<RelPath> {
        let mut found = Vec::new();
        let mut pending = vec![(RelPath::root(), top)];
        while let Some((dir_path, dir)) = pending.pop() {
            for (name, ino) in self.entries(dir).unwrap_or_default() {
                let path = dir_path.join(name);
                found.push(path.clone());
                pending.push((path, *ino));
            }
        }
        found
    }

    pub fn inode(&self, ino: Ino) -> Option<&Inode> {
        self.inodes.get(&ino)
    }

    pub(crate) fn object(&self, ino: Ino) -> Option<Object> {
        let generation = self.inodes.get(&ino)?.generation;
        Some(Object { ino, generation })
    }

    pub(crate) fn object_of(&self, stat: &Stat) -> Option<Object> {
        self.object(ino_of(stat.id))
    }

    pub(crate) fn exists(&self, object: Object) -> bool {
        self.inodes
            .get(&object.ino)
            .is_some_and(|inode| inode.generation == object.generation)
    }

    pub fn entries(&self, dir: Ino) -> Result<&[(Name, Ino)], Errno> {
        match &self.inodes.get(&dir).ok_or(ENOENT)?.body {
            Body::Dir { entries } => Ok(entries),
            Body::File | Body::Symlink => Err(ENOTDIR),
        }
    }

    // <llm-prose>
    /// `FileIds::Refs` mirrors how ReFS lays out file IDs. All mounted volumes share a
    /// device number, as if the system reused it after each unmount.
    // </llm-prose>
    fn id_of(&self, ino: Ino) -> FileId {
        let is_mounted = self.inodes[&ino].mount.id != self.inodes[&TOP].mount.id;
        let dev = DeviceId(if is_mounted { 2 } else { 1 });
        match self.file_ids {
            FileIds::Ntfs => return FileId::from_unix(dev, ino),
            FileIds::Refs => {}
        }
        match self.inodes[&ino].body {
            Body::Dir { .. } => FileId { dev, ino: Ino(0), ino_high: InoHigh(ino.0) },
            Body::File | Body::Symlink => {
                let made_in = self.made_in.get(&ino).map_or(0, |dir| dir.ino.0);
                FileId { dev, ino, ino_high: InoHigh(made_in) }
            }
        }
    }

    // <llm-prose>
    /// Deleted inodes fall back to the file-shaped ID, so a deleted directory gets the
    /// wrong shape. That's fine because gander looks for the ID only in listings, where
    /// it won't appear.
    // </llm-prose>
    pub(crate) fn listed_id(&self, ino: Ino) -> ListedId {
        if self.inodes.contains_key(&ino) {
            return ListedId::of(self.id_of(ino));
        }
        let made_in = self.made_in.get(&ino).map_or(0, |dir| dir.ino.0);
        let ino_high = match self.file_ids {
            FileIds::Ntfs => InoHigh(0),
            FileIds::Refs => InoHigh(made_in),
        };
        ListedId { ino, ino_high }
    }

    // <llm-prose>
    /// Stands in for the directory of a file's first name.
    // </llm-prose>
    pub(crate) fn first_parent(&self, ino: Ino) -> Option<Ino> {
        self.inodes.iter().find_map(|(dir, inode)| match &inode.body {
            Body::Dir { entries } => {
                entries.iter().any(|(_, child)| *child == ino).then_some(*dir)
            }
            Body::File | Body::Symlink => None,
        })
    }

    pub fn stat_inode(&self, ino: Ino) -> Stat {
        let inode = &self.inodes[&ino];
        let (kind, size) = match &inode.body {
            Body::File => (FileKind::File, 0),
            Body::Symlink => (FileKind::Symlink, 1),
            Body::Dir { entries } => (FileKind::Dir, entries.len() as u64),
        };
        Stat {
            kind,
            id: self.id_of(ino),
            size,
            permissions: inode.permissions,
            uid: Uid(1000),
            gid: Gid(1000),
            nlink: inode.nlink,
            mtime: inode.mtime,
            ctime: inode.ctime,
            birth: None,
        }
    }

    pub(crate) fn lookup_in(&self, dir: Ino, name: &[u8]) -> Result<Ino, Errno> {
        self.entry_named(dir, name)?.map(|(_, ino)| *ino).ok_or(ENOENT)
    }

    fn entry_named(&self, dir: Ino, name: &[u8]) -> Result<Option<&(Name, Ino)>, Errno> {
        let entries = self.entries(dir)?;
        if !self.is_searchable(dir) {
            return Err(EACCES);
        }
        Ok(entries.iter().find(|(entry, _)| self.is_named(entry, name)))
    }

    pub fn is_readable(&self, dir: Ino) -> bool {
        self.inodes[&dir].permissions.bits() & 0o400 != 0
    }

    pub fn is_searchable(&self, dir: Ino) -> bool {
        self.inodes[&dir].permissions.bits() & 0o100 != 0
    }

    // <llm-prose>
    /// Symlinks are never followed, so a path through one fails with `ENOTDIR`.
    // </llm-prose>
    pub(crate) fn resolve_from(&self, start: Ino, path: &RelPath) -> Result<Ino, Errno> {
        path.components().try_fold(start, |dir, name| self.lookup_in(dir, name))
    }

    pub fn resolve(&self, path: &SimPath) -> Result<Ino, Errno> {
        self.resolve_from(TOP, path.as_rel_path())
    }

    // <llm-prose>
    /// An inode hidden under a mount has no paths.
    // </llm-prose>
    pub(crate) fn paths_of(&self, ino: Ino) -> Vec<SimPath> {
        if ino == TOP {
            return vec![SimPath::top()];
        }
        let mut found = Vec::new();
        for (dir, inode) in &self.inodes {
            let Body::Dir { entries } = &inode.body else { continue };
            for (name, _) in entries.iter().filter(|(_, child)| *child == ino) {
                found.extend(self.paths_of(*dir).iter().map(|dir| dir.join(name)));
            }
        }
        found.sort();
        found
    }

    pub(crate) fn paths_of_name(&self, dir: Ino, name: &Name) -> Vec<SimPath> {
        self.paths_of(dir).iter().map(|dir| dir.join(name)).collect()
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    fn open_files(&self) -> impl Iterator<Item = &OpenFile> {
        self.open.iter().filter(|open| !open.is_closed && self.exists(open.file))
    }

    // <llm-prose>
    /// Returns `false` once the file's last hard link is removed, because `SimFs` deletes
    /// the inode then.
    // </llm-prose>
    pub(crate) fn is_open_without_name(&self, ino: Ino) -> bool {
        self.open_files().any(|open| open.file.ino == ino && open.is_name_removed)
    }

    pub(crate) fn written_open_files(&self) -> BTreeSet<Object> {
        let written = self.open_files().filter(|open| open.has_written);
        written.map(|open| open.file).collect()
    }

    // <llm-prose>
    /// Returns whether a file is open anywhere below `dir`, with three caveats:
    ///
    /// - It doesn't search subdirectories, so call it only for a directory being removed.
    /// - It can stay `true` after the file is closed.
    /// - It can mistake a new directory for a deleted one with the same inode number.
    // </llm-prose>
    pub(crate) fn is_above_open_file(&self, dir: Ino) -> bool {
        self.above_open.contains(&dir)
            || self.open.iter().any(|open| !open.is_closed && open.dir.ino == dir)
    }

    pub fn apply(&mut self, op: &Op) -> Result<Vec<Effect>, Errno> {
        let effects = self.change(op)?;
        for effect in &effects {
            self.move_open_files(effect);
        }
        Ok(effects)
    }

    // <llm-prose>
    // Linux reports a write to an open file under the current name of the entry that it
    // was opened through, or the last name if that entry was removed.
    // </llm-prose>
    fn move_open_files(&mut self, effect: &Effect) {
        let moves: Vec<(&Dirent, Option<&Dirent>)> = match effect {
            Effect::Removed { entry, .. } => vec![(entry, None)],
            Effect::Renamed { from, to, replaced } => {
                let replaced = replaced.iter().map(|replaced| (&replaced.entry, None));
                replaced.chain([(from, Some(to))]).collect()
            }
            Effect::Exchanged { a, b } => vec![(a, Some(b)), (b, Some(a))],
            Effect::Created(_)
            | Effect::Linked(_)
            | Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => return,
        };
        for (from, to) in &moves {
            if to.is_none() && self.is_above_open_file(from.ino) {
                self.above_open.insert(from.dir);
            }
        }
        for open in self.open.iter_mut().filter(|open| !open.is_name_removed) {
            let moved = moves.iter().find(|(from, _)| {
                from.ino == open.file.ino
                    && from.dir == open.dir.ino
                    && from.name == open.name
            });
            match moved {
                Some((_, Some(to))) => {
                    let generation = self.inodes[&to.dir].generation;
                    open.dir = Object { ino: to.dir, generation };
                    open.name = to.name.clone();
                }
                Some((_, None)) => open.is_name_removed = true,
                None => {}
            }
        }
    }

    fn change(&mut self, op: &Op) -> Result<Vec<Effect>, Errno> {
        match op {
            Op::Create(path) => self.make(path, Body::File, Permissions::new(0o644)),
            Op::Mkdir(path) => {
                let body = Body::Dir { entries: Vec::new() };
                self.make(path, body, Permissions::new(0o755))
            }
            Op::Symlink(path) => self.make(path, Body::Symlink, Permissions::new(0o777)),
            Op::Link(from, to) => self.link(from, to),
            Op::Remove(path) => self.remove(path),
            Op::Rename(from, to) => self.rename(from, to),
            Op::Exchange(a, b) => self.exchange(a, b),
            Op::Mount(path) => self.mount(path),
            Op::Unmount(path) => self.unmount(path),
            Op::FailToUnmount => Ok(vec![Effect::UnmountAttempted]),
            Op::FailInPorts(..) => Ok(Vec::new()),
            Op::TakeSnapshot => self.take_snapshot(),
            Op::RollBack => self.roll_back(),
            Op::Write(path) => {
                let entry = self.file(path)?;
                self.write(entry.ino);
                Ok(vec![Effect::Written(entry)])
            }
            Op::WriteKeepingTimes(path) => {
                let entry = self.file(path)?;
                if self.stat_inode(entry.ino).nlink > 1 {
                    return Err(EPERM);
                }
                let version = Version(self.new_id());
                self.inode_mut(entry.ino).version = version;
                Ok(vec![Effect::Written(entry)])
            }
            Op::Open(path) => self.open(path),
            Op::WriteOpen(descriptor) => self.write_open(*descriptor),
            Op::Close(descriptor) => self.close(*descriptor),
            Op::Chmod(path, permissions) => {
                let entry = self.dirent(path)?;
                match self.inodes[&entry.ino].body {
                    Body::Symlink => return Err(ELOOP),
                    Body::File | Body::Dir { .. } => {}
                }
                self.touch_ctime(entry.ino);
                self.inode_mut(entry.ino).permissions = *permissions;
                Ok(vec![Effect::AttributesChanged(entry)])
            }
            Op::SetMtimeAhead(path, ahead) => {
                let entry = self.dirent(path)?;
                let mtime = to_timestamp(self.now + *ahead);
                self.touch_ctime(entry.ino);
                self.inode_mut(entry.ino).mtime = mtime;
                Ok(vec![Effect::AttributesChanged(entry)])
            }
            Op::AdvanceClock(step) => {
                self.now += self.clock_drift.applied_to(*step);
                self.uptime += *step;
                Ok(Vec::new())
            }
            Op::SetClockAhead(step) => {
                self.now += *step;
                Ok(Vec::new())
            }
            Op::TurnBackClock(step) => {
                self.now = self.now.checked_sub(*step).ok_or(EINVAL)?;
                Ok(Vec::new())
            }
        }
    }

    fn take_snapshot(&mut self) -> Result<Vec<Effect>, Errno> {
        if !self.mounts.is_empty() {
            return Err(EBUSY);
        }
        self.snapshot =
            Some(Snapshot { inodes: self.inodes.clone(), free: self.free.clone() });
        // <llm-prose>
        // Without this, rolling back a write made right after the snapshot could change
        // the contents while `stat` stays the same.
        // </llm-prose>
        self.now += self.granularity;
        Ok(Vec::new())
    }

    fn roll_back(&mut self) -> Result<Vec<Effect>, Errno> {
        if !self.mounts.is_empty() {
            return Err(EBUSY);
        }
        let Snapshot { inodes, free } = self.snapshot.clone().ok_or(ENOENT)?;
        let now = to_timestamp(self.now);
        let replaced = mem::replace(&mut self.inodes, inodes);
        self.free = free;
        let is_gone = |ino: &Ino| !self.inodes.contains_key(ino);
        self.free.extend(replaced.into_keys().filter(is_gone).map(|ino| (ino, now)));
        Ok(vec![Effect::RolledBack])
    }

    fn open(&mut self, path: &SimPath) -> Result<Vec<Effect>, Errno> {
        let entry = self.file(path)?;
        // <llm-prose>
        // Changes in a remote directory count as coming from another machine, so this
        // machine doesn't open files there.
        // </llm-prose>
        if self.is_remote(entry.dir) {
            return Err(EACCES);
        }
        self.open.push(OpenFile {
            file: self.object(entry.ino).expect("the entry's file exists"),
            dir: self.object(entry.dir).expect("the entry's directory exists"),
            name: entry.name,
            is_name_removed: false,
            made_in: self.made_in.get(&entry.ino).copied(),
            has_written: false,
            is_closed: false,
        });
        Ok(Vec::new())
    }

    fn write_open(&mut self, descriptor: Descriptor) -> Result<Vec<Effect>, Errno> {
        let open = self.open_file(descriptor)?;
        open.has_written = true;
        let OpenFile { file, dir, name, .. } = open.clone();
        if !self.exists(file) {
            return Ok(Vec::new());
        }
        self.write(file.ino);
        Ok(vec![if self.exists(dir) {
            Effect::WrittenWhileOpen(Dirent { dir: dir.ino, name, ino: file.ino })
        } else {
            Effect::WrittenWithoutName(file.ino)
        }])
    }

    fn close(&mut self, descriptor: Descriptor) -> Result<Vec<Effect>, Errno> {
        let open = self.open_file(descriptor)?;
        open.is_closed = true;
        let OpenFile { file, is_name_removed, made_in, has_written, .. } = *open;
        let is_live = self.exists(file);
        if has_written && is_live {
            return Ok(vec![Effect::ClosedAfterWrite(file.ino)]);
        }
        let is_open_elsewhere =
            self.open.iter().any(|other| !other.is_closed && other.file == file);
        let made_in = made_in.filter(|dir| {
            !is_live && is_name_removed && !is_open_elsewhere && self.exists(*dir)
        });
        let effect = made_in.map(|dir| Effect::ClosedAfterDelete(dir.ino));
        Ok(effect.into_iter().collect())
    }

    fn open_file(&mut self, descriptor: Descriptor) -> Result<&mut OpenFile, Errno> {
        self.open.get_mut(descriptor.0).filter(|file| !file.is_closed).ok_or(EBADF)
    }

    fn file(&self, path: &SimPath) -> Result<Dirent, Errno> {
        let entry = self.dirent(path)?;
        match self.inodes[&entry.ino].body {
            Body::File => Ok(entry),
            Body::Symlink => Err(ELOOP),
            Body::Dir { .. } => Err(EISDIR),
        }
    }

    fn write(&mut self, ino: Ino) {
        let now = self.coarse_now();
        let version = Version(self.new_id());
        let inode = self.inode_mut(ino);
        inode.mtime = now;
        inode.ctime = now;
        inode.version = version;
    }

    fn make(
        &mut self,
        path: &SimPath,
        body: Body,
        permissions: Permissions,
    ) -> Result<Vec<Effect>, Errno> {
        let place = self.split(path)?;
        if self.find(&place)?.is_some() {
            return Err(EEXIST);
        }
        let mount = Mount { id: self.inodes[&place.dir].mount.id, is_root: false };
        let is_file = match body {
            Body::File | Body::Symlink => true,
            Body::Dir { .. } => false,
        };
        let ino = self.new_inode(self.inode_reuse, body, permissions, mount);
        if is_file {
            let dir = self.object(place.dir).expect("`split` found the directory");
            self.made_in.insert(ino, dir);
        } else {
            self.made_in.remove(&ino);
        }
        let starts_remote = self.has_remote_dirs && ino.0 % 3 == 1;
        self.inode_mut(ino).is_remote = self.is_remote(place.dir) || starts_remote;
        let entry = place.with(ino);
        self.insert_entry(&entry);
        Ok(vec![Effect::Created(entry)])
    }

    fn new_inode(
        &mut self,
        reuse: InodeReuse,
        body: Body,
        permissions: Permissions,
        mount: Mount,
    ) -> Ino {
        let nlink = match body {
            Body::Dir { .. } => 2,
            Body::File | Body::Symlink => 1,
        };
        let now = self.coarse_now();
        let is_reusable = |freed_at: Timestamp| match reuse {
            InodeReuse::Never => false,
            InodeReuse::AtOnce => true,
            InodeReuse::WithNewTimestamp => freed_at < now,
        };
        let reused = self.free.iter().find(|(_, freed_at)| is_reusable(**freed_at));
        let ino = match reused.map(|(ino, _)| *ino) {
            Some(ino) => {
                self.free.remove(&ino);
                ino
            }
            None => {
                self.next_ino += 1;
                Ino(self.next_ino - 1)
            }
        };
        let id = self.new_id();
        self.inodes.insert(
            ino,
            Inode {
                body,
                permissions,
                nlink,
                mtime: now,
                ctime: now,
                mtime_before: now,
                version: Version(id),
                generation: Generation(id),
                mount,
                is_remote: false,
            },
        );
        ino
    }

    fn mount(&mut self, path: &SimPath) -> Result<Vec<Effect>, Errno> {
        let entry = self.dirent(path)?;
        self.check_not_mounted(&entry)?;
        let place = entry.place();
        let Dirent { dir, name, ino: hidden } = entry;
        let id = self.new_mount_id();
        let on_mount = |is_root| Mount { id, is_root };
        let file = Body::File;
        // <llm-prose>
        // Each volume has its own inode numbers, so a newly mounted volume can reuse
        // those of the volume mounted there before.
        // </llm-prose>
        let reuse = InodeReuse::AtOnce;
        let ino = match &self.inodes[&hidden].body {
            Body::File => {
                self.new_inode(reuse, file, Permissions::new(0o644), on_mount(true))
            }
            Body::Symlink => return Err(ELOOP),
            Body::Dir { entries } => {
                let names: Vec<Name> =
                    entries.iter().map(|(name, _)| name.clone()).collect();
                let files = names
                    .into_iter()
                    .map(|name| {
                        let ino = self.new_inode(
                            reuse,
                            file.clone(),
                            Permissions::new(0o644),
                            on_mount(false),
                        );
                        (name, ino)
                    })
                    .collect();
                let body = Body::Dir { entries: files };
                self.new_inode(reuse, body, Permissions::new(0o755), on_mount(true))
            }
        };
        let image: Vec<Ino> = self
            .inodes
            .iter()
            .filter(|(_, inode)| inode.mount.id == id)
            .map(|(ino, _)| *ino)
            .collect();
        for ino in image {
            let inode = self.inode_mut(ino);
            inode.mtime = IMAGE_TIME;
            inode.ctime = inode.mtime;
        }
        self.show_at(dir, &name, ino);
        self.mounts.insert(place, hidden);
        Ok(vec![Effect::MountChanged(Dirent { dir, name, ino })])
    }

    // <llm-prose>
    /// Enables mount ID reuse, as on Linux before 6.8. This also converts file systems
    /// that are already mounted.
    // </llm-prose>
    pub fn reuse_mount_ids(&mut self) {
        self.reuse_mount_ids = true;
        for inode in self.inodes.values_mut() {
            if let MountId::Unique(id) = inode.mount.id {
                inode.mount.id = MountId::Reusable(id);
            }
        }
    }

    pub(crate) fn has_volume(&self, id: MountId) -> bool {
        self.inodes.values().any(|inode| inode.mount.id == id)
    }

    fn new_mount_id(&mut self) -> MountId {
        if !self.reuse_mount_ids {
            return MountId::Unique(self.new_id());
        }
        let is_free = |id: &MountId| self.inodes.values().all(|i| i.mount.id != *id);
        let mut ids = (0..).map(MountId::Reusable);
        ids.find(is_free).expect("few file systems are mounted")
    }

    fn unmount(&mut self, path: &SimPath) -> Result<Vec<Effect>, Errno> {
        let entry = self.dirent(path)?;
        let place = entry.place();
        let Dirent { dir, name, ino: mounted } = entry;
        let hidden = *self.mounts.get(&place).ok_or(EINVAL)?;
        if self.mounts.keys().any(|inner| self.contains(mounted, inner.dir)) {
            return Err(EBUSY);
        }
        self.mounts.remove(&place);
        self.show_at(dir, &name, hidden);
        self.free_tree(mounted);
        Ok(vec![Effect::MountChanged(Dirent { dir, name, ino: hidden })])
    }

    // <llm-prose>
    // Leaves `dir`'s timestamps unchanged, as a real mount or unmount does.
    // </llm-prose>
    fn show_at(&mut self, dir: Ino, name: &Name, ino: Ino) {
        let Body::Dir { entries } = &mut self.inode_mut(dir).body else {
            unreachable!("the caller found an entry in this directory")
        };
        let entry = entries.iter_mut().find(|(entry, _)| entry == name);
        entry.expect("the caller found this entry").1 = ino;
    }

    fn free_tree(&mut self, ino: Ino) {
        for (_, child) in self.entries(ino).unwrap_or_default().to_vec() {
            self.free_tree(child);
        }
        self.drop_link(ino);
    }

    fn check_same_fs(&self, a: Ino, b: Ino) -> Result<(), Errno> {
        let fs_of = |ino| (self.inodes[&ino].mount.id, self.is_remote(ino));
        if fs_of(a) == fs_of(b) { Ok(()) } else { Err(EXDEV) }
    }

    fn check_not_mounted(&self, entry: &Dirent) -> Result<(), Errno> {
        if self.is_mounted(entry) { Err(EBUSY) } else { Ok(()) }
    }

    fn link(&mut self, from: &SimPath, to: &SimPath) -> Result<Vec<Effect>, Errno> {
        let source = self.dirent(from)?;
        if self.is_dir(source.ino) {
            return Err(EPERM);
        }
        let place = self.split(to)?;
        self.check_same_fs(source.dir, place.dir)?;
        if self.is_mounted(&source) {
            return Err(EXDEV);
        }
        if self.find(&place)?.is_some() {
            return Err(EEXIST);
        }
        self.inode_mut(source.ino).nlink += 1;
        self.touch_ctime(source.ino);
        let entry = place.with(source.ino);
        self.insert_entry(&entry);
        Ok(vec![Effect::Linked(entry)])
    }

    fn remove(&mut self, path: &SimPath) -> Result<Vec<Effect>, Errno> {
        let entry = self.dirent(path)?;
        self.check_not_mounted(&entry)?;
        if self.is_dir(entry.ino) && !self.entries(entry.ino)?.is_empty() {
            return Err(ENOTEMPTY);
        }
        self.remove_entry(&entry);
        let freed = self.drop_link(entry.ino);
        Ok(vec![Effect::Removed { entry, freed }])
    }

    fn rename(&mut self, from: &SimPath, to: &SimPath) -> Result<Vec<Effect>, Errno> {
        let source = self.dirent(from)?;
        self.check_not_mounted(&source)?;
        let mut place = self.split(to)?;
        self.check_same_fs(source.dir, place.dir)?;
        if self.is_dir(source.ino) && self.contains(source.ino, place.dir) {
            return Err(EINVAL);
        }
        let mut replaced = None;
        match self.find(&place)? {
            Some(target) if target.place() == source.place() => {
                if from == to || place == source.place() {
                    return Ok(Vec::new());
                }
            }
            Some(target) if target.ino == source.ino => return Ok(Vec::new()),
            Some(target) => {
                self.check_not_mounted(&target)?;
                match (self.is_dir(source.ino), self.is_dir(target.ino)) {
                    (true, false) => return Err(ENOTDIR),
                    (false, true) => return Err(EISDIR),
                    (true, true) if !self.entries(target.ino)?.is_empty() => {
                        return Err(ENOTEMPTY);
                    }
                    (true, true) | (false, false) => {}
                }
                self.remove_entry(&target);
                let freed = self.drop_link(target.ino);
                if !self.keeps_given_spelling {
                    place = target.place();
                }
                replaced = Some(Replaced { entry: target, freed });
            }
            None => {}
        }
        let to = place.with(source.ino);
        self.remove_entry(&source);
        self.insert_entry(&to);
        self.touch_ctime(source.ino);
        Ok(vec![Effect::Renamed { from: source, to, replaced }])
    }

    fn exchange(&mut self, a: &SimPath, b: &SimPath) -> Result<Vec<Effect>, Errno> {
        let same_spelling = a == b;
        let a = self.dirent(a)?;
        let b = self.dirent(b)?;
        // <llm-prose>
        // APFS fails an exchange of two spellings of one name with `ENOENT`.
        // </llm-prose>
        if a == b && !same_spelling {
            return Err(ENOENT);
        }
        if a.ino == b.ino {
            return Ok(Vec::new());
        }
        self.check_not_mounted(&a)?;
        self.check_not_mounted(&b)?;
        self.check_same_fs(a.dir, b.dir)?;
        if self.contains(a.ino, b.dir) || self.contains(b.ino, a.dir) {
            return Err(EINVAL);
        }
        self.remove_entry(&a);
        self.remove_entry(&b);
        self.insert_entry(&a.place().with(b.ino));
        self.insert_entry(&b.place().with(a.ino));
        self.touch_ctime(a.ino);
        self.touch_ctime(b.ino);
        Ok(vec![Effect::Exchanged { a, b }])
    }

    // <llm-prose>
    // `TOP` has no `Place`, and `EBUSY` keeps an `Op` such as `Rename` or `Chmod` from
    // acting on it.
    // </llm-prose>
    fn split(&self, path: &SimPath) -> Result<Place, Errno> {
        let (parent, name) = path.split_last().ok_or(EBUSY)?;
        let dir = self.resolve(&parent)?;
        self.entries(dir)?;
        Ok(Place { dir, name })
    }

    pub(crate) fn entry_in(&self, dir: Ino, name: &Name) -> Result<Dirent, Errno> {
        self.find(&Place { dir, name: name.clone() })?.ok_or(ENOENT)
    }

    // <llm-prose>
    /// Returns `ENOENT` for a directory with no entry, such as `TOP` or one that a mount
    /// hides.
    // </llm-prose>
    pub(crate) fn entry_of_dir(&self, wanted: Ino) -> Result<Dirent, Errno> {
        let find_in = |dir: &Ino| {
            let entries = self.entries(*dir).ok()?.iter();
            let mut entries = entries.filter(|(_, child)| *child == wanted);
            let (name, ino) = entries.next()?;
            Some(Dirent { dir: *dir, name: name.clone(), ino: *ino })
        };
        self.inodes.keys().find_map(find_in).ok_or(ENOENT)
    }

    pub fn dirent(&self, path: &SimPath) -> Result<Dirent, Errno> {
        self.find(&self.split(path)?)?.ok_or(ENOENT)
    }

    fn find(&self, place: &Place) -> Result<Option<Dirent>, Errno> {
        let entry = self.entry_named(place.dir, place.name.as_bytes())?;
        Ok(entry.map(|(name, ino)| Dirent {
            dir: place.dir,
            name: name.clone(),
            ino: *ino,
        }))
    }

    fn is_named(&self, entry: &Name, wanted: &[u8]) -> bool {
        match self.case {
            CaseRule::Sensitive => entry.as_bytes() == wanted,
            CaseRule::Insensitive => {
                let entry = entry.as_bytes();
                if entry.is_ascii() || wanted.is_ascii() {
                    return entry.eq_ignore_ascii_case(wanted);
                }
                let decompose = |name: &[u8]| match str::from_utf8(name) {
                    Ok(name) => name.nfd().collect::<String>().into_bytes(),
                    Err(_) => name.to_vec(),
                };
                decompose(entry).eq_ignore_ascii_case(&decompose(wanted))
            }
        }
    }

    fn is_dir(&self, ino: Ino) -> bool {
        self.entries(ino).is_ok()
    }

    fn contains(&self, ancestor: Ino, ino: Ino) -> bool {
        ancestor == ino
            || self.entries(ancestor).is_ok_and(|entries| {
                entries.iter().any(|(_, child)| self.contains(*child, ino))
            })
    }

    fn inode_mut(&mut self, ino: Ino) -> &mut Inode {
        self.inodes.get_mut(&ino).expect("directory entries refer to live inodes")
    }

    fn insert_entry(&mut self, entry: &Dirent) {
        self.edit_entries(entry.dir, |entries| {
            entries.push((entry.name.clone(), entry.ino));
        });
        if self.is_dir(entry.ino) {
            self.inode_mut(entry.dir).nlink += 1;
        }
    }

    fn remove_entry(&mut self, entry: &Dirent) {
        if self.is_dir(entry.ino) {
            self.inode_mut(entry.dir).nlink -= 1;
        }
        self.edit_entries(entry.dir, |entries| {
            entries.retain(|(name, _)| *name != entry.name);
        });
    }

    fn edit_entries<F: FnOnce(&mut Vec<(Name, Ino)>)>(&mut self, dir: Ino, edit: F) {
        let now = self.coarse_now();
        let inode = self.inode_mut(dir);
        inode.mtime_before = inode.mtime;
        inode.mtime = now;
        inode.ctime = now;
        match &mut inode.body {
            Body::Dir { entries } => edit(entries),
            Body::File | Body::Symlink => {
                unreachable!("callers checked that this is a directory")
            }
        }
    }

    fn drop_link(&mut self, ino: Ino) -> bool {
        let is_dir = self.is_dir(ino);
        self.touch_ctime(ino);
        let inode = self.inode_mut(ino);
        inode.nlink = if is_dir { 0 } else { inode.nlink - 1 };
        if inode.nlink > 0 {
            return false;
        }
        self.inodes.remove(&ino);
        // <llm-prose>
        // An open file keeps its deleted parent directory in use, so Linux doesn't give the
        // inode number to another file (measured).
        // </llm-prose>
        if !(is_dir && self.is_above_open_file(ino)) {
            self.free.insert(ino, self.coarse_now());
        }
        true
    }

    // <llm-prose>
    /// Models how ReFS updates the timestamps of a deleted file's creation directory when
    /// its last file handle closes.
    // </llm-prose>
    pub(crate) fn move_times(&mut self, dir: Ino) {
        let now = self.coarse_now();
        let inode = self.inode_mut(dir);
        inode.mtime = now;
        inode.ctime = now;
    }

    fn touch_ctime(&mut self, ino: Ino) {
        let now = self.coarse_now();
        self.inode_mut(ino).ctime = now;
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    fn coarse_now(&self) -> Timestamp {
        to_timestamp(self.now - Duration::from_nanos(self.now_past_step()))
    }

    fn now_past_step(&self) -> u64 {
        let past = self.now.as_nanos() % self.granularity.as_nanos();
        u64::try_from(past).expect("the granularity is a few seconds at most")
    }
}

fn to_timestamp(since_epoch: Duration) -> Timestamp {
    Timestamp {
        secs: i64::try_from(since_epoch.as_secs()).expect("simulated times are small"),
        nanos: since_epoch.subsec_nanos(),
    }
}
