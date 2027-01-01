// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::{EventSource, SourceKind},
    bulk::BulkReader,
    convert::{self, errno, io_errno, lookup_errno},
    fs_type::FsType,
    root::OpenError,
    wake::{WakeReceiver, Waker},
    walk,
};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2_core_foundation::{CFArray, CFString};
use objc2_core_services::{
    ConstFSEventStreamRef, FSEventStreamContext, FSEventStreamCreate,
    FSEventStreamEventFlags, FSEventStreamEventId, FSEventStreamInvalidate,
    FSEventStreamRef, FSEventStreamRelease, FSEventStreamSetDispatchQueue,
    FSEventStreamStart, FSEventStreamStop, kFSEventStreamCreateFlagFileEvents,
    kFSEventStreamCreateFlagNoDefer, kFSEventStreamCreateFlagWatchRoot,
    kFSEventStreamEventFlagEventIdsWrapped, kFSEventStreamEventFlagHistoryDone,
    kFSEventStreamEventFlagItemCloned, kFSEventStreamEventFlagItemCreated,
    kFSEventStreamEventFlagItemRemoved, kFSEventStreamEventFlagItemRenamed,
    kFSEventStreamEventFlagKernelDropped, kFSEventStreamEventFlagMount,
    kFSEventStreamEventFlagMustScanSubDirs, kFSEventStreamEventFlagRootChanged,
    kFSEventStreamEventFlagUnmount, kFSEventStreamEventFlagUserDropped,
    kFSEventStreamEventIdSinceNow,
};
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL,
};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{AtFlags, CWD, Mode, OFlags, fstat, fstatfs, openat, statat},
    io::Errno as RawErrno,
};
use std::{
    env,
    ffi::{CStr, OsStr, OsString, c_char, c_void},
    fs::{self, File},
    io, iter,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use watchgoose_core::{
    dirs::{DirSys, Entry, EventSupport, Found},
    errno::Errno,
    fsevents::{Cookie, StreamEvent, StreamSys, Wait},
    path::{Name, RelPath},
    stat::{DeviceId, Timestamp},
};

const O_NOFOLLOW_ANY: OFlags =
    OFlags::from_bits_retain(libc::O_NOFOLLOW_ANY.cast_unsigned());
pub(crate) const O_EVTONLY: OFlags =
    OFlags::from_bits_retain(libc::O_EVTONLY.cast_unsigned());
const O_SEARCH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH.cast_unsigned());
const LONGEST_COOKIE_WAIT: Duration = Duration::from_secs(2);
// <llm-prose>
// A cookie's event arrives in about 2 to 12 milliseconds on an idle machine, so 100
// milliseconds leaves plenty of margin.
// </llm-prose>
const SHORTEST_COOKIE_WAIT: Duration = Duration::from_millis(100);
// <llm-prose>
/// The channel needs a limit because a sync can get stuck on an unresponsive file system
/// while nothing reads it. Dropping a batch causes a crawl.
// </llm-prose>
const WAITING_BATCHES: usize = 4_096;
const COOKIE_PREFIX: &str = "cookie-";
// <llm-prose>
// These flags mean events may be missing anywhere regardless of the path, whereas
// `MustScanSubDirs` alone means FSEvents merged events below the event's path.
// </llm-prose>
const DROPPED_ANYWHERE: u32 = kFSEventStreamEventFlagUserDropped
    | kFSEventStreamEventFlagKernelDropped
    | kFSEventStreamEventFlagEventIdsWrapped;
const DROPPED: u32 = kFSEventStreamEventFlagMustScanSubDirs | DROPPED_ANYWHERE;
const NAME_CHANGED: u32 = kFSEventStreamEventFlagItemCreated
    | kFSEventStreamEventFlagItemRemoved
    | kFSEventStreamEventFlagItemRenamed
    | kFSEventStreamEventFlagItemCloned;
// <llm-prose>
// These flags mean another file system may now sit at the path. Its files can have the
// same inode numbers and timestamps as the old ones, so gander treats everything at and
// below the path as changed.
// </llm-prose>
const MOUNT_CHANGED: u32 = kFSEventStreamEventFlagMount
    | kFSEventStreamEventFlagUnmount
    | kFSEventStreamEventFlagRootChanged;

// <llm-prose>
/// `root` must have its symlinks resolved, because the callback compares it against the
/// paths FSEvents reports.
// </llm-prose>
pub fn open(root: &Path) -> Result<(MacDirs, MacStream), OpenError> {
    let places = [Some(env::temp_dir()), user_temporary_dir()];
    let cookies = CookieDir::create(root, places.into_iter().flatten())?;
    let metadata =
        fs::metadata(&cookies.path).map_err(|source| cookies.cant_use(source))?;
    let cookie_device = DeviceId(metadata.dev());
    let stream = MacStream::start(root, cookies)?;
    Ok((MacDirs { root: root.to_owned(), cookie_device }, stream))
}

