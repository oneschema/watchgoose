// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::{EventSource, SourceKind},
    convert::{self, errno, io_errno, lookup_errno},
    root::OpenError,
    walk,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    fs::{
        AtFlags, CWD, Dir, Mode, OFlags, ResolveFlags, StatxAttributes, StatxFlags,
        StatxTimestamp, fstatfs, inotify, makedev, open, openat, openat2, statat, statx,
    },
    io::{Errno as RawErrno, ioctl_fionread, read, retry_on_intr},
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use watchgoose_core::{
    dirs::{DirSys, Entry, EventSupport, Found, Mount, MountId},
    errno::Errno,
    inotify::{InotifyEvent, InotifySys, MountRead, Wd},
    inotify_wire::{WATCH_MASK, parse_events},
    path::{Name, RelPath},
    stat::{DeviceId, FileId, Gid, Ino, Permissions, Stat, Timestamp, Uid},
};

// <llm-prose>
// Rustix's `StatxFlags` doesn't define `STATX_MNT_ID_UNIQUE`.
// </llm-prose>
const MNT_ID_UNIQUE: u32 = 0x4000;

#[derive(Debug)]
pub struct LinuxDirs {
    root: PathBuf,
    lookup: Lookup,
}

impl LinuxDirs {
    pub fn new(root: PathBuf) -> Self {
        Self { root, lookup: Lookup::Openat2 }
    }

    fn open_beneath(
        &mut self,
        root: &OwnedFd,
        path: &RelPath,
        flags: OFlags,
    ) -> Result<Option<OwnedFd>, Errno> {
        match self.lookup {
            Lookup::EachComponent => return Ok(None),
            Lookup::Openat2 => {}
        }
        let flags = flags | OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
        loop {
            match openat2(root, path.as_path(), flags, Mode::empty(), resolve) {
                Ok(fd) => return Ok(Some(fd)),
                // <llm-prose>
                // `openat2` returns `EAGAIN` only when a rename or mount races with `..`,
                // which a `RelPath` doesn't contain.
                // </llm-prose>
                Err(RawErrno::AGAIN | RawErrno::INTR) => {}
                Err(RawErrno::NOSYS | RawErrno::PERM) => {
                    self.lookup = Lookup::EachComponent;
                    return Ok(None);
                }
                Err(RawErrno::NAMETOOLONG) => return Ok(None),
                Err(error) => return Err(lookup_errno(error)),
            }
        }
    }
}

impl DirSys for LinuxDirs {
    type Dir = OwnedFd;
    type Reader = Dir;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn uptime(&mut self) -> Duration {
        convert::uptime()
    }

    fn open_root(&mut self) -> Result<OwnedFd, Errno> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        openat(CWD, &self.root, flags, Mode::empty()).map_err(lookup_errno)
    }

    fn open_dir(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        if !path.is_root()
            && let Some(dir) = self.open_beneath(root, path, OFlags::DIRECTORY)?
        {
            return Ok(dir);
        }
        walk::open_dir(root.as_fd(), path, OFlags::PATH)
    }

    fn open_parent(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        self.open_dir(root, path)
    }

    fn stat_in(&mut self, dir: &OwnedFd, name: &Name) -> Result<Found, Errno> {
        // <llm-prose>
        // Without `NO_AUTOMOUNT`, `statx` mounts an automount point such as an autofs
        // mount.
        // </llm-prose>
        let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT;
        stat_at(dir.as_fd(), name.as_bytes(), flags).map_err(lookup_errno)
    }

    fn stat_dir(&mut self, dir: &OwnedFd) -> Result<Found, Errno> {
        stat_at(dir.as_fd(), b"", AtFlags::EMPTY_PATH).map_err(errno)
    }

    fn start_reading(&mut self, dir: &OwnedFd) -> Result<Dir, Errno> {
        // <llm-prose>
        // `dir` is an `O_PATH` file descriptor, so we reopen it to list it. On btrfs,
        // this `open` also has to come after adding the inotify watch (see
        // `DirSys::start_reading`).
        // </llm-prose>
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let reader = open(magic_link(dir), flags, Mode::empty()).map_err(errno)?;
        Dir::new(reader).map_err(errno)
    }

    fn read_dir(&mut self, reader: &mut Dir) -> Result<Option<Vec<Entry>>, Errno> {
        convert::next_names(reader)
    }

    fn event_support(&mut self, dir: &OwnedFd) -> Result<EventSupport, Errno> {
        event_support(dir)
    }
}

