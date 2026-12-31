// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! File stats, directory listings, and error mapping on Windows.
//!
//! Every lookup closes its handles before returning, because on Windows an open handle on
//! a file prevents renaming any directory above it.
// </llm-prose>

mod backend;
mod file;
mod journal;
pub(crate) mod nt;
pub mod security;
mod watch;

pub use backend::{Backend, EventSource, NativePlatform};
pub use file::{Link, open_file, stat_path};
use nt::{Directory, RawEntry, RawStat};
use std::{
    fs::File,
    io,
    os::windows::io::{AsHandle, BorrowedHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
pub use watch::{
    LatePackets, NativeWindows, RequestMemory, lost_request_blocks, request_memory,
};
use watchy_core::{
    errno::{Errno, ErrnoKind},
    path::{Name, RelPath},
    platform::{FileSystem, ListedId},
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Permissions, Stat, Timestamp, Uid,
    },
    windows::WindowsEntry,
    wtf8,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CANT_ACCESS_FILE, ERROR_DELETE_PENDING,
        ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_INVALID_DATA,
        ERROR_INVALID_NAME, ERROR_MR_MID_NOT_FOUND, ERROR_PATH_NOT_FOUND, NTSTATUS,
        RtlNtStatusToDosError, STATUS_ACCESS_DENIED, STATUS_DELETE_PENDING,
        STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND,
        STATUS_OBJECT_PATH_NOT_FOUND, STATUS_REPARSE_POINT_ENCOUNTERED,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_READ_ATTRIBUTES,
    },
};

// <llm-prose>
/// Returns the metadata for `path` relative to `root`, without following a symlink or
/// junction at the end. An empty path stats `root` itself.
// </llm-prose>
pub fn stat(root: BorrowedHandle<'_>, path: &RelPath) -> Result<Stat, Errno> {
    let file = nt::open(root, &path.to_wide(), FILE_READ_ATTRIBUTES, 0).map_err(errno)?;
    stat_handle(file.as_handle())
}

// <llm-prose>
/// Returns the metadata of an open file, matching what `stat` returns for its path.
///
/// This fails with "access denied" if the file was opened only for writing.
// </llm-prose>
pub fn stat_file(file: &File) -> io::Result<Stat> {
    stat_handle(file.as_handle())
        .map_err(|error| io::Error::from_raw_os_error(error.raw()))
}

// <llm-prose>
/// Lists the directory at `path` relative to `root`, along with its metadata from before
/// the listing.
///
/// Symlinks and junctions at `path` fail like files. The listing also fails if the
/// directory has another kind of reparse point, or if any entry in the directory has a
/// name that can't be a `Name`.
// </llm-prose>
pub fn list(
    root: BorrowedHandle<'_>,
    path: &RelPath,
    file_system: FileSystem,
) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
    let directory = Directory::open(root, &path.to_wide()).map_err(errno)?;
    let raw = RawStat::of(directory.handle()).map_err(errno)?;
    let stat = stat_of(&raw)?;
    // <llm-prose>
    // `Directory::open` passes `FILE_DIRECTORY_FILE`, so it already fails for anything
    // that isn't a directory. The exception is a junction or a symlink to a directory,
    // which it opens as an empty directory.
    // </llm-prose>
    if stat.kind != FileKind::Dir {
        return Err(Errno::new(ErrnoKind::Gone, ERROR_DIRECTORY as i32));
    }
    // <llm-prose>
    // OneDrive and ProjFS create directories with non-link reparse points whose drivers
    // populate them on a normal open. We don't open them that way, and we haven't
    // measured what our lookups find there.
    // </llm-prose>
    if raw.basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Errno::new(ErrnoKind::Denied, ERROR_CANT_ACCESS_FILE as i32));
    }
    let mut entries = Vec::new();
    let layout = if file_system.lists_stat_ids() {
        nt::EntryLayout::WITH_FULL_IDS
    } else {
        nt::EntryLayout::WITHOUT_FULL_IDS
    };
    directory.read(layout, |raw| {
        entries.extend(entry_of(&raw)?);
        Ok(())
    })?;
    Ok((stat, entries))
}