// <llm-prose>
/// Lookups below the root use `O_NOFOLLOW_ANY` because `O_NOFOLLOW` only applies to the
/// last path component.
// </llm-prose>
#[derive(Debug)]
pub struct MacDirs {
    root: PathBuf,
    cookie_device: DeviceId,
}

impl MacDirs {
    #[cfg(test)]
    pub(crate) fn for_test(root: PathBuf) -> Self {
        Self { root, cookie_device: DeviceId(0) }
    }
}

impl DirSys for MacDirs {
    type Dir = Arc<OwnedFd>;
    type Reader = BulkReader;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn uptime(&mut self) -> Duration {
        convert::uptime()
    }

    fn open_root(&mut self) -> Result<Arc<OwnedFd>, Errno> {
        let flags =
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let opened = openat(CWD, &self.root, flags, Mode::empty());
        opened.map(Arc::new).map_err(lookup_errno)
    }

    // <llm-prose>
    // `O_EVTONLY` lets the volume be unmounted while the directory stays open, which can
    // last until the watch ends (see `KqueueSys::register`). Listing the directory
    // through this file descriptor still works.
    // </llm-prose>
    fn open_dir(
        &mut self,
        root: &Arc<OwnedFd>,
        path: &RelPath,
    ) -> Result<Arc<OwnedFd>, Errno> {
        let flags = O_EVTONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        // <llm-prose>
        // Reusing or duplicating `root` would share its directory offset and lack
        // `O_EVTONLY`.
        // </llm-prose>
        if path.is_root() {
            let opened = openat(root, c".", flags, Mode::empty());
            return opened.map(Arc::new).map_err(errno);
        }
        open_below(root, path, O_EVTONLY)
    }

    fn open_parent(
        &mut self,
        root: &Arc<OwnedFd>,
        path: &RelPath,
    ) -> Result<Arc<OwnedFd>, Errno> {
        open_below(root, path, O_SEARCH)
    }

    fn stat_in(&mut self, dir: &Arc<OwnedFd>, name: &Name) -> Result<Found, Errno> {
        statat(dir, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW)
            .map(|raw| convert::found(&raw))
            .map_err(lookup_errno)
    }

    fn stat_dir(&mut self, dir: &Arc<OwnedFd>) -> Result<Found, Errno> {
        fstat(dir).map(|raw| convert::found(&raw)).map_err(errno)
    }

    fn start_reading(&mut self, dir: &Arc<OwnedFd>) -> Result<BulkReader, Errno> {
        BulkReader::new(dir.clone())
    }

    fn read_dir(&mut self, reader: &mut BulkReader) -> Result<Option<Vec<Entry>>, Errno> {
        reader.next_batch()
    }

    // <llm-prose>
    // Syncs rely on a cookie's event arriving after events for earlier changes, and that
    // ordering isn't known to hold across volumes.
    // </llm-prose>
    fn event_support(&mut self, dir: &Arc<OwnedFd>) -> Result<EventSupport, Errno> {
        if self.stat_dir(dir)?.stat.id.dev != self.cookie_device {
            return Ok(EventSupport::Partial);
        }
        Ok(support_of(&FsType::from_statfs(&fstatfs(dir).map_err(errno)?)))
    }
}

pub(crate) fn support_of(fs_type: &FsType) -> EventSupport {
    match fs_type.as_str() {
        "apfs" => EventSupport::LocalWithNotes,
        "hfs" => EventSupport::Local,
        _ => EventSupport::Partial,
    }
}

fn open_below(
    root: &OwnedFd,
    path: &RelPath,
    access: OFlags,
) -> Result<Arc<OwnedFd>, Errno> {
    let flags = access | OFlags::DIRECTORY | O_NOFOLLOW_ANY | OFlags::CLOEXEC;
    let opened = match openat(root, path.as_path(), flags, Mode::empty()) {
        Err(RawErrno::NAMETOOLONG) => walk::open_dir(root.as_fd(), path, access),
        opened => opened.map_err(lookup_errno),
    };
    opened.map(Arc::new)
}