pub(crate) fn event_support(file: &OwnedFd) -> Result<EventSupport, Errno> {
    // <llm-prose>
    // The `f_type` magic numbers of file systems that satisfy both conditions:
    //
    // - Every change goes through this kernel, so inotify can report it.
    // - Each event carries either the name from the directory listing or one with the
    //   same `SpellingKey`, which doesn't hold for vfat or exfat (`fat-event-names` in
    //   `docs/platform-defects.md`).
    //
    // Only add a file system here if you know both conditions hold.
    // </llm-prose>
    const LOCAL: &[u32] = &[
        0xEF53,      // ext2, ext3 and ext4
        0x9123_683E, // btrfs
        0x5846_5342, // xfs
        0xF2F5_2010, // f2fs
        0xCA45_1A4E, // bcachefs
        0x2FC1_2FC1, // zfs
        0x0102_1994, // tmpfs
        0x8584_58F6, // ramfs
        0x794C_7630, // overlayfs
        0xE0F5_E1E2, // erofs
        0x7371_7368, // squashfs
    ];
    let kind = fstatfs(file).map_err(errno)?.f_type as u32;
    Ok(if LOCAL.contains(&kind) { EventSupport::Local } else { EventSupport::Partial })
}

#[derive(Clone, Copy, Debug)]
enum Lookup {
    Openat2,
    EachComponent,
}

fn stat_at(dir: BorrowedFd<'_>, name: &[u8], flags: AtFlags) -> Result<Found, RawErrno> {
    let wanted = StatxFlags::BASIC_STATS
        | StatxFlags::MNT_ID
        | StatxFlags::from_bits_retain(MNT_ID_UNIQUE);
    let raw = match statx(dir, name, flags, wanted) {
        Ok(raw) => raw,
        // <llm-prose>
        // A container sandbox may block `statx` with `PERM`, and `statat` gives no mount
        // information.
        // </llm-prose>
        Err(RawErrno::NOSYS | RawErrno::PERM) => {
            let raw = statat(dir, name, flags)?;
            return Ok(Found { stat: convert::stat(&raw), mount: None });
        }
        Err(error) => return Err(error),
    };
    let time =
        |time: StatxTimestamp| Timestamp::from_raw(time.tv_sec, i64::from(time.tv_nsec));
    let mode = u32::from(raw.stx_mode);
    let stat = Stat {
        kind: convert::kind(mode),
        id: FileId::from_unix(
            DeviceId(makedev(raw.stx_dev_major, raw.stx_dev_minor)),
            Ino(raw.stx_ino),
        ),
        size: raw.stx_size,
        permissions: Permissions::new(mode),
        uid: Uid(raw.stx_uid),
        gid: Gid(raw.stx_gid),
        nlink: u64::from(raw.stx_nlink),
        mtime: time(raw.stx_mtime),
        ctime: time(raw.stx_ctime),
        birth: None,
    };
    let id = if raw.stx_mask & MNT_ID_UNIQUE != 0 {
        Some(MountId::Unique(raw.stx_mnt_id))
    } else if raw.stx_mask & StatxFlags::MNT_ID.bits() != 0 {
        Some(MountId::Reusable(raw.stx_mnt_id))
    } else {
        None
    };
    let knows_roots = raw.stx_attributes_mask.contains(StatxAttributes::MOUNT_ROOT);
    let is_root = raw.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
    let mount = id.filter(|_| knows_roots).map(|id| Mount { id, is_root });
    Ok(Found { stat, mount })
}

// <llm-prose>
// `inotify_add_watch` takes only a path, and this `/proc` path still resolves to `dir`
// after it is renamed.
// </llm-prose>
pub(crate) fn magic_link(dir: &OwnedFd) -> String {
    format!("/proc/self/fd/{}", dir.as_raw_fd())
}

#[derive(Debug)]
pub struct LinuxInotify {
    inotify: Arc<OwnedFd>,
    mounts: MountTable,
    buffer: Vec<u8>,
}

impl LinuxInotify {
    pub fn new(root: PathBuf) -> Result<Self, OpenError> {
        let flags = inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC;
        let inotify = inotify::init(flags)
            .map_err(|error| OpenError::Events { source: errno(error) })?;
        let mounts =
            MountTable::open(root).map_err(|source| OpenError::MountTable { source })?;
        Ok(Self { inotify: Arc::new(inotify), mounts, buffer: vec![0; 64 * 1024] })
    }