fn entry_of(raw: &RawEntry<'_>) -> Result<Option<WindowsEntry>, Errno> {
    const DOT: u16 = b'.' as u16;
    if raw.name == [DOT] || raw.name == [DOT, DOT] {
        return Ok(None);
    }
    let name = Name::new(&wtf8::from_wide(raw.name))
        .map_err(|_| Errno::new(ErrnoKind::Other, ERROR_INVALID_NAME as i32))?;
    let id = raw.id.map(ListedId::from_le_bytes);
    Ok(Some(WindowsEntry { name, id }))
}

pub(crate) fn now() -> Timestamp {
    const START_OF_1970: i64 = 116_444_736_000_000_000;
    let steps = |time: Duration| {
        i64::try_from(time.as_nanos() / 100).expect("Windows counts 64 bits of steps")
    };
    Timestamp::from_windows(match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => START_OF_1970 + steps(since),
        Err(error) => START_OF_1970 - steps(error.duration()),
    })
}

// <llm-prose>
/// Converts a Win32 error code, as returned by `io::Error::raw_os_error`, into an
/// `Errno`.
///
/// Note that Win32 reports a file being deleted as "access denied", so an error from
/// `std` can become `Denied` where `stat` and `list` return `Busy`.
// </llm-prose>
pub fn os_errno(number: i32) -> Errno {
    let kind = match u32::try_from(number) {
        Ok(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY) => {
            ErrnoKind::Gone
        }
        Ok(ERROR_ACCESS_DENIED) => ErrnoKind::Denied,
        Ok(ERROR_DELETE_PENDING) => ErrnoKind::Busy,
        Ok(_) | Err(_) => ErrnoKind::Other,
    };
    Errno::new(kind, number)
}

pub(crate) fn errno_of(error: &io::Error) -> Errno {
    os_errno(error.raw_os_error().unwrap_or(ERROR_GEN_FAILURE as i32))
}

// <llm-prose>
/// Unlisted statuses never map to `Gone`, so watchy doesn't mistakenly remove a file from
/// its view.
// </llm-prose>
pub(crate) fn errno(status: NTSTATUS) -> Errno {
    let kind = match status {
        // <llm-prose>
        // `STATUS_REPARSE_POINT_ENCOUNTERED` means a directory above the final component
        // is a symlink, junction, or mounted volume. Watchy treats those as leaves, so
        // nothing is below them.
        // </llm-prose>
        STATUS_OBJECT_NAME_NOT_FOUND
        | STATUS_OBJECT_PATH_NOT_FOUND
        | STATUS_NOT_A_DIRECTORY
        | STATUS_REPARSE_POINT_ENCOUNTERED => ErrnoKind::Gone,
        STATUS_ACCESS_DENIED => ErrnoKind::Denied,
        // <llm-prose>
        // `RtlNtStatusToDosError` maps this status to "access denied", so we return
        // `ERROR_DELETE_PENDING` directly.
        // </llm-prose>
        STATUS_DELETE_PENDING => {
            return Errno::new(ErrnoKind::Busy, ERROR_DELETE_PENDING as i32);
        }
        _ => ErrnoKind::Other,
    };
    // <llm-prose>
    // SAFETY: `RtlNtStatusToDosError` accepts any `NTSTATUS` value and takes no pointers.
    // </llm-prose>
    let number = unsafe { RtlNtStatusToDosError(status) };
    // <llm-prose>
    // Unmapped statuses return `ERROR_MR_MID_NOT_FOUND`. We keep the status itself with
    // the bit `std` uses to mark an `NTSTATUS`, so the error message still says what
    // happened.
    // </llm-prose>
    const FACILITY_NT_BIT: NTSTATUS = 0x1000_0000;
    if number == ERROR_MR_MID_NOT_FOUND {
        return Errno::new(kind, status | FACILITY_NT_BIT);
    }
    Errno::new(kind, number as i32)
}