#[derive(Debug)]
pub struct MacStream {
    // <llm-prose>
    /// This field must come first so the stream stops before `cookies` is removed and
    /// before `received` closes the channel.
    // </llm-prose>
    _stream: RawStream,
    cookies: CookieDir,
    received: Received,
    wakeups: WakeReceiver,
    next_cookie: u64,
    // <llm-prose>
    /// How long a sync waits for its cookie's event before crawling.
    ///
    /// With very many changes, that event can take minutes, so this timeout shrinks each
    /// time it expires and resets to two seconds once a cookie arrives in time.
    // </llm-prose>
    cookie_wait: Duration,
    deadline: Instant,
}

impl MacStream {
    fn start(root: &Path, cookies: CookieDir) -> Result<Self, OpenError> {
        let (waker, wakeups) = Waker::new()
            .map_err(|error| OpenError::Events { source: io_errno(error) })?;
        let (sender, batches) = mpsc::sync_channel(WAITING_BATCHES);
        let overflowed = Arc::new(AtomicBool::new(false));
        let received = Received { batches, overflowed: overflowed.clone() };
        let context = Context {
            root: root.to_owned(),
            cookies: cookies.path.clone(),
            sender,
            overflowed,
            waker,
        };
        let stream = RawStream::start([root, &cookies.path], context)?;
        Ok(Self {
            _stream: stream,
            cookies,
            received,
            wakeups,
            next_cookie: 0,
            cookie_wait: LONGEST_COOKIE_WAIT,
            deadline: Instant::now(),
        })
    }

    pub fn event_source(&self) -> EventSource {
        EventSource { fd: self.wakeups.fd().clone(), kind: SourceKind::Queue }
    }
}

impl StreamSys for MacStream {
    fn create_cookie(&mut self) -> Result<Cookie, Errno> {
        // <llm-prose>
        // Old wakeups would start a redundant sync. Clearing the pipe loses no needed
        // wakeup because the callback sends a batch before writing to the pipe.
        // </llm-prose>
        self.wakeups.clear();
        self.next_cookie += 1;
        self.deadline = Instant::now() + self.cookie_wait;
        let cookie = Cookie(self.next_cookie);
        self.cookies.create_cookie(cookie).map_err(io_errno)?;
        Ok(cookie)
    }

    fn remove_cookie(&mut self, cookie: Cookie) {
        self.cookies.remove_cookie(cookie);
    }

    fn wait_events(&mut self, events: &mut Vec<StreamEvent>) -> Wait {
        let left = self.deadline.saturating_duration_since(Instant::now());
        // <llm-prose>
        // The cookie's event may already be in the channel, for example if this thread
        // wasn't scheduled for a while, and the caller still looks for it even when we
        // return `TimedOut`.
        // </llm-prose>
        if left.is_zero() {
            self.received.take_all(events);
            self.cookie_wait = (self.cookie_wait / 4).max(SHORTEST_COOKIE_WAIT);
            return Wait::TimedOut;
        }
        match self.received.next(left) {
            Ok(batch) => {
                if batch.contains(&StreamEvent::Cookie(Cookie(self.next_cookie))) {
                    self.cookie_wait = LONGEST_COOKIE_WAIT;
                }
                events.extend(batch);
                Wait::Received
            }
            Err(
                mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected,
            ) => {
                self.cookie_wait = (self.cookie_wait / 4).max(SHORTEST_COOKIE_WAIT);
                Wait::TimedOut
            }
        }
    }

    fn arrived_events(&mut self, events: &mut Vec<StreamEvent>) {
        // <llm-prose>
        // Clearing the pipe after reading the channel could clear the wakeup for a batch
        // that is still queued.
        // </llm-prose>
        self.wakeups.clear();
        self.received.take_all(events);
    }
}

#[derive(Debug)]
struct Received {
    batches: mpsc::Receiver<Vec<StreamEvent>>,
    overflowed: Arc<AtomicBool>,
}

impl Received {
    fn next(
        &self,
        timeout: Duration,
    ) -> Result<Vec<StreamEvent>, mpsc::RecvTimeoutError> {
        let mut batch = self.batches.recv_timeout(timeout)?;
        self.note_overflow(&mut batch);
        Ok(batch)
    }

    fn take_all(&self, events: &mut Vec<StreamEvent>) {
        // <llm-prose>
        // The callback can keep sending, so we cap the drain at `WAITING_BATCHES`. Any
        // batch left behind was sent after wakeups were cleared, so its wakeup is still
        // in the pipe.
        // </llm-prose>
        events.extend(self.batches.try_iter().take(WAITING_BATCHES).flatten());
        self.note_overflow(events);
    }

    // <llm-prose>
    // Checking `overflowed` before reading the channel could let a sync receive its
    // cookie and miss that an earlier batch was dropped.
    //
    // Checking afterward is enough because the callback runs on a serial queue, so after
    // dropping a batch it sets `overflowed` before sending any later batch, including the
    // cookie's.
    // </llm-prose>
    fn note_overflow(&self, events: &mut Vec<StreamEvent>) {
        if self.overflowed.swap(false, Ordering::AcqRel) {
            events.push(StreamEvent::MustScan(RelPath::root()));
        }
    }
}

