// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::{EventSource, SourceKind},
    convert::{self, errno, lookup_errno},
    fs_type::FsType,
    kernel_memory, walk,
};
use rustix::{
    event::port,
    fd::{AsFd, AsRawFd, OwnedFd},
    fs::{AtFlags, CWD, Dir, Mode, OFlags, fstat, openat, statat},
    io::{Errno as RawErrno, FdFlags, fcntl_setfd},
};
use std::{
    collections::HashMap,
    ffi::{CString, c_char, c_int, c_uint, c_void},
    fmt, io,
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    time::Duration,
};
use watchgoose_core::{
    dirs::{DirSys, Entry, EventSupport, Found},
    errno::Errno,
    path::{Name, RelPath},
    ports::{
        AssociationId, FailedAllocations, FoundBy, MountTableTime, PortEvent,
        PortEventKind, PortSys, Target,
    },
    stat::{Stat, Timestamp},
};

pub(crate) const SEARCH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as c_uint);

#[derive(Debug)]
pub struct IllumosDirs {
    root: PathBuf,
}

impl IllumosDirs {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl DirSys for IllumosDirs {
    type Dir = OwnedFd;
    type Reader = Dir;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn uptime(&mut self) -> Duration {
        convert::uptime()
    }

    fn open_root(&mut self) -> Result<OwnedFd, Errno> {
        let flags = SEARCH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        openat(CWD, &self.root, flags, Mode::empty()).map_err(lookup_errno)
    }

    fn open_dir(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let Some((parent, name)) = path.split_last() else {
            return openat(root, c".", flags, Mode::empty()).map_err(errno);
        };
        let parent = walk::open_dir(root.as_fd(), &parent, SEARCH)?;
        openat(&parent, name.as_bytes(), flags | OFlags::NOFOLLOW, Mode::empty())
            .map_err(lookup_errno)
    }

    fn open_parent(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        walk::open_dir(root.as_fd(), path, SEARCH)
    }

    fn stat_in(&mut self, dir: &OwnedFd, name: &Name) -> Result<Found, Errno> {
        statat(dir, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW)
            .map(|raw| convert::found(&raw))
            .map_err(lookup_errno)
    }

    fn stat_dir(&mut self, dir: &OwnedFd) -> Result<Found, Errno> {
        fstat(dir).map(|raw| convert::found(&raw)).map_err(errno)
    }

    fn start_reading(&mut self, dir: &OwnedFd) -> Result<Dir, Errno> {
        convert::read_from_start(dir)
    }

    fn read_dir(&mut self, reader: &mut Dir) -> Result<Option<Vec<Entry>>, Errno> {
        convert::next_names(reader)
    }