fn stat_handle(file: BorrowedHandle<'_>) -> Result<Stat, Errno> {
    stat_of(&RawStat::of(file).map_err(errno)?)
}

fn stat_of(raw: &RawStat) -> Result<Stat, Errno> {
    // <llm-prose>
    // Reparse tags with this bit set stand for another file or directory, such as
    // symlinks, junctions, and mounted volumes.
    // </llm-prose>
    const NAME_SURROGATE: u32 = 0x2000_0000;
    let attributes = raw.basic.FileAttributes;
    let is_link = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && raw.basic.ReparseTag & NAME_SURROGATE != 0;
    let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let kind = if is_link {
        FileKind::Symlink
    } else if is_dir {
        FileKind::Dir
    } else {
        FileKind::File
    };
    // <llm-prose>
    // Windows has no Unix mode, so we synthesize one like Watchman does because clients
    // expect it.
    // </llm-prose>
    let is_read_only = attributes & FILE_ATTRIBUTE_READONLY != 0;
    let read_write = if is_read_only { 0o444 } else { 0o666 };
    let search = if kind == FileKind::Dir { 0o111 } else { 0 };
    let ListedId { ino, ino_high } = ListedId::from_le_bytes(raw.id.FileId.Identifier);
    let size = u64::try_from(raw.basic.EndOfFile)
        .map_err(|_| Errno::new(ErrnoKind::Other, ERROR_INVALID_DATA as i32))?;
    Ok(Stat {
        kind,
        id: FileId { dev: DeviceId(raw.id.VolumeSerialNumber), ino, ino_high },
        size,
        permissions: Permissions::new(read_write | search),
        uid: Uid(0),
        gid: Gid(0),
        nlink: u64::from(raw.basic.NumberOfLinks),
        mtime: Timestamp::from_windows(raw.basic.LastWriteTime),
        ctime: Timestamp::from_windows(raw.basic.ChangeTime),
        birth: BirthTime::from_windows(raw.basic.CreationTime),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::{BTreeMap, BTreeSet, btree_map::Entry},
        ffi::OsString,
        fs::{self, FileTimes, OpenOptions},
        io::Write,
        os::windows::{
            ffi::OsStringExt,
            fs::{FileTimesExt, OpenOptionsExt},
            io::{AsRawHandle, OwnedHandle},
        },
        path::Path,
        process::Command,
        ptr::null_mut,
    };
    use tempfile::TempDir;
    use watchy_core::stat::{Ino, InoHigh};
    use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;
    use windows_sys::Win32::{
        Foundation::{
            ERROR_REPARSE_POINT_ENCOUNTERED, ERROR_SHARING_VIOLATION,
            STATUS_DFS_EXIT_PATH_FOUND, STATUS_NO_SUCH_FILE, STATUS_SHARING_VIOLATION,
        },
        Storage::FileSystem::{
            DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_WRITE_ATTRIBUTES,
        },
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_DELETE_REPARSE_POINT, FSCTL_SET_REPARSE_POINT},
        },
    };

    struct Root {
        dir: TempDir,
        handle: OwnedHandle,
    }

    impl Root {
        fn new() -> Self {
            let dir = TempDir::new().expect("a temporary directory can be made");
            let handle = OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(dir.path())
                .expect("the directory can be opened")
                .into();
            Self { dir, handle }
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn stat(&self, path: &str) -> Result<Stat, Errno> {
            stat(self.handle.as_handle(), &rel(path))
        }

        fn list(&self, path: &str) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
            list(self.handle.as_handle(), &rel(path), FileSystem::Ntfs)
        }

        fn names(&self, path: &str) -> Vec<String> {
            let (_, entries) = self.list(path).expect("the directory can be listed");
            let name = |entry: &WindowsEntry| {
                String::from_utf8_lossy(entry.name.as_bytes()).into_owned()
            };
            let mut names: Vec<String> = entries.iter().map(name).collect();
            names.sort();
            names
        }
    }

    fn rel(path: &str) -> RelPath {
        RelPath::new(path.as_bytes()).expect("the path is valid")
    }

    const FILE_NOT_FOUND: Errno =
        Errno::new(ErrnoKind::Gone, ERROR_FILE_NOT_FOUND as i32);
    const PATH_NOT_FOUND: Errno =
        Errno::new(ErrnoKind::Gone, ERROR_PATH_NOT_FOUND as i32);
    const NOT_A_DIRECTORY: Errno = Errno::new(ErrnoKind::Gone, ERROR_DIRECTORY as i32);
    const DELETE_PENDING: Errno =
        Errno::new(ErrnoKind::Busy, ERROR_DELETE_PENDING as i32);

    // --- Stats ---

    #[test]
    fn a_stat_has_what_the_open_file_has() {
        let root = Root::new();
        fs::write(root.path().join("file"), "12345").expect("the file is written");
        fs::create_dir(root.path().join("dir")).expect("the directory is made");

        let file = root.stat("file").expect("the file is there");
        assert_eq!(file.kind, FileKind::File);
        assert_eq!(file.size, 5);
        assert_eq!(file.nlink, 1);
        assert_eq!(file.permissions, Permissions::new(0o666));
        let opened = File::open(root.path().join("file")).expect("the file opens");
        assert_eq!(stat_file(&opened).expect("the open file has metadata"), file);

        let dir = root.stat("dir").expect("the directory is there");
        assert_eq!(dir.kind, FileKind::Dir);
        assert_eq!(dir.permissions, Permissions::new(0o777));
        assert_eq!(dir.id.dev, file.id.dev);
        assert_ne!(dir.id, file.id);

        let root_stat = root.stat("").expect("the root is there");
        assert_eq!(root_stat.kind, FileKind::Dir);
        assert_eq!(root.stat("FILE"), Ok(file));
        fs::write(root.path().join("dir/inner"), "").expect("the file is written");
        assert_eq!(root.stat("dir/inner").map(|stat| stat.kind), Ok(FileKind::File));
    }

    #[test]
    fn each_time_comes_from_its_own_field() {
        let root = Root::new();
        let path = root.path().join("file");
        fs::write(&path, "").expect("the file is written");
        let created = Timestamp { secs: 315_532_800, nanos: 200 };
        let modified = Timestamp { secs: -315_619_200, nanos: 100 };
        let system_time = |time: Timestamp| {
            let nanos = Duration::from_nanos(u64::from(time.nanos));
            match u64::try_from(time.secs) {
                Ok(secs) => UNIX_EPOCH + Duration::from_secs(secs) + nanos,
                Err(_) => {
                    UNIX_EPOCH - Duration::from_secs(time.secs.unsigned_abs()) + nanos
                }
            }
        };
        let times = FileTimes::new()
            .set_created(system_time(created))
            .set_modified(system_time(modified));
        let file = OpenOptions::new().write(true).open(&path).expect("the file opens");
        file.set_times(times).expect("the times are set");
        drop(file);

        let stat = root.stat("file").expect("the file is there");
        assert_eq!(stat.mtime, modified);
        assert_eq!(stat.birth.map(BirthTime::time), Some(created));
        let in_2000 = Timestamp { secs: 946_684_800, nanos: 0 };
        assert!(stat.ctime > in_2000, "the change time is from today: {stat:?}");
    }

    #[test]
    fn a_read_only_file_and_a_second_link_show_in_the_stat() {
        let root = Root::new();
        let path = root.path().join("file");
        fs::write(&path, "").expect("the file is written");
        fs::hard_link(&path, root.path().join("link")).expect("the link is made");
        let mut permissions =
            fs::metadata(&path).expect("the file is there").permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions.clone()).expect("the attribute is set");

        let file = root.stat("file").expect("the file is there");
        assert_eq!(file.nlink, 2);
        assert_eq!(file.permissions, Permissions::new(0o444));
        assert_eq!(root.stat("link"), Ok(file));

        #[expect(clippy::permissions_set_readonly_false, reason = "this is Windows")]
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).expect("the attribute is cleared");
    }

    #[test]
    fn what_isnt_there_is_gone() {
        let root = Root::new();
        fs::write(root.path().join("file"), "").expect("the file is written");
        assert_eq!(root.stat("missing"), Err(FILE_NOT_FOUND));
        assert_eq!(root.stat("missing/below"), Err(PATH_NOT_FOUND));
        assert_eq!(root.stat("file/below"), Err(PATH_NOT_FOUND));
        assert_eq!(root.list("missing"), Err(FILE_NOT_FOUND));
        assert_eq!(root.list("file"), Err(NOT_A_DIRECTORY));
    }

    #[test]
    fn a_junction_is_a_leaf() {
        let root = Root::new();
        let outside = TempDir::new().expect("a temporary directory can be made");
        fs::write(outside.path().join("secret"), "").expect("the file is written");
        let junction = root.path().join("junction");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&junction, outside.path()])
            .output()
            .expect("cmd runs");
        assert!(made.status.success(), "{made:?}");
        assert!(junction.join("secret").exists(), "the junction leads outside");

        assert_eq!(root.stat("junction").map(|stat| stat.kind), Ok(FileKind::Symlink));
        let through = Errno::new(ErrnoKind::Gone, ERROR_REPARSE_POINT_ENCOUNTERED as i32);
        assert_eq!(root.stat("junction/secret"), Err(through));
        assert_eq!(root.list("junction"), Err(NOT_A_DIRECTORY));
        assert_eq!(root.names(""), ["junction"]);
    }

    // <llm-prose>
    // `FILE_FLAG_DELETE_ON_CLOSE` uses the older deletion behavior, where closing that
    // handle leaves the name in place until every other handle closes too.
    // </llm-prose>
    #[test]
    fn a_file_that_is_being_deleted_is_busy() {
        let root = Root::new();
        let path = root.path().join("file");
        fs::write(&path, "").expect("the file is written");
        let holder = File::open(&path).expect("the file opens");
        let deleter = OpenOptions::new()
            .access_mode(DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&path)
            .expect("the file opens for deleting");
        drop(deleter);

        assert_eq!(root.stat("file"), Err(DELETE_PENDING));
        assert_eq!(root.names(""), ["file"], "the name is still listed");
        drop(holder);
    }

    // <llm-prose>
    // We hold the file exclusively from creation so no scanner can open it first and make
    // `share_mode(0)` fail.
    // </llm-prose>
    #[test]
    fn a_file_that_is_held_without_sharing_can_be_statted() {
        let root = Root::new();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(root.path().join("file"))
            .expect("the file is created");
        file.write_all(b"12345").expect("the file is written");
        assert_eq!(root.stat("file").map(|stat| stat.size), Ok(5));
    }

    // --- Reparse points ---

    // <llm-prose>
    // Because `tag` is a non-Microsoft tag, no driver acts on it, and the kernel requires
    // a GUID in the buffer.
    // </llm-prose>
    fn change_reparse_point(dir: &Path, control: u32, tag: u32) {
        let dir = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)
            .expect("the directory opens");
        let mut buffer = [7u8; 24];
        buffer[..4].copy_from_slice(&tag.to_le_bytes());
        buffer[4..8].fill(0);
        let mut returned = 0;
        // <llm-prose>
        // SAFETY: `dir` is an open synchronous handle (opened with `OpenOptions` without
        // `FILE_FLAG_OVERLAPPED`), so passing a null `OVERLAPPED` is allowed. `buffer` is
        // readable for `buffer.len()` bytes, and the kernel reads at most the
        // `buffer.len()` bytes we pass. There is no output buffer (null with length 0),
        // so the kernel writes only to `returned`, a local variable valid for writing one
        // `u32`.
        // </llm-prose>
        let ok = unsafe {
            DeviceIoControl(
                dir.as_raw_handle(),
                control,
                buffer.as_ptr().cast(),
                buffer.len() as u32,
                null_mut(),
                0,
                &raw mut returned,
                null_mut(),
            )
        };
        assert_ne!(ok, 0, "{}", io::Error::last_os_error());
    }

    #[test]
    fn a_directory_with_another_reparse_point_cant_be_listed() {
        const TAG: u32 = 0x1000_0F0F;
        let root = Root::new();
        let dir = root.path().join("dir");
        fs::create_dir(&dir).expect("the directory is made");
        fs::write(dir.join("file"), "x").expect("the file is written");
        assert_eq!(root.names("dir"), ["file"]);
        change_reparse_point(&dir, FSCTL_SET_REPARSE_POINT, TAG);

        assert_eq!(root.stat("dir").map(|stat| stat.kind), Ok(FileKind::Dir));
        assert_eq!(root.stat("dir/file").map(|stat| stat.size), Ok(1));
        let unreadable = Errno::new(ErrnoKind::Denied, ERROR_CANT_ACCESS_FILE as i32);
        assert_eq!(root.list("dir"), Err(unreadable));

        change_reparse_point(&dir, FSCTL_DELETE_REPARSE_POINT, TAG);
        assert_eq!(root.names("dir"), ["file"]);
    }

    #[test]
    fn only_a_reparse_point_with_the_link_bit_is_a_symlink() {
        const SYMLINK: u32 = 0xA000_000C;
        const MOUNT_POINT: u32 = 0xA000_0003;
        const CLOUD: u32 = 0x9000_001A;
        const DEDUP: u32 = 0x8000_0013;
        let directory = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        for (attributes, tag, kind, mode) in [
            (FILE_ATTRIBUTE_REPARSE_POINT, SYMLINK, FileKind::Symlink, 0o666),
            (directory, SYMLINK, FileKind::Symlink, 0o666),
            (directory, MOUNT_POINT, FileKind::Symlink, 0o666),
            (directory, CLOUD, FileKind::Dir, 0o777),
            (FILE_ATTRIBUTE_REPARSE_POINT, DEDUP, FileKind::File, 0o666),
            (FILE_ATTRIBUTE_DIRECTORY, 0, FileKind::Dir, 0o777),
            (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY, 0, FileKind::Dir, 0o555),
            (FILE_ATTRIBUTE_READONLY, 0, FileKind::File, 0o444),
            (0, SYMLINK, FileKind::File, 0o666),
        ] {
            let mut raw = RawStat::default();
            raw.basic.FileAttributes = attributes;
            raw.basic.ReparseTag = tag;
            let stat = stat_of(&raw).expect("the size isn't negative");
            let found = (stat.kind, stat.permissions);
            assert_eq!(found, (kind, Permissions::new(mode)), "{attributes:#x} {tag:#x}");
        }
    }

    #[test]
    fn a_stat_keeps_both_halves_of_the_file_id() {
        let mut raw = RawStat::default();
        raw.id.VolumeSerialNumber = 0x1122_3344_5566_7788;
        raw.id.FileId.Identifier =
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        raw.basic.EndOfFile = 5;
        raw.basic.NumberOfLinks = 3;
        const SECOND: i64 = 10_000_000;
        const IN_1970: i64 = 116_444_736_000_000_000;
        raw.basic.CreationTime = IN_1970 + SECOND;
        raw.basic.LastAccessTime = IN_1970 + 2 * SECOND;
        raw.basic.LastWriteTime = IN_1970 + 3 * SECOND;
        raw.basic.ChangeTime = IN_1970 + 4 * SECOND;
        let expected = Stat {
            kind: FileKind::File,
            id: FileId {
                dev: DeviceId(0x1122_3344_5566_7788),
                ino: Ino(0x0807_0605_0403_0201),
                ino_high: InoHigh(0x100F_0E0D_0C0B_0A09),
            },
            size: 5,
            permissions: Permissions::new(0o666),
            uid: Uid(0),
            gid: Gid(0),
            nlink: 3,
            mtime: Timestamp { secs: 3, nanos: 0 },
            ctime: Timestamp { secs: 4, nanos: 0 },
            birth: BirthTime::from_windows(IN_1970 + SECOND),
        };
        assert_eq!(stat_of(&raw), Ok(expected));

        raw.basic.EndOfFile = -1;
        let invalid = Errno::new(ErrnoKind::Other, ERROR_INVALID_DATA as i32);
        assert_eq!(stat_of(&raw), Err(invalid));
    }

    // --- Listings ---

    #[test]
    fn a_listing_has_every_name_once() {
        let root = Root::new();
        fs::create_dir(root.path().join("dir")).expect("the directory is made");
        assert_eq!(root.names("dir"), Vec::<String>::new());

        // <llm-prose>
        // These 3,000 long names exceed one buffer, so listing takes several calls.
        // </llm-prose>
        let mut expected: Vec<String> = (0..3000)
            .map(|number| format!("a file with a long name {number:04}"))
            .collect();
        for name in &expected {
            fs::write(root.path().join("dir").join(name), "")
                .expect("the file is written");
        }
        let before = root.stat("dir").expect("the directory is there");
        let (stat, _) = root.list("dir").expect("the directory can be listed");
        assert_eq!(stat, before);
        expected.sort();
        assert_eq!(root.names("dir"), expected);
    }

    #[test]
    fn a_listing_has_the_ids_that_a_stat_returns() {
        let root = Root::new();
        fs::write(root.path().join("Long file name.txt"), "")
            .expect("the file is written");
        fs::write(root.path().join("SHORT.TXT"), "").expect("the file is written");
        let (_, mut entries) = root.list("").expect("the root can be listed");
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let [long, short] = &entries[..] else {
            panic!("two files are listed: {entries:?}")
        };
        assert_eq!(long.name.as_bytes(), b"Long file name.txt");
        assert_eq!(short.name.as_bytes(), b"SHORT.TXT");
        for entry in &entries {
            let name = String::from_utf8_lossy(entry.name.as_bytes()).into_owned();
            let stat = root.stat(&name).expect("the file is there");
            assert_eq!(entry.id, Some(ListedId::of(stat.id)), "{name}");
        }
    }

    #[test]
    fn a_name_that_isnt_utf16_can_be_listed_and_statted() {
        let root = Root::new();
        let name = OsString::from_wide(&[0x61, 0xD800, 0x62]);
        fs::write(root.path().join(&name), "x").expect("the file is written");
        let (_, entries) = root.list("").expect("the root can be listed");
        let [entry] = &entries[..] else { panic!("one file is listed: {entries:?}") };
        assert_eq!(entry.name.as_bytes(), b"a\xed\xa0\x80b");
        let found = stat(root.handle.as_handle(), &RelPath::root().join(&entry.name));
        assert_eq!(found.map(|stat| stat.size), Ok(1));
    }

    // --- Errors ---

    #[test]
    fn win32_numbers_have_the_kinds_that_the_engine_acts_on() {
        for (number, kind) in [
            (ERROR_FILE_NOT_FOUND, ErrnoKind::Gone),
            (ERROR_PATH_NOT_FOUND, ErrnoKind::Gone),
            (ERROR_DIRECTORY, ErrnoKind::Gone),
            (ERROR_ACCESS_DENIED, ErrnoKind::Denied),
            (ERROR_DELETE_PENDING, ErrnoKind::Busy),
            // <llm-prose>
            // Unix `EACCES` (13) and `ENOTDIR` (20) mean different errors on Windows.
            // </llm-prose>
            (13, ErrnoKind::Other),
            (20, ErrnoKind::Other),
            (ERROR_SHARING_VIOLATION, ErrnoKind::Other),
        ] {
            assert_eq!(os_errno(number as i32), Errno::new(kind, number as i32));
        }
        assert_eq!(os_errno(-1), Errno::new(ErrnoKind::Other, -1));
    }

    #[test]
    fn only_listed_statuses_are_gone() {
        const UNKNOWN_STATUS: NTSTATUS = 0xC0EE_0001_u32 as NTSTATUS;
        for (status, expected) in [
            (STATUS_OBJECT_NAME_NOT_FOUND, FILE_NOT_FOUND),
            (STATUS_OBJECT_PATH_NOT_FOUND, PATH_NOT_FOUND),
            (STATUS_NOT_A_DIRECTORY, NOT_A_DIRECTORY),
            (
                STATUS_ACCESS_DENIED,
                Errno::new(ErrnoKind::Denied, ERROR_ACCESS_DENIED as i32),
            ),
            (STATUS_DELETE_PENDING, DELETE_PENDING),
            // <llm-prose>
            // Windows maps these two to `ERROR_FILE_NOT_FOUND` and
            // `ERROR_PATH_NOT_FOUND`, yet neither means the path is missing. For example,
            // `STATUS_NO_SUCH_FILE` comes from listing a directory without any entries,
            // not even `.` and `..`, such as the root of an empty volume.
            // </llm-prose>
            (
                STATUS_NO_SUCH_FILE,
                Errno::new(ErrnoKind::Other, ERROR_FILE_NOT_FOUND as i32),
            ),
            (
                STATUS_DFS_EXIT_PATH_FOUND,
                Errno::new(ErrnoKind::Other, ERROR_PATH_NOT_FOUND as i32),
            ),
            (UNKNOWN_STATUS, Errno::new(ErrnoKind::Other, UNKNOWN_STATUS | 0x1000_0000)),
            (
                STATUS_SHARING_VIOLATION,
                Errno::new(ErrnoKind::Other, ERROR_SHARING_VIOLATION as i32),
            ),
        ] {
            assert_eq!(errno(status), expected, "{status:#x}");
        }
    }

    // --- Names that differ in case ---

    fn upcased(name: &str) -> Vec<u16> {
        // <llm-prose>
        // SAFETY: `RtlUpcaseUnicodeChar` takes a `WCHAR` (`u16`) by value and returns
        // one. Microsoft's `wdm.h` documentation lists one requirement,
        // `IRQL <= APC_LEVEL`, which user-mode code always meets.
        // </llm-prose>
        name.encode_utf16().map(|unit| unsafe { RtlUpcaseUnicodeChar(unit) }).collect()
    }

    // <llm-prose>
    // Watchy could miss a change if `spelling_key` differed for two names of the same
    // file.
    // </llm-prose>
    #[test]
    fn a_volume_joins_the_names_that_the_uppercase_table_joins() {
        let dir = TempDir::new().expect("a temporary directory can be made");
        let mut texts = BTreeSet::new();
        for c in ('\u{1}'..=char::MAX).filter(|c| !r#"/\:*?"<>|"#.contains(*c)) {
            let lower = c.to_lowercase().to_string();
            let upper = c.to_uppercase().to_string();
            let upper_of_lower = lower.to_uppercase();
            let same = c.to_string();
            if lower != same || upper != same {
                texts.extend([same, lower, upper, upper_of_lower]);
            }
        }

        let mut first_names: BTreeMap<Vec<u16>, String> = BTreeMap::new();
        let mut joined = 0;
        for text in &texts {
            let name = format!("m{text}n");
            let created = fs::File::create_new(dir.path().join(&name));
            let is_new = match created {
                Ok(_) => true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
                Err(error) => panic!("creating {name:?}: {error}"),
            };
            match (is_new, first_names.entry(upcased(&name))) {
                (true, Entry::Vacant(entry)) => {
                    entry.insert(name);
                }
                (false, Entry::Occupied(entry)) => {
                    joined += 1;
                    let key = |name: &str| {
                        Name::new(name.as_bytes())
                            .expect("the name is valid")
                            .spelling_key()
                    };
                    let first = entry.get();
                    assert_eq!(key(&name), key(first), "{name} and {first} are one file");
                }
                (true, Entry::Occupied(entry)) => panic!(
                    "the table takes {name:?} and {:?} as one name, and the volume doesn't",
                    entry.get(),
                ),
                (false, Entry::Vacant(_)) => panic!(
                    "the volume takes {name:?} as a name that is there, and the table doesn't",
                ),
            }
        }
        println!("{joined} of {} names were joined", texts.len());
        assert!(joined > 0, "the volume ignores case");
    }
}