#[derive(Debug)]
struct CookieDir {
    path: PathBuf,
    not_removed: Vec<Cookie>,
}

impl CookieDir {
    // <llm-prose>
    /// We never place the cookie directory inside `root`, because every sync would then
    /// modify the tree.
    ///
    /// We prefer `root`'s volume because nothing at all is known about event order
    /// between volumes. Even within one volume, a later change's event, including a
    /// cookie's, can arrive before an earlier one's (see `fsevents-order` in
    /// `docs/platform-defects.md`). That is a known limit for file contents, while the
    /// kqueue handles names.
    // </llm-prose>
    fn create<I>(root: &Path, places: I) -> Result<Self, OpenError>
    where
        I: IntoIterator<Item = PathBuf>,
    {
        let device = fs::metadata(root).ok().map(|root| root.dev());
        let mut first_problem = None;
        let mut elsewhere = None;
        for parent in places {
            let found = fs::canonicalize(&parent)
                .and_then(|parent| Ok((fs::metadata(&parent)?.dev(), parent)));
            let (parent_device, parent) = match found {
                Ok(found) => found,
                Err(source) => {
                    first_problem.get_or_insert((parent, source));
                    continue;
                }
            };
            if parent.starts_with(root) {
                let source = io::Error::other("it is inside the watched directory");
                first_problem.get_or_insert((parent, source));
            } else if device.is_none_or(|device| device == parent_device) {
                match Self::create_in(&parent) {
                    Ok(cookies) => return Ok(cookies),
                    Err(source) => {
                        first_problem.get_or_insert((parent, source));
                    }
                }
            } else {
                elsewhere.get_or_insert(parent);
            }
        }
        if let Some(path) = temporary_dir_on_volume_of(root) {
            let cookies = Self { path, not_removed: Vec::new() };
            if !cookies.path.starts_with(root) {
                return Ok(cookies);
            }
        }
        if let Some(parent) = elsewhere {
            match Self::create_in(&parent) {
                Ok(cookies) => return Ok(cookies),
                Err(source) => {
                    first_problem.get_or_insert((parent, source));
                }
            }
        }
        let (temporary_directory, source) = first_problem
            .expect("there was a problem with each place, and at least one place");
        Err(OpenError::CookieDirectory { temporary_directory, source })
    }

    fn create_in(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                parent.join(format!("watchgoose-cookies-{}-{number}", process::id()));
            match Self::make(&path) {
                Ok(()) => return Ok(Self { path, not_removed: Vec::new() }),
                // <llm-prose>
                // An earlier process with the same PID may have left this directory
                // behind.
                // </llm-prose>
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn make(path: &Path) -> io::Result<()> {
        fs::DirBuilder::new().mode(0o700).create(path)
    }

    fn cant_use(&self, source: io::Error) -> OpenError {
        let parent = self.path.parent().expect("the directory is in another one");
        OpenError::CookieDirectory { temporary_directory: parent.to_owned(), source }
    }

    // <llm-prose>
    // A temporary file cleaner may have removed the cookie directory. Creating it again
    // works, because the stream watches the path.
    // </llm-prose>
    fn create_cookie(&self, cookie: Cookie) -> io::Result<()> {
        let path = self.cookie_path(cookie);
        let created = match File::create_new(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Self::make(&self.path)?;
                File::create_new(&path)
            }
            created => created,
        };
        created.map(drop)
    }

    fn remove_cookie(&mut self, cookie: Cookie) {
        match fs::remove_file(self.cookie_path(cookie)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                self.not_removed.push(cookie);
            }
            Ok(()) | Err(_) => {}
        }
    }

    fn cookie_path(&self, cookie: Cookie) -> PathBuf {
        self.path.join(format!("{COOKIE_PREFIX}{}", cookie.0))
    }
}

impl Drop for CookieDir {
    fn drop(&mut self) {
        // <llm-prose>
        // Another process may have created files at this path if our cookie directory was
        // removed or renamed, so we can't use `remove_dir_all`.
        // </llm-prose>
        for cookie in &self.not_removed {
            let _ = fs::remove_file(self.cookie_path(*cookie));
        }
        let _ = fs::remove_dir(&self.path);
    }
}