    fn event_support(&mut self, dir: &OwnedFd) -> Result<EventSupport, Errno> {
        event_support(dir)
    }
}

pub(crate) fn event_support(dir: &OwnedFd) -> Result<EventSupport, Errno> {
    Ok(support_of(&FsType::of_file(dir).map_err(convert::io_errno)?))
}

pub(crate) fn support_of(fs_type: &FsType) -> EventSupport {
    const LOCAL: &[&str] = &["zfs", "tmpfs", "ufs"];
    if LOCAL.contains(&fs_type.as_str()) {
        EventSupport::Local
    } else {
        EventSupport::Partial
    }
}

fn last_errno() -> Errno {
    convert::io_errno(io::Error::last_os_error())
}

const OPEN_FILES: &str = "/proc/self/fd";

const FILE_MODIFIED: c_int = 0x2;
const FILE_ATTRIB: c_int = 0x4;
// <llm-prose>
// When `ftruncate` truncates a file to zero, the kernel generates only `FILE_TRUNC`, so
// we request it. Truncating to any other size generates no event, which is a known limit.
// </llm-prose>
const FILE_TRUNC: c_int = 0x10_0000;
const UNMOUNTED: c_int = 0x2000_0000;
const MOUNTEDOVER: c_int = 0x4000_0000;
const FILE_NOFOLLOW: c_int = 0x1000_0000;
const EVENTS_PER_READ: usize = 256;

// <llm-prose>
/// An event port that watches the files and directories of one root.
///
/// Although the kernel copies the `FileObj` passed to `port_associate`, it identifies the
/// association by the struct's address, so a second call with the same address replaces
/// the first. Keeping each `FileObj` in `objects` until `dissociate` prevents a new
/// `FileObj` from getting the same address and silently removing the old file's
/// association.
// </llm-prose>
pub struct IllumosPort {
    root: PathBuf,
    found_by: FoundBy,
    capacity: usize,
    mount_table: Result<OwnedFd, Errno>,
    port: Arc<OwnedFd>,
    objects: HashMap<AssociationId, Box<FileObj>>,
}

impl IllumosPort {
    pub fn new(root: PathBuf) -> Result<Self, Errno> {
        // <llm-prose>
        // A port keeps the `process.max-port-events` limit from when it was created, so
        // we read it before and after creation and take the lower value. Overestimating
        // it is dangerous because a full port can silently fail to watch a file or drop
        // an event.
        // </llm-prose>
        let limit_before = max_port_events()?;
        let port = port::create().map_err(errno)?;
        fcntl_setfd(&port, FdFlags::CLOEXEC).map_err(errno)?;
        let capacity = max_port_events()?.min(limit_before);
        // <llm-prose>
        // Without `/proc` (for example, in a chroot), `path_to` falls back to the full
        // path, which may resolve to the wrong file, so gander doesn't rely on events
        // alone.
        // </llm-prose>
        let has_proc =
            FsType::of(Path::new(OPEN_FILES)).is_ok_and(|fs| fs.as_str() == "proc");
        let found_by = if has_proc { FoundBy::Directory } else { FoundBy::Path };
        let port = Arc::new(port);
        let mount_table = open_mount_table();
        let objects = HashMap::new();
        Ok(Self { root, found_by, capacity, mount_table, port, objects })
    }

    pub fn event_source(&self) -> EventSource {
        EventSource { fd: self.port.clone(), kind: SourceKind::Queue }
    }

    fn get_events(
        &self,
        events: &mut [MaybeUninit<libc::port_event>],
    ) -> Result<usize, Errno> {
        let max = c_uint::try_from(events.len()).expect("the batch size is small");
        let mut count: c_uint = 1;
        let mut no_wait = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // <llm-prose>
        // SAFETY: `self.port` is an open event port, `events` is valid for writing `max`
        // entries, and `count` and `no_wait` point to initialized locals that outlive the
        // call.
        // </llm-prose>
        let result = unsafe {
            libc::port_getn(
                self.port.as_raw_fd(),
                events.as_mut_ptr().cast(),
                max,
                &raw mut count,
                &raw mut no_wait,
            )
        };
        if result != 0 {
            let error = last_errno();
            // <llm-prose>
            // `port_getn` can fail with `ETIME` when the timeout is zero and the port is
            // empty. It still sets `count`, so we don't treat `ETIME` as an error.
            // </llm-prose>
            if error != errno(RawErrno::TIME) {
                return Err(error);
            }
        }
        Ok(count as usize)
    }

    // <llm-prose>
    /// During an event replacement, the kernel holds a lock that `port_dissociate` also
    /// takes (see [`PortSys::read_events`]). Dissociating an unassociated address changes
    /// nothing, but blocks until the lock is free.
    // </llm-prose>
    fn wait_for_replaced_events(&self) {
        let never_associated = &raw const self.capacity;
        // <llm-prose>
        // SAFETY: `self.port` is open, and the kernel only compares the object address
        // without dereferencing it. Because we associate only addresses of boxed
        // `FileObj` values, `&self.capacity` has no association, so the call fails
        // without changing anything.
        // </llm-prose>
        unsafe {
            libc::port_dissociate(
                self.port.as_raw_fd(),
                libc::PORT_SOURCE_FILE,
                never_associated as usize,
            );
        }
    }