    // <llm-prose>
    /// Returns the inotify and mount-table event sources.
    ///
    /// The mount table needs its own open file description instead of sharing
    /// `MountTable`'s, because the kernel signals each change only once per description
    /// and waiting on the event source would consume the signal `MountTable::read`
    /// checks.
    // </llm-prose>
    pub fn event_sources(&self) -> Result<Vec<EventSource>, OpenError> {
        let mount_table =
            MountTable::open_file().map_err(|source| OpenError::MountTable { source })?;
        let mount_table = Arc::new(mount_table.into());
        Ok(vec![
            EventSource { fd: self.inotify.clone(), kind: SourceKind::Queue },
            EventSource { fd: mount_table, kind: SourceKind::MountTable },
        ])
    }
}

impl InotifySys<OwnedFd> for LinuxInotify {
    fn add_watch(&mut self, dir: &OwnedFd) -> Result<Wd, Errno> {
        let mask = inotify::WatchFlags::from_bits_retain(WATCH_MASK);
        inotify::add_watch(&self.inotify, magic_link(dir), mask).map(Wd).map_err(errno)
    }

    fn remove_watch(&mut self, wd: Wd) {
        // <llm-prose>
        // The kernel removes an inotify watch automatically when its directory is deleted
        // or unmounted, which makes this call fail with `EINVAL`.
        // </llm-prose>
        let _ = inotify::remove_watch(&self.inotify, wd.0);
    }

    fn queued_bytes(&mut self) -> Result<usize, Errno> {
        let queued = ioctl_fionread(&self.inotify).map_err(errno)?;
        Ok(usize::try_from(queued).expect("the queue fits in memory"))
    }

    fn read_events(&mut self, events: &mut Vec<InotifyEvent>) -> Result<usize, Errno> {
        let taken = match retry_on_intr(|| read(&self.inotify, &mut self.buffer)) {
            Ok(taken) => taken,
            Err(RawErrno::AGAIN) => 0,
            Err(error) => return Err(errno(error)),
        };
        parse_events(&self.buffer[..taken], events).map_err(|_| errno(RawErrno::IO))?;
        Ok(taken)
    }

    fn mounts(&mut self, read: MountRead) -> Result<Option<BTreeSet<RelPath>>, Errno> {
        self.mounts.read(read)
    }
}

#[derive(Debug)]
struct MountTable {
    root: PathBuf,
    file: File,
    // <llm-prose>
    /// This is also false after a failed read, because the `poll` before it may have
    /// consumed a change's only signal.
    // </llm-prose>
    last_read_worked: bool,
}

impl MountTable {
    fn open(root: PathBuf) -> Result<Self, Errno> {
        Ok(Self { root, file: Self::open_file()?, last_read_worked: false })
    }

    fn open_file() -> Result<File, Errno> {
        File::open("/proc/self/mountinfo").map_err(io_errno)
    }

    fn read(&mut self, read: MountRead) -> Result<Option<BTreeSet<RelPath>>, Errno> {
        // <llm-prose>
        // The kernel signals each change only once, so polling after a read instead of
        // before would miss a mount made in between.
        // </llm-prose>
        let now = Timespec { tv_sec: 0, tv_nsec: 0 };
        let mut fds = [PollFd::new(&self.file, PollFlags::PRI)];
        retry_on_intr(|| poll(&mut fds, Some(&now))).map_err(errno)?;
        let changed = fds[0].revents().intersects(PollFlags::PRI | PollFlags::ERR);
        match read {
            MountRead::IfChanged if self.last_read_worked && !changed => return Ok(None),
            MountRead::IfChanged | MountRead::Always => {}
        }
        self.last_read_worked = false;
        let mut table = Vec::new();
        self.file
            .seek(SeekFrom::Start(0))
            .and_then(|_| self.file.read_to_end(&mut table))
            .map_err(io_errno)?;
        self.last_read_worked = true;
        Ok(Some(mount_points_in(&self.root, &table)))
    }
}

pub fn mount_points_below(root: &Path) -> io::Result<BTreeSet<RelPath>> {
    Ok(mount_points_in(root, &fs::read("/proc/self/mountinfo")?))
}

fn mount_points_in(root: &Path, table: &[u8]) -> BTreeSet<RelPath> {
    const MOUNT_POINT_FIELD: usize = 4;
    table
        .split(|b| *b == b'\n')
        .filter_map(|line| line.split(|b| *b == b' ').nth(MOUNT_POINT_FIELD))
        .filter_map(|field| {
            let path = unescape_octal(field);
            let below = Path::new(OsStr::from_bytes(&path)).strip_prefix(root).ok()?;
            RelPath::new(below.as_os_str().as_bytes()).ok().filter(|path| !path.is_root())
        })
        .collect()
}

pub(crate) fn file_system_name(dir: &OwnedFd) -> Option<String> {
    let found = statx(dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).ok()?;
    if found.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return None;
    }
    let table = fs::read("/proc/self/mountinfo").ok()?;
    file_system_in(&String::from_utf8_lossy(&table), found.stx_mnt_id)
}