// <llm-prose>
/// Unlike `env::temp_dir`, this ignores `TMPDIR`, which can be inside the root.
// </llm-prose>
fn user_temporary_dir() -> Option<PathBuf> {
    let mut path = vec![0; 1024];
    // <llm-prose>
    // SAFETY: `path` is valid for writes of `path.len()` bytes.
    // </llm-prose>
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            path.as_mut_ptr().cast(),
            path.len(),
        )
    };
    // <llm-prose>
    // `len` includes the terminating NUL. It is 0 if the call failed, and more than
    // `path.len()` if the string didn't fit.
    // </llm-prose>
    path.truncate(len.checked_sub(1).filter(|_| len <= path.len())?);
    Some(PathBuf::from(OsString::from_vec(path)))
}

// <llm-prose>
/// Creates a new private temporary directory on `path`'s volume, with symlinks resolved
/// so the stream's callback can compare it against paths from FSEvents.
// </llm-prose>
fn temporary_dir_on_volume_of(path: &Path) -> Option<PathBuf> {
    let made = NSFileManager::defaultManager()
        .URLForDirectory_inDomain_appropriateForURL_create_error(
            NSSearchPathDirectory::ItemReplacementDirectory,
            NSSearchPathDomainMask::UserDomainMask,
            Some(&*NSURL::from_file_path(path)?),
            true,
        );
    fs::canonicalize(made.ok()?.to_file_path()?).ok()
}

struct Context {
    root: PathBuf,
    cookies: PathBuf,
    sender: mpsc::SyncSender<Vec<StreamEvent>>,
    overflowed: Arc<AtomicBool>,
    waker: Waker,
}

impl Context {
    fn interpret(&self, path: &Path, event_flags: u32) -> Option<StreamEvent> {
        if event_flags & kFSEventStreamEventFlagHistoryDone != 0 {
            return None;
        }
        let dropped = event_flags & DROPPED != 0;
        if !dropped && let Ok(below) = path.strip_prefix(&self.cookies) {
            let digits = below.to_str()?.strip_prefix(COOKIE_PREFIX)?;
            let number = digits.parse().ok()?;
            return Some(StreamEvent::Cookie(Cookie(number)));
        }
        // <llm-prose>
        // A `MOUNT_CHANGED` event for a directory above the root can't fall through to
        // `MustScan`, because a crawl can't detect a file system replaced by one that
        // looks the same.
        // </llm-prose>
        if !dropped && event_flags & MOUNT_CHANGED != 0 && self.root.starts_with(path) {
            return Some(StreamEvent::MountChanged(RelPath::root()));
        }
        if event_flags & DROPPED_ANYWHERE != 0 {
            return Some(StreamEvent::MustScan(RelPath::root()));
        }
        // <llm-prose>
        // For a path outside the tree, we can't tell what changed inside it. This also
        // handles dropped events in the cookie directory: the sync's cookie may be among
        // them, and `MustScan` for the root makes the sync stop waiting.
        // </llm-prose>
        let below = path.strip_prefix(&self.root).ok();
        let Some(Ok(path)) =
            below.map(|below| RelPath::new(below.as_os_str().as_bytes()))
        else {
            return Some(StreamEvent::MustScan(RelPath::root()));
        };
        Some(if dropped {
            StreamEvent::MustScan(path)
        } else if event_flags & MOUNT_CHANGED != 0 {
            StreamEvent::MountChanged(path)
        } else if event_flags & NAME_CHANGED != 0 {
            StreamEvent::NameChanged(path)
        } else {
            StreamEvent::Changed(path)
        })
    }
}

// <llm-prose>
/// `Drop` frees `context` only after the last callback returns.
// </llm-prose>
#[derive(Debug)]
struct RawStream {
    stream: FSEventStreamRef,
    queue: DispatchRetained<DispatchQueue>,
    context: *mut Context,
    started: bool,
}