    // <llm-prose>
    /// `port_associate` takes a path rather than a descriptor. With `FoundBy::Directory`,
    /// we go through `/proc/self/fd` to `target.dir` because the full path may now
    /// resolve to a different file than the one gander statted.
    // </llm-prose>
    fn path_to(&self, target: &Target<'_, OwnedFd>) -> CString {
        let Target { dir, name, path } = target;
        let bytes = match self.found_by {
            FoundBy::Directory => {
                let mut bytes = format!("{OPEN_FILES}/{}", dir.as_raw_fd()).into_bytes();
                if let Some(name) = name {
                    bytes.push(b'/');
                    bytes.extend_from_slice(name.as_bytes());
                }
                bytes
            }
            FoundBy::Path if path.is_root() => self.root.as_os_str().as_bytes().to_vec(),
            FoundBy::Path => {
                self.root.join(path.as_path()).into_os_string().into_encoded_bytes()
            }
        };
        CString::new(bytes).expect("a path that was opened has no NUL bytes")
    }
}

impl fmt::Debug for IllumosPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IllumosPort")
            .field("root", &self.root)
            .field("found_by", &self.found_by)
            .field("capacity", &self.capacity)
            .field("mount_table", &self.mount_table)
            .field("port", &self.port)
            .field("associations", &self.objects.len())
            .finish()
    }
}

impl PortSys<OwnedFd> for IllumosPort {
    fn associate(
        &mut self,
        id: AssociationId,
        target: Target<'_, OwnedFd>,
        expected: &Stat,
    ) -> Result<FoundBy, Errno> {
        let path = self.path_to(&target);
        let to_timespec = |time: Timestamp| libc::timespec {
            tv_sec: time.secs,
            tv_nsec: i64::from(time.nanos),
        };
        let object = FileObj {
            // <llm-prose>
            // `port_associate` generates an event immediately if the file's mtime or
            // ctime differs from these values, so we don't miss changes made since the
            // stat. It compares atime only if we request access events.
            // </llm-prose>
            atime: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            mtime: to_timespec(expected.mtime),
            ctime: to_timespec(expected.ctime),
            pad: [0; 3],
            name: path.as_ptr().expose_provenance(),
        };
        // <llm-prose>
        // Boxing keeps each `FileObj` at a stable address when the map grows (see
        // `IllumosPort`), and overwriting an existing entry in place preserves its
        // address too.
        // </llm-prose>
        let object = self
            .objects
            .entry(id)
            .and_modify(|stored| **stored = object)
            .or_insert_with(|| Box::new(object));
        let address = &raw const **object;
        // <llm-prose>
        // SAFETY: All preconditions of `port_associate` hold:
        //
        // - `self.port` is open.
        // - `address` points to the `FileObj` stored in `self.objects`, which stays
        //   allocated until `dissociate`, and the kernel only reads it.
        // - `FileObj::name` holds the address of `path`'s NUL-terminated bytes, which
        //   outlive this call. The kernel copies them during `port_associate`, and
        //   neither the kernel nor our code uses that address afterward.
        // - `target` borrows the open directory, so a path through `/proc/self/fd` stays
        //   valid during the call.
        // - The user pointer only carries `id` and is never dereferenced.
        // </llm-prose>
        let result = unsafe {
            libc::port_associate(
                self.port.as_raw_fd(),
                libc::PORT_SOURCE_FILE,
                address.expose_provenance(),
                FILE_MODIFIED | FILE_ATTRIB | FILE_TRUNC | FILE_NOFOLLOW,
                ptr::without_provenance_mut::<c_void>(id.0 as usize),
            )
        };
        if result != 0 {
            return Err(last_errno());
        }
        Ok(self.found_by)
    }