fn file_system_in(table: &str, mount_id: u64) -> Option<String> {
    let id = format!("{mount_id} ");
    let line = table.lines().find(|line| line.starts_with(&id))?;
    let (_, after_separator) = line.split_once(" - ")?;
    after_separator.split(' ').next().map(str::to_owned)
}

fn unescape_octal(mut text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some((&first, rest)) = text.split_first() {
        match rest {
            [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', after @ ..]
                if first == b'\\' =>
            {
                out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
                text = after;
            }
            _ => {
                out.push(first);
                text = rest;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use watchgoose_core::stat::FileKind;

    #[test]
    fn lookups_never_follow_a_symlink() {
        let base = tempfile::tempdir().expect("test directory created");
        let root = base.path().join("root");
        fs::create_dir_all(root.join("real/below")).expect("directory created");
        fs::write(root.join("real/file"), "inside").expect("file written");
        fs::create_dir_all(base.path().join("outside/below")).expect("directory created");
        fs::write(base.path().join("outside/file"), "outside").expect("file written");
        symlink("../outside", root.join("link")).expect("symlink created");
        let path = |path: &str| RelPath::new(path.as_bytes()).expect("path is valid");

        for lookup in [Lookup::Openat2, Lookup::EachComponent] {
            let mut dirs = LinuxDirs { root: root.clone(), lookup };
            let root = dirs.open_root().expect("the root is there");
            let mut stat = |path: RelPath| {
                let (parent, name) = path.split_last().expect("this isn't the root");
                let parent = dirs.open_parent(&root, &parent)?;
                dirs.stat_in(&parent, &name).map(|found| found.stat.kind)
            };
            assert_eq!(stat(path("real/file")), Ok(FileKind::File), "{lookup:?}");
            assert_eq!(stat(path("real/below")), Ok(FileKind::Dir), "{lookup:?}");
            assert_eq!(stat(path("link")), Ok(FileKind::Symlink), "{lookup:?}");
            assert_eq!(
                stat(path("link/file")),
                Err(errno(RawErrno::NOTDIR)),
                "{lookup:?}"
            );
            let mut open = |path| dirs.open_dir(&root, &path).map(drop);
            assert_eq!(open(path("real/below")), Ok(()), "{lookup:?}");
            for refused in ["link", "link/below", "real/file"] {
                let refused = path(refused);
                assert_eq!(open(refused), Err(errno(RawErrno::NOTDIR)), "{lookup:?}");
            }
        }
    }

    #[test]
    fn finds_mount_points_below_the_root() {
        let table = b"\
22 1 0:21 / / rw - btrfs /dev/a rw\n\
23 22 0:22 / /home/x rw - btrfs /dev/a rw\n\
24 23 0:23 / /home/x/a\\040b\\134c rw shared:1 - tmpfs tmpfs rw\n\
25 23 0:24 / /home/xy rw - tmpfs tmpfs rw\n\
26 23 0:25 / /home/x/d/e rw - tmpfs tmpfs rw\n";
        let paths = |items: &[&[u8]]| -> BTreeSet<RelPath> {
            items.iter().map(|b| RelPath::new(b).expect("path is valid")).collect()
        };
        assert_eq!(
            mount_points_in(Path::new("/home/x"), table),
            paths(&[b"a b\\c", b"d/e"])
        );
        assert_eq!(
            mount_points_in(Path::new("/"), table),
            paths(&[b"home/x", b"home/x/a b\\c", b"home/xy", b"home/x/d/e"]),
        );
    }

    #[test]
    fn a_mount_has_a_file_system() {
        let table = "\
23 22 0:22 / /home/x rw - btrfs /dev/a rw
24 23 0:23 / /home/x/a\\040b rw shared:1 master:2 - fuse.sshfs me@host rw
";
        assert_eq!(file_system_in(table, 24), Some("fuse.sshfs".to_owned()));
        assert_eq!(file_system_in(table, 2), None);
    }

    #[test]
    fn mount_points_are_unescaped() {
        assert_eq!(unescape_octal(br"/a\040b\134c"), br"/a b\c");
        assert_eq!(unescape_octal(br"/a\"), br"/a\");
        assert_eq!(unescape_octal(br"/a\+12\400"), br"/a\+12\400");
    }

    #[test]
    fn a_file_system_that_gander_does_not_know_is_not_trusted() {
        let mut dirs = LinuxDirs::new(PathBuf::from("/proc"));
        let root = dirs.open_root().expect("the root is there");
        assert_eq!(dirs.event_support(&root), Ok(EventSupport::Partial));
    }
}