impl RawStream {
    fn start(watched: [&Path; 2], context: Context) -> Result<Self, OpenError> {
        let didnt_start = OpenError::Events { source: errno(RawErrno::IO) };
        let paths = watched
            .iter()
            .map(|path| match path.to_str() {
                Some(utf8) => Ok(CFString::from_str(utf8)),
                None => Err(OpenError::NotUtf8 { path: path.to_path_buf() }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        // <llm-prose>
        // `FSEventStreamCreate` closes descriptor 0 if a path is 1,024 bytes or longer in
        // macOS's decomposed file system representation, which can be much longer than
        // the input path.
        // </llm-prose>
        const MOST_BYTES: usize = 1_024;
        if !paths.iter().all(|path| fits(path, MOST_BYTES)) {
            return Err(OpenError::Events { source: errno(RawErrno::NAMETOOLONG) });
        }
        let paths = CFArray::from_retained_objects(&paths);
        Self::check_descriptors(watched)?;
        let context = Box::into_raw(Box::new(context));
        let mut stream_context = FSEventStreamContext {
            version: 0,
            info: context.cast(),
            retain: None,
            release: None,
            copyDescription: None,
        };
        // <llm-prose>
        // With a latency above 0, FSEvents can coalesce two changes to a file into one
        // event arriving after a cookie created between them, so a sync misses the first
        // change. At 100 milliseconds, this happened in 100 of 100 rounds.
        // </llm-prose>
        const LATENCY: f64 = 0.0;
        // <llm-prose>
        // SAFETY: The arguments satisfy `FSEventStreamCreate`'s requirements:
        //
        // - `receive_events` matches the callback signature and reads `paths` as C
        //   strings, which FSEvents passes when `kFSEventStreamCreateFlagUseCFTypes`
        //   isn't set.
        // - FSEvents copies `stream_context` before returning, so passing a local
        //   variable is valid.
        // - `stream_context.info` points to our `Context`, which stays alive for as long
        //   as the stream can invoke `receive_events`.
        // - `paths` is a `CFArray` of `CFString`s.
        // </llm-prose>
        let stream = unsafe {
            FSEventStreamCreate(
                None,
                Some(receive_events),
                &raw mut stream_context,
                paths.as_opaque(),
                kFSEventStreamEventIdSinceNow,
                LATENCY,
                kFSEventStreamCreateFlagNoDefer
                    | kFSEventStreamCreateFlagWatchRoot
                    | kFSEventStreamCreateFlagFileEvents,
            )
        };
        if stream.is_null() {
            // <llm-prose>
            // SAFETY: `context` came from `Box::into_raw` and hasn't been freed. Creating
            // the stream failed, so nothing else uses it.
            // </llm-prose>
            drop(unsafe { Box::from_raw(context) });
            return Err(didnt_start);
        }
        // <llm-prose>
        // `None` creates a _serial_ queue that runs one closure at a time in order, which
        // `RawStream::drop` and `Received::note_overflow` rely on.
        // </llm-prose>
        let queue = DispatchQueue::new("watchgoose.fsevents", None);
        let mut raw = Self { stream, queue, context, started: false };
        // <llm-prose>
        // SAFETY: `stream` is non-null and therefore valid, and `raw.queue` stays alive
        // until `raw` is dropped (after the stream is invalidated). Scheduling the stream
        // on the queue first satisfies `FSEventStreamStart`'s requirement.
        // </llm-prose>
        raw.started = unsafe {
            FSEventStreamSetDispatchQueue(stream, Some(&raw.queue));
            FSEventStreamStart(stream)
        };
        if raw.started { Ok(raw) } else { Err(didnt_start) }
    }

    // <llm-prose>
    /// `FSEventStreamCreate` can close descriptor 0 if it runs out of descriptors (see
    /// `fsevents-closes-stdin` in `docs/platform-defects.md`), so we test that enough are
    /// free first. Another thread can still take them in between.
    ///
    /// The estimate is generous: we saw 9 open files for a 5-component path.
    // </llm-prose>
    fn check_descriptors(watched: [&Path; 2]) -> Result<(), OpenError> {
        const SPARE: usize = 8;
        let above = watched.map(|path| path.ancestors().count());
        let needed = 2 * (above[0] + above[1]) + SPARE;
        let files: io::Result<Vec<File>> =
            iter::repeat_with(|| File::open("/")).take(needed).collect();
        files.map(drop).map_err(|error| OpenError::Events { source: io_errno(error) })
    }
}

fn fits(path: &CFString, most_bytes: usize) -> bool {
    let mut buffer = vec![0; most_bytes];
    let size = most_bytes.try_into().expect("the size fits");
    // <llm-prose>
    // SAFETY: `buffer` is valid for writes of `size` bytes.
    // </llm-prose>
    unsafe { path.file_system_representation(buffer.as_mut_ptr(), size) }
}

// <llm-prose>
// SAFETY: Nothing in a `RawStream` is tied to the thread that created it.
//
// - FSEvents streams can be used from any thread, and this one is scheduled on a
//   dispatch queue rather than a thread's run loop.
// - The `Context` is `Send`, as the compiler checks below, so another thread can free
//   it. Until `drop` does that, only the callback uses it.
// </llm-prose>
unsafe impl Send for RawStream {}

const _: () = {
    const fn is_send<T: Send>() {}
    is_send::<Context>();
};

impl Drop for RawStream {
    fn drop(&mut self) {
        // <llm-prose>
        // SAFETY: The stream is valid until we release it below.
        //
        // - `FSEventStreamStop` needs a started stream, so we check `started`.
        // - `FSEventStreamInvalidate` needs a stream that is scheduled on a queue.
        //   `RawStream::start` schedules it right after it creates the `RawStream`.
        // </llm-prose>
        unsafe {
            if self.started {
                FSEventStreamStop(self.stream);
            }
            FSEventStreamInvalidate(self.stream);
        }
        // <llm-prose>
        // Running or queued callbacks still borrow `self.context`. The invalidated stream
        // queues no new ones, and the queue is serial, so once this empty closure
        // finishes, every callback has returned.
        // </llm-prose>
        self.queue.exec_sync(|| {});
        // <llm-prose>
        // SAFETY: The stream is invalidated, and no callback is running or can start, so
        // nothing else uses the stream or the `Context`. `drop` runs only once, so each
        // is released once. `context` came from `Box::into_raw`.
        // </llm-prose>
        unsafe {
            FSEventStreamRelease(self.stream);
            drop(Box::from_raw(self.context));
        }
    }
}

// <llm-prose>
/// # Safety
///
/// - `info` must point to a live `Context`.
/// - `paths` must point to an array of `count` pointers to NUL-terminated strings.
/// - `flags` must point to an array of `count` values.
///
/// The arrays and the strings must stay valid and unchanged until the function returns.
// </llm-prose>
unsafe extern "C-unwind" fn receive_events(
    _stream: ConstFSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: NonNull<c_void>,
    flags: NonNull<FSEventStreamEventFlags>,
    _ids: NonNull<FSEventStreamEventId>,
) {
    // <llm-prose>
    // SAFETY: The caller guarantees that `info` points to a live `Context`. FSEvents
    // passes the pointer that the stream was created with, and `RawStream` frees the
    // `Context` only after the last callback. While callbacks can run, only shared
    // references to it are created.
    // </llm-prose>
    let context = unsafe { &*info.cast::<Context>() };
    let paths = paths.cast::<*const c_char>();
    let events = (0..count)
        .filter_map(|index| {
            // <llm-prose>
            // SAFETY: The caller guarantees that `paths` and `flags` are arrays of
            // `count` entries, and `index` is below `count`. So each `add` stays in
            // bounds, and each `read` is of an aligned and initialized entry. The
            // caller also guarantees that the string is NUL-terminated and stays
            // unchanged while `path` borrows it.
            // </llm-prose>
            let (path, flags) = unsafe {
                (CStr::from_ptr(paths.add(index).read()), flags.add(index).read())
            };
            context.interpret(Path::new(OsStr::from_bytes(path.to_bytes())), flags)
        })
        .collect::<Vec<_>>();
    // <llm-prose>
    // Cookie events don't wake the root's task, because the sync that creates and removes
    // them reads the channel itself.
    // </llm-prose>
    let wakes = events.iter().any(|event| match event {
        StreamEvent::NameChanged(_)
        | StreamEvent::MountChanged(_)
        | StreamEvent::Changed(_)
        | StreamEvent::MustScan(_) => true,
        StreamEvent::Cookie(_) => false,
    });
    let wakes = match context.sender.try_send(events) {
        Ok(()) => wakes,
        Err(mpsc::TrySendError::Full(_)) => {
            context.overflowed.store(true, Ordering::Release);
            true
        }
        Err(mpsc::TrySendError::Disconnected(_)) => false,
    };
    if wakes {
        context.waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_services::kFSEventStreamEventFlagItemModified;
    use std::sync::mpsc::SyncSender;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().canonicalize().expect("the directory exists");
        (dir, path)
    }

    #[test]
    fn cookies_are_never_inside_the_root() {
        let (_dir, root) = root();
        let inside = root.join("tmp");
        fs::create_dir(&inside).expect("directory created");
        let cookies =
            CookieDir::create(&root, [inside.clone()]).expect("there is a place");
        assert!(!cookies.path.starts_with(&root), "{:?}", cookies.path);
        let device = |path: &Path| fs::metadata(path).expect("it's there").dev();
        assert_eq!(device(&cookies.path), device(&root));
        assert_eq!(fs::read_dir(&inside).expect("it's there").count(), 0);
    }

    #[test]
    fn only_our_own_files_are_removed() {
        let (_dir, parent) = root();
        let mut cookies = CookieDir::create_in(&parent).expect("directory created");
        let path = cookies.path.clone();
        cookies.create_cookie(Cookie(1)).expect("cookie created");
        cookies.remove_cookie(Cookie(1));
        drop(cookies);
        assert!(!path.exists());

        let cookies = CookieDir::create_in(&parent).expect("directory created");
        let path = cookies.path.clone();
        fs::rename(&path, parent.join("moved")).expect("directory renamed");
        fs::create_dir_all(path.join("theirs")).expect("directory created");
        fs::write(path.join("theirs/file"), "").expect("file written");
        drop(cookies);
        assert!(path.join("theirs/file").exists());
    }

    #[test]
    fn each_event_has_its_meaning() {
        let (sender, received) = received();
        let (waker, _receiver) = Waker::new().expect("pipe created");
        let context = Context {
            root: "/root".into(),
            cookies: "/cookies".into(),
            sender,
            overflowed: received.overflowed.clone(),
            waker,
        };
        let cookie = format!("/cookies/{COOKIE_PREFIX}7");
        let dir = || RelPath::new(b"dir").expect("path is valid");
        let [scan_root, scan_dir] = [RelPath::root(), dir()].map(StreamEvent::MustScan);
        let [mount_at_root, mount_at_dir] =
            [RelPath::root(), dir()].map(StreamEvent::MountChanged);
        let name_changed = StreamEvent::NameChanged(dir());

        const CREATED: u32 = kFSEventStreamEventFlagItemCreated;
        const MODIFIED: u32 = kFSEventStreamEventFlagItemModified;
        const MUST_SCAN: u32 = kFSEventStreamEventFlagMustScanSubDirs;
        const USER_DROPPED: u32 = MUST_SCAN | kFSEventStreamEventFlagUserDropped;
        const KERNEL_DROPPED: u32 = MUST_SCAN | kFSEventStreamEventFlagKernelDropped;
        const MOUNT: u32 = kFSEventStreamEventFlagMount;
        const UNMOUNT: u32 = kFSEventStreamEventFlagUnmount;
        for (path, flags, expected) in [
            ("/root", kFSEventStreamEventFlagHistoryDone, None),
            (&*cookie, CREATED, Some(StreamEvent::Cookie(Cookie(7)))),
            ("/cookies/other", CREATED, None),
            ("/cookies", MUST_SCAN, Some(scan_root.clone())),
            (&*cookie, USER_DROPPED, Some(scan_root.clone())),
            ("/", MOUNT, Some(mount_at_root.clone())),
            ("/", UNMOUNT, Some(mount_at_root.clone())),
            ("/root", kFSEventStreamEventFlagRootChanged, Some(mount_at_root)),
            ("/root/dir", MOUNT, Some(mount_at_dir.clone())),
            ("/root/dir", UNMOUNT | CREATED, Some(mount_at_dir)),
            ("/root/dir", MUST_SCAN | MOUNT, Some(scan_dir.clone())),
            ("/root/dir", MUST_SCAN, Some(scan_dir)),
            ("/root/dir", USER_DROPPED, Some(scan_root.clone())),
            ("/root/dir", KERNEL_DROPPED, Some(scan_root.clone())),
            (
                "/root/dir",
                kFSEventStreamEventFlagEventIdsWrapped,
                Some(scan_root.clone()),
            ),
            ("/other", MODIFIED, Some(scan_root.clone())),
            ("/rooted", MODIFIED, Some(scan_root)),
            ("/root/dir", CREATED, Some(name_changed.clone())),
            ("/root/dir", kFSEventStreamEventFlagItemRemoved, Some(name_changed.clone())),
            ("/root/dir", kFSEventStreamEventFlagItemRenamed, Some(name_changed.clone())),
            ("/root/dir", kFSEventStreamEventFlagItemCloned, Some(name_changed)),
            ("/root/dir", MODIFIED, Some(StreamEvent::Changed(dir()))),
            ("/root", MODIFIED, Some(StreamEvent::Changed(RelPath::root()))),
        ] {
            let found = context.interpret(Path::new(path), flags);
            assert_eq!(found, expected, "{path} {flags:#x}");
        }
    }

    fn received() -> (SyncSender<Vec<StreamEvent>>, Received) {
        let (sender, batches) = mpsc::sync_channel(WAITING_BATCHES);
        (sender, Received { batches, overflowed: Arc::default() })
    }

    #[test]
    fn a_busy_stream_doesnt_keep_the_reader_forever() {
        let (sender, received) = received();
        let batch = || vec![StreamEvent::Changed(RelPath::root())];
        std::thread::scope(|scope| {
            // <llm-prose>
            // This thread won't exit until `received` is dropped, so `drop(received)`
            // must stay inside the scope.
            // </llm-prose>
            scope.spawn(move || while sender.send(batch()).is_ok() {});
            let mut events = Vec::new();
            received.take_all(&mut events);
            assert!(events.len() <= WAITING_BATCHES, "{} events", events.len());
            drop(received);
        });
    }
}