    fn dissociate(&mut self, id: AssociationId) -> bool {
        let Some(object) = self.objects.remove(&id) else { return false };
        // <llm-prose>
        // SAFETY: `self.port` is open, and the kernel only compares the object address
        // without dereferencing it.
        // </llm-prose>
        let result = unsafe {
            libc::port_dissociate(
                self.port.as_raw_fd(),
                libc::PORT_SOURCE_FILE,
                (&raw const *object).addr(),
            )
        };
        result == 0
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn failed_allocations(&mut self) -> Result<FailedAllocations, Errno> {
        kernel_memory::failed_allocations()
    }

    fn mount_table_time(&mut self) -> Result<MountTableTime, Errno> {
        let table = self.mount_table.as_ref().map_err(|error| *error)?;
        let raw = fstat(table).map_err(errno)?;
        Ok(MountTableTime(convert::stat(&raw).mtime))
    }

    fn read_events(&mut self, events: &mut Vec<PortEvent>) -> Result<usize, Errno> {
        let mut raw = [const { MaybeUninit::uninit() }; EVENTS_PER_READ];
        let mut count = self.get_events(&mut raw)?;
        if count == 0 {
            self.wait_for_replaced_events();
            count = self.get_events(&mut raw)?;
        }
        for event in &raw[..count] {
            // <llm-prose>
            // SAFETY: `port_getn` initialized the first `count` elements of `raw`, and
            // `event` is one of them.
            // </llm-prose>
            let event = unsafe { event.assume_init_ref() };
            let id = AssociationId(event.portev_user as usize as u64);
            events.push(PortEvent { id, kind: kind_of(event.portev_events) });
        }
        Ok(count)
    }
}

// <llm-prose>
/// Gander checks only `/etc/mnttab`'s mtime, which changes on a mount or unmount even if
/// the event port dropped the event, and on `zfs rollback`, which generates no events.
// </llm-prose>
fn open_mount_table() -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    let table = openat(CWD, "/etc/mnttab", flags, Mode::empty()).map_err(errno)?;
    // <llm-prose>
    // In a chroot, `/etc/mnttab` can be a regular file whose mtime doesn't change on
    // mounts, so we accept only the real one on `mntfs`.
    // </llm-prose>
    match FsType::of_file(&table) {
        Ok(fs) if fs.as_str() == "mntfs" => Ok(table),
        Ok(_) => Err(errno(RawErrno::NOTSUP)),
        Err(error) => Err(convert::io_errno(error)),
    }
}

fn max_port_events() -> Result<usize, Errno> {
    unsafe extern "C" {
        fn rctlblk_size() -> usize;
        fn getrctl(
            name: *const c_char,
            old: *mut c_void,
            new: *mut c_void,
            flags: c_int,
        ) -> c_int;
        fn rctlblk_get_value(block: *mut c_void) -> u64;
    }
    // <llm-prose>
    // A limit can have several values, and `RCTL_FIRST` gets the lowest, which is what
    // applies.
    // </llm-prose>
    const RCTL_FIRST: c_int = 0;
    // <llm-prose>
    // SAFETY: `rctlblk_size` takes no arguments and has no preconditions.
    // </llm-prose>
    let size = unsafe { rctlblk_size() };
    // <llm-prose>
    // We only know `rctlblk_t`'s size, and it holds a 64-bit value, so we allocate `u64`
    // elements to get 64-bit alignment.
    // </llm-prose>
    let mut block = vec![0u64; size.div_ceil(size_of::<u64>())];
    let block = block.as_mut_ptr().cast();
    let name = c"process.max-port-events".as_ptr();
    // <llm-prose>
    // SAFETY: `name` is NUL-terminated, and `block` is valid for writing `rctlblk_size()`
    // bytes. With `RCTL_FIRST`, `getrctl` doesn't read the old block, so `old` can be
    // null.
    // </llm-prose>
    if unsafe { getrctl(name, ptr::null_mut(), block, RCTL_FIRST) } != 0 {
        return Err(last_errno());
    }
    // <llm-prose>
    // SAFETY: `getrctl` returned 0, so it filled in the block.
    // </llm-prose>
    let value = unsafe { rctlblk_get_value(block) };
    Ok(usize::try_from(value).unwrap_or(usize::MAX))
}

// <llm-prose>
/// This matches C's `file_obj_t` for `port_associate`. We store `name` as a `usize` (the
/// same size as `char *`) so the compiler sees that `IllumosPort` is `Send`.
// </llm-prose>
#[derive(Clone, Copy)]
#[repr(C)]
struct FileObj {
    atime: libc::timespec,
    mtime: libc::timespec,
    ctime: libc::timespec,
    pad: [usize; 3],
    name: usize,
}

// <llm-prose>
// An event can have several bits set, so the order of these checks matters:
//
// - Mount bits come first because a different file system may now be at the path.
// - After the mount bits, any other unrequested bit means the file was deleted, renamed,
//   or replaced. The kernel reports both the mount bits and those bits even though we
//   don't request them.
// </llm-prose>
fn kind_of(events: c_int) -> PortEventKind {
    if events & (UNMOUNTED | MOUNTEDOVER) != 0 {
        PortEventKind::MountChanged
    } else if events & !(FILE_MODIFIED | FILE_ATTRIB | FILE_TRUNC) != 0 {
        PortEventKind::Detached
    } else if events & (FILE_MODIFIED | FILE_TRUNC) != 0 {
        PortEventKind::Modified
    } else {
        PortEventKind::AttributesOnly
    }
}
