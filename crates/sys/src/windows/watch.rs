// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Windows system calls behind `watchy_core::windows`.
//!
//! Each request has no event object and no completion routine, so the thread changing a
//! file queues the packet on the port inside its own system call. The barrier relies on
//! this, and nothing ever waits on the port.
// </llm-prose>

use super::{errno, errno_of, journal::Journal, now, nt, stat, stat_handle};
use crate::{
    requests::{self, Batch, Budget, Late, Reclaim, Record, Watch, real},
    root::{EventReach, OpenError},
};
use std::{
    fmt,
    os::windows::{
        ffi::OsStrExt,
        io::{AsHandle, BorrowedHandle},
    },
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use watchy_core::{
    errno::{Errno, ErrnoKind},
    path::RelPath,
    platform::FileSystem,
    stat::{Stat, Timestamp},
    windows::{
        Action, JournalBatch, JournalId, JournalState, OpenedRoot, Packet, Usn,
        WindowsEntry, WindowsEvent, WindowsSys,
    },
    wtf8,
};
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_HANDLE,
    Storage::FileSystem::{
        FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
        FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_READ_ATTRIBUTES,
    },
    System::WindowsProgramming::QueryInterruptTimePrecise,
};

#[derive(Clone, Debug)]
pub struct RequestMemory(Reclaim<real::Windows>);

// <llm-prose>
/// Memory Windows may still write to belongs to the process, so every `RequestMemory`
/// shares this budget.
// </llm-prose>
static LOST: OnceLock<Budget> = OnceLock::new();

pub fn lost_request_blocks() -> usize {
    LOST.get().map_or(0, Budget::count)
}

// <llm-prose>
/// Requests from closed directories whose packets haven't arrived yet.
///
/// Call `poll` periodically while any remain. Dropping this leaks their memory.
// </llm-prose>
pub struct LatePackets(Late<real::Windows>);

impl LatePackets {
    // <llm-prose>
    /// Polls for late packets and returns how many requests are still waiting.
    // </llm-prose>
    pub fn poll(&mut self) -> usize {
        self.0.poll()
    }

    // <llm-prose>
    /// Returns whether the last `poll` found this can be dropped without leaking memory.
    // </llm-prose>
    pub fn is_done(&self) -> bool {
        self.0.is_done()
    }
}

impl fmt::Debug for LatePackets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LatePackets").finish_non_exhaustive()
    }
}

// <llm-prose>
/// Creates a `RequestMemory` and the `LatePackets` for requests of roots closed before
/// their packets arrive.
///
/// `on_late` is called on whichever thread closes or drops a root's watch
/// (`Watch::drop`), if the packet hasn't arrived by then.
// </llm-prose>
pub fn request_memory<F: Fn() + Send + Sync + 'static>(
    on_late: F,
) -> (RequestMemory, LatePackets) {
    let budget = LOST.get_or_init(Budget::default).clone();
    let (reclaim, late) = requests::reclaimer(budget, Arc::new(on_late));
    (RequestMemory(reclaim), LatePackets(late))
}

#[derive(Debug)]
pub struct NativeWindows {
    root_path: Vec<u16>,
    reach: EventReach,
    memory: RequestMemory,
    open: Option<OpenHandles>,
}

impl NativeWindows {
    // <llm-prose>
    /// Creates a `NativeWindows` for `root` without keeping a handle open.
    ///
    /// `root` must be an absolute path with a drive letter, as `std::fs::canonicalize`
    /// returns. Fails on remote file systems or ones without file IDs.
    // </llm-prose>
    pub fn new(
        root: &Path,
        reach: EventReach,
        memory: &RequestMemory,
    ) -> Result<Self, OpenError> {
        let not_local = || OpenError::NotOnLocalDrive { path: root.to_owned() };
        let root_path = nt_path(root).ok_or_else(not_local)?;
        // <llm-prose>
        // A mapped network file system has a drive letter too. Rejecting it here reports
        // the error when starting the watch instead of on every sync.
        // </llm-prose>
        let events = |status| OpenError::Events { source: errno(status) };
        let directory =
            nt::open_path(&root_path, FILE_READ_ATTRIBUTES, 0).map_err(events)?;
        if nt::is_remote(directory.as_handle()).map_err(events)? {
            return Err(not_local());
        }
        // <llm-prose>
        // FAT32 and exFAT refuse both stat queries. Any other error can go away, so we
        // leave it for syncs to report.
        // </llm-prose>
        if let Err(status) = nt::RawStat::of(directory.as_handle())
            && nt::is_refusal(status)
        {
            let name = nt::file_system_name(directory.as_handle());
            let file_system =
                name.ok().flatten().unwrap_or_else(|| "with an unknown name".to_owned());
            return Err(OpenError::NoFileIds { path: root.to_owned(), file_system });
        }
        Ok(Self { root_path, reach, memory: memory.clone(), open: None })
    }

    fn handles(&mut self) -> Result<&mut OpenHandles, Errno> {
        self.open.as_mut().ok_or(NO_HANDLE)
    }
}

#[derive(Debug)]
struct OpenHandles {
    watch: Watch<real::Windows>,
    journal: Option<Journal>,
    file_system: FileSystem,
}

impl OpenHandles {
    fn directory(&self) -> BorrowedHandle<'_> {
        self.watch.directory().as_handle()
    }
}

const NO_HANDLE: Errno = Errno::new(ErrnoKind::Other, ERROR_INVALID_HANDLE as i32);

impl WindowsSys for NativeWindows {
    fn now(&mut self) -> Timestamp {
        now()
    }

    fn uptime(&mut self) -> Duration {
        let mut steps = 0u64;
        // <llm-prose>
        // `QueryInterruptTimePrecise` returns time since boot in 100-nanosecond units,
        // including time spent asleep.
        //
        // SAFETY: `steps` is valid for writes, and `QueryInterruptTimePrecise` only
        // writes to it.
        // </llm-prose>
        unsafe { QueryInterruptTimePrecise(&raw mut steps) };
        Duration::from_nanos(steps.saturating_mul(100))
    }

    fn stat_root_path(&mut self) -> Result<Stat, Errno> {
        let root =
            nt::open_path(&self.root_path, FILE_READ_ATTRIBUTES, 0).map_err(errno)?;
        stat_handle(root.as_handle())
    }

    fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
        assert!(self.open.is_none(), "the caller closes the old handles first");
        let watch = Watch::open(
            &real::Windows { reach: self.reach },
            &self.root_path,
            &self.memory.0,
        )
        .map_err(|error| errno_of(&error))?;
        let directory = watch.directory().as_handle();
        let id = stat_handle(directory)?.id;
        let file_system = nt::file_system(directory)
            .unwrap_or_else(|status| FileSystem::Unknown(errno(status)));
        self.open = Some(OpenHandles { watch, journal: None, file_system });
        Ok(OpenedRoot { id, file_system })
    }

    fn close_handles(&mut self) {
        self.open = None;
    }

    fn start_request(&mut self) -> Result<(), Errno> {
        self.handles()?.watch.start().map_err(|error| errno_of(&error))
    }

    fn take_packet(&mut self) -> Option<Packet> {
        match self.open.as_mut()?.watch.take() {
            Batch::Nothing => None,
            Batch::Overflow => Some(Packet::Lost),
            Batch::Failed(error) => Some(Packet::Failed(errno_of(&error))),
            Batch::Records(records) => {
                let events: Option<Vec<WindowsEvent>> =
                    records.iter().map(event_of).collect();
                Some(events.map_or(Packet::Lost, Packet::Events))
            }
        }
    }

    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
        stat(self.handles()?.directory(), path)
    }

    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
        let open = self.handles()?;
        super::list(open.directory(), path, open.file_system)
    }

    fn journal_state(&mut self) -> Result<JournalState, Errno> {
        let OpenHandles { watch, journal, .. } = self.handles()?;
        let journal = match journal {
            Some(journal) => journal,
            None => {
                let directory = watch.directory().as_handle();
                journal.insert(Journal::open(directory).map_err(errno)?)
            }
        };
        journal.state().map_err(|error| errno_of(&error))
    }

    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno> {
        let handle = self.handles()?.journal.as_mut().ok_or(NO_HANDLE)?;
        handle.read(journal, from).map_err(|error| errno_of(&error))
    }
}

fn event_of(record: &Record) -> Option<WindowsEvent> {
    Some(WindowsEvent { action: action_of(record.action)?, path: path_of(&record.name)? })
}

fn action_of(action: u32) -> Option<Action> {
    match action {
        FILE_ACTION_ADDED => Some(Action::Added),
        FILE_ACTION_REMOVED => Some(Action::Removed),
        FILE_ACTION_MODIFIED => Some(Action::Modified),
        FILE_ACTION_RENAMED_OLD_NAME => Some(Action::RenamedOld),
        FILE_ACTION_RENAMED_NEW_NAME => Some(Action::RenamedNew),
        _ => None,
    }
}

fn path_of(name: &[u16]) -> Option<RelPath> {
    let mut bytes = wtf8::from_wide(name);
    for byte in &mut bytes {
        if *byte == b'\\' {
            *byte = b'/';
        }
    }
    RelPath::new(&bytes).ok()
}

fn nt_path(path: &Path) -> Option<Vec<u16>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    let rest = wide.strip_prefix(&verbatim[..]).unwrap_or(&wide);
    let [letter, colon, separator, ..] = rest else { return None };
    let is_drive = u8::try_from(*letter).is_ok_and(|letter| letter.is_ascii_alphabetic())
        && *colon == u16::from(b':')
        && *separator == u16::from(b'\\');
    is_drive.then(|| r"\??\".encode_utf16().chain(rest.iter().copied()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};
    use std::{
        collections::BTreeSet,
        fs::{self, OpenOptions},
        io::{self, Write},
        path::PathBuf,
        process,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc::{self, RecvTimeoutError},
        },
        thread,
        time::Instant,
    };
    use tempfile::TempDir;
    use watchy_core::{
        platform::{Barrier, LossReason, Platform, Scope},
        stat::FileKind,
        windows::Windows,
    };
    use watchy_sim::{
        fs::{CaseRule, Op},
        path::SimPath,
        windows::SimWindows,
        world::{SharedWorld, System, World},
    };

    mod deletions;
    mod journal;
    mod names;
    mod renames;
    mod short_names;
    mod support;

    struct LateAtTheEnd(LatePackets);

    impl Drop for LateAtTheEnd {
        fn drop(&mut self) {
            if !thread::panicking() {
                wait_for_late_packets(&mut self.0);
            }
        }
    }

    fn temp_root() -> (TempDir, PathBuf) {
        let dir = TempDir::new().expect("a temporary directory can be made");
        let root = dir.path().canonicalize().expect("the directory is there");
        (dir, root)
    }

    // <llm-prose>
    // With `let (mut sys, _late) = native(..)`, `_late` drops before `sys`. At that point
    // nothing is waiting yet, so if the packet arrives only after `sys` is closed, its
    // block is leaked. Such a test has to call `sys.close_handles()` at its end, as the
    // callers do. In a struct, the watch's field has to come first (see `Watched`).
    // </llm-prose>
    fn native(root: &Path) -> (NativeWindows, LateAtTheEnd) {
        let (memory, late) = request_memory(|| {});
        let sys = NativeWindows::new(root, EventReach::Tree, &memory)
            .expect("the root is on a local drive");
        (sys, LateAtTheEnd(late))
    }

    // --- The platform on real files ---

    struct Watched {
        // <llm-prose>
        // The watch must drop before `_late` waits for its packet, and both before `dir`
        // deletes the files.
        // </llm-prose>
        platform: Windows<NativeWindows>,
        _late: LateAtTheEnd,
        dir: TempDir,
    }

    impl Watched {
        fn new() -> Self {
            let (dir, top) = temp_root();
            fs::create_dir(top.join("root")).expect("the root is made");
            let (sys, late) = native(&top.join("root"));
            let mut platform = Windows::new(sys);
            platform.open_root().expect("the root opens");
            Self { platform, _late: late, dir }
        }

        fn top(&self) -> PathBuf {
            self.dir.path().canonicalize().expect("the directory is there")
        }

        fn root(&self) -> PathBuf {
            self.top().join("root")
        }

        fn barrier(&mut self) -> (Barrier, BTreeSet<String>) {
            let mut hints = Vec::new();
            let barrier = self.platform.barrier(&mut hints);
            let named = hints
                .into_iter()
                .filter(|hint| hint.scope == Scope::Subtree)
                .map(|hint| hint.path.to_string())
                .collect();
            (barrier, named)
        }
    }

    #[test]
    fn a_change_is_in_the_next_barrier() {
        let mut watched = Watched::new();
        assert_eq!(watched.barrier(), (Ok(()), BTreeSet::new()));
        fs::write(watched.root().join("a"), "").expect("the file is written");
        fs::create_dir(watched.root().join("d")).expect("the directory is made");
        fs::write(watched.root().join("d/b"), "").expect("the file is written");
        let named = ["a", "d", "d/b"].map(str::to_owned).into();
        assert_eq!(watched.barrier(), (Ok(()), named));
        assert_eq!(watched.barrier(), (Ok(()), BTreeSet::new()));
    }

    #[test]
    fn nothing_is_recorded_before_the_first_request() {
        let (_dir, root) = temp_root();
        let (mut sys, _late) = native(&root);
        sys.open_handles().expect("the root opens");
        fs::write(root.join("early"), "").expect("the file is written");
        assert_eq!(sys.start_request(), Ok(()));
        assert_eq!(sys.take_packet(), None);
        fs::write(root.join("late"), "").expect("the file is written");
        let Some(Packet::Events(events)) = sys.take_packet() else {
            panic!("the request has completed")
        };
        let late = RelPath::new(b"late").expect("the path is valid");
        assert_eq!(events[0], WindowsEvent { action: Action::Added, path: late });
        sys.close_handles();
    }

    // <llm-prose>
    // The 1 MiB event buffer holds about 10,000 events on ReFS and 20,000 on NTFS.
    // </llm-prose>
    #[test]
    fn a_full_buffer_fails_one_barrier() {
        let mut watched = Watched::new();
        for index in 0..25_000 {
            let name = format!("a file with a longer name {index}");
            fs::write(watched.root().join(name), "").expect("the file is written");
        }
        assert_eq!(watched.barrier().0, Err(LossReason::EventsDropped));
        fs::write(watched.root().join("after"), "").expect("the file is written");
        assert_eq!(watched.barrier(), (Ok(()), ["after".to_owned()].into()));
    }

    // <llm-prose>
    // An open handle follows its directory even after the root is moved away.
    // </llm-prose>
    #[test]
    fn another_directory_at_the_roots_path_is_watched_from_the_next_sync() {
        let mut watched = Watched::new();
        let moved = watched.top().join("moved");
        fs::rename(watched.root(), &moved).expect("the root is moved");
        fs::create_dir(watched.root()).expect("a new root is made");
        fs::write(moved.join("old"), "").expect("the file is written");
        fs::write(watched.root().join("new"), "").expect("the file is written");
        assert_eq!(watched.barrier(), (Ok(()), ["old".to_owned()].into()));

        let mut root = watched.platform.open_root().expect("the new root opens");
        let new = RelPath::new(b"new").expect("the path is valid");
        let looked = watched.platform.stat(&mut root, &new);
        assert_eq!(looked.map(|looked| looked.stat.kind), Ok(FileKind::File));
        fs::write(watched.root().join("newer"), "").expect("the file is written");
        assert_eq!(watched.barrier(), (Ok(()), ["newer".to_owned()].into()));
    }

    #[test]
    fn a_deleted_root_ends_the_watch() {
        let mut watched = Watched::new();
        fs::remove_dir(watched.root()).expect("the root is removed");
        let (barrier, _) = watched.barrier();
        let Err(LossReason::SystemCall(_)) = barrier else {
            panic!("the watch is dead: {barrier:?}")
        };
        let gone = watched.platform.open_root().map(|_| ()).map_err(Errno::kind);
        assert_eq!(gone, Err(ErrnoKind::Gone));

        fs::create_dir(watched.root()).expect("a new root is made");
        watched.platform.open_root().expect("the new root opens");
        fs::write(watched.root().join("a"), "").expect("the file is written");
        assert_eq!(watched.barrier(), (Ok(()), ["a".to_owned()].into()));
    }

    struct Progress {
        created: Vec<AtomicUsize>,
        writers: Vec<AtomicUsize>,
        barriers: AtomicUsize,
        overflows: AtomicUsize,
        checker: AtomicUsize,
    }

    impl Progress {
        fn new(threads: usize) -> Self {
            let zeros = || (0..threads).map(|_| AtomicUsize::new(0)).collect();
            Self {
                created: zeros(),
                writers: zeros(),
                barriers: AtomicUsize::new(0),
                overflows: AtomicUsize::new(0),
                checker: AtomicUsize::new(0),
            }
        }

        fn describe(&self) -> String {
            let load = |value: &AtomicUsize| value.load(Ordering::SeqCst);
            let writers: Vec<String> = self
                .created
                .iter()
                .zip(&self.writers)
                .map(|(created, state)| {
                    let state = match load(state) {
                        0 => "is creating a file",
                        1 => "has ended",
                        _ => "has panicked",
                    };
                    format!("{} files and {state}", load(created))
                })
                .collect();
            let checker = match load(&self.checker) {
                0 => "in a barrier",
                _ => "comparing",
            };
            format!(
                "writers: [{}]; {} barriers, {} with lost events; the checker is {checker}",
                writers.join(", "),
                load(&self.barriers),
                load(&self.overflows),
            )
        }
    }

    struct WriterEnd<'a>(&'a AtomicUsize);

    impl Drop for WriterEnd<'_> {
        fn drop(&mut self) {
            self.0.store(if thread::panicking() { 2 } else { 1 }, Ordering::SeqCst);
        }
    }

    // <llm-prose>
    // The watchdog exits the process after `WATCHY_STRESS_LIMIT_SECS` (600 by default),
    // because a thread blocked in a system call can't be stopped any other way.
    // </llm-prose>
    #[test]
    fn a_barrier_has_every_change_that_returned_before_it() {
        const THREADS: usize = 4;
        let number = |name: &str, default: u64| match std::env::var(name) {
            Ok(value) => value.parse::<u64>().expect("the variable is a number"),
            Err(_) => default,
        };
        let files = 2_000 * number("WATCHY_TEST_SCALE", 1) as usize;
        let limit = Duration::from_secs(number("WATCHY_STRESS_LIMIT_SECS", 600));
        let mut watched = Watched::new();
        let root = watched.root();
        let progress = Progress::new(THREADS);
        let mut named = BTreeSet::new();
        let mut checked = [0; THREADS];
        let mut verified = 0_usize;
        thread::scope(|scope| {
            let (ended, has_ended) = mpsc::channel::<()>();
            let progress = &progress;
            scope.spawn(move || {
                let started = Instant::now();
                while has_ended.recv_timeout(Duration::from_secs(10))
                    == Err(RecvTimeoutError::Timeout)
                {
                    let after = started.elapsed().as_secs();
                    eprintln!("after {after} s: {}", progress.describe());
                    if started.elapsed() > limit {
                        eprintln!("the stress test didn't end in {} s", limit.as_secs());
                        process::exit(101);
                    }
                }
            });
            let mut writers = Vec::new();
            for thread in 0..THREADS {
                let root = &root;
                writers.push(scope.spawn(move || {
                    let _end = WriterEnd(&progress.writers[thread]);
                    for file in 0..files {
                        let name = format!("{thread}-{file}");
                        fs::write(root.join(name), "").expect("the file is written");
                        progress.created[thread].fetch_add(1, Ordering::SeqCst);
                    }
                }));
            }
            loop {
                // <llm-prose>
                // A panicking writer never counts its remaining files, so the loop stops
                // when the writers finish instead of waiting on the counts.
                // </llm-prose>
                let have_ended = writers.iter().all(|writer| writer.is_finished());
                let before: Vec<usize> = progress
                    .created
                    .iter()
                    .map(|created| created.load(Ordering::SeqCst))
                    .collect();
                progress.checker.store(0, Ordering::SeqCst);
                let (barrier, new) = watched.barrier();
                match barrier {
                    Ok(()) => named.extend(new),
                    // <llm-prose>
                    // After lost events we skip `+ 1` past each thread's count, because
                    // the file it is currently creating may have had its event lost
                    // before it increments `created`.
                    // </llm-prose>
                    Err(LossReason::EventsDropped) => {
                        progress.overflows.fetch_add(1, Ordering::SeqCst);
                        named.clear();
                        for (thread, created) in progress.created.iter().enumerate() {
                            checked[thread] = created.load(Ordering::SeqCst) + 1;
                        }
                    }
                    Err(failure) => panic!("the watch is alive: {failure:?}"),
                }
                progress.checker.store(2, Ordering::SeqCst);
                let barriers = progress.barriers.fetch_add(1, Ordering::SeqCst) + 1;
                for (thread, before) in before.iter().enumerate() {
                    for file in checked[thread]..*before {
                        let name = format!("{thread}-{file}");
                        assert!(
                            named.remove(&name),
                            "{name} had no hint by barrier {barriers}"
                        );
                        verified += 1;
                    }
                    checked[thread] = checked[thread].max(*before);
                }
                if have_ended {
                    break;
                }
            }
            drop(ended);
        });
        let barriers = progress.barriers.load(Ordering::SeqCst);
        let overflows = progress.overflows.load(Ordering::SeqCst);
        eprintln!(
            "{verified} of {} files were checked, in {barriers} barriers, of which \
             {overflows} lost events",
            files * THREADS
        );
        assert!(verified > 0, "no file was checked");
    }

    // --- The memory of requests, on the real system ---

    fn wait_for_late_packets(late: &mut LatePackets) {
        let started = Instant::now();
        while late.poll() > 0 {
            assert!(started.elapsed() < Duration::from_secs(60), "a packet never came");
            thread::yield_now();
        }
    }

    // <llm-prose>
    // On NTFS and ReFS (**measured**), starting a request after the root is deleted fails
    // with "access denied". Because this happens all the time with temporary directories,
    // a refused request must free its block immediately.
    // </llm-prose>
    #[test]
    fn a_start_on_a_deleted_root_costs_no_block() {
        let (_dir, top) = temp_root();
        let root = top.join("root");
        fs::create_dir(&root).expect("the root is made");
        let (memory, mut late) = request_memory(|| {});
        let mut sys = NativeWindows::new(&root, EventReach::Tree, &memory)
            .expect("the root is local");
        sys.open_handles().expect("the root opens");
        sys.start_request().expect("the first request starts");
        fs::write(root.join("f"), "").expect("the file is written");
        fs::remove_file(root.join("f")).expect("the file is removed");
        fs::remove_dir(&root).expect("the root is removed");
        let Some(Packet::Events(_)) = sys.take_packet() else {
            panic!("the request ended with the file's creation")
        };
        let refused = sys.start_request().expect_err("a deleted root takes no request");
        assert_eq!(refused.kind(), ErrnoKind::Denied, "{refused:?}");
        assert_eq!(lost_request_blocks(), 0, "the refused start gave its block back");
        let Some(Packet::Failed(_)) = sys.take_packet() else {
            panic!("the watch is dead after a refused start")
        };
        sys.start_request().expect_err("a dead watch starts nothing");
        sys.close_handles();
        wait_for_late_packets(&mut late);
        assert_eq!(lost_request_blocks(), 0);
    }

    // <llm-prose>
    // Tokio's blocking-pool threads exit after ten idle seconds, so most requests outlive
    // the thread that started them. A request must keep running instead of failing with
    // "operation aborted", or watchy would crawl every root repeatedly.
    // </llm-prose>
    #[test]
    fn a_request_outlives_the_thread_that_started_it() {
        let (_dir, root) = temp_root();
        let (memory, mut late) = request_memory(|| {});
        let mut sys = NativeWindows::new(&root, EventReach::Tree, &memory)
            .expect("the root is local");
        let starter = thread::spawn(move || {
            sys.open_handles().expect("the root opens");
            assert_eq!(sys.start_request(), Ok(()));
            sys
        });
        let mut sys = starter.join().expect("no panic");
        assert_eq!(sys.take_packet(), None, "the request is still outstanding");
        fs::write(root.join("f"), "").expect("the file is written");
        let Some(Packet::Events(events)) = sys.take_packet() else {
            panic!("the request ended with the file's creation")
        };
        assert_eq!(events[0].action, Action::Added);
        sys.close_handles();
        wait_for_late_packets(&mut late);
        assert_eq!(lost_request_blocks(), 0);
    }

    #[test]
    fn events_can_be_only_about_names_in_the_root() {
        let (_dir, root) = temp_root();
        fs::create_dir(root.join("sub")).expect("the directory is made");
        let (memory, late) = request_memory(|| {});
        let _late = LateAtTheEnd(late);
        let mut sys = NativeWindows::new(&root, EventReach::Directory, &memory)
            .expect("the root is local");
        sys.open_handles().expect("the root opens");
        sys.start_request().expect("the first request starts");
        fs::write(root.join("sub/deep"), "").expect("the file is written");
        fs::write(root.join("new"), "").expect("the file is written");
        let path = |path: &[u8]| RelPath::new(path).expect("path is valid");
        let mut paths = Vec::new();
        while !paths.contains(&path(b"new")) {
            let Some(Packet::Events(events)) = sys.take_packet() else {
                panic!("the change of `new` has an event: {paths:?}")
            };
            paths.extend(events.into_iter().map(|event| event.path));
            sys.start_request().expect("the next request starts");
        }
        assert!(!paths.contains(&path(b"sub/deep")), "{paths:?}");
    }

    #[test]
    fn many_rounds_leave_no_block_behind() {
        const ROUNDS: usize = 300;
        let (_dir, top) = temp_root();
        let root = top.join("root");
        fs::create_dir(&root).expect("the root is made");
        let (memory, mut late) = request_memory(|| {});
        let mut most_counted = 0;
        for round in 0..ROUNDS {
            let sys = NativeWindows::new(&root, EventReach::Tree, &memory)
                .expect("the root is local");
            let mut platform = Windows::new(sys);
            platform.open_root().expect("the root opens");
            // <llm-prose>
            // A write that changes nothing may generate no event, so each round writes
            // different contents.
            // </llm-prose>
            fs::write(root.join("f"), format!("{round}")).expect("the file is written");
            let mut hints = Vec::new();
            assert_eq!(platform.barrier(&mut hints), Ok(()));
            assert!(!hints.is_empty(), "round {round}");
            if round % 3 == 0 {
                let away = top.join(format!("away{round}"));
                fs::rename(&root, &away).expect("the root is moved");
                fs::create_dir(&root).expect("a new root is made");
                platform.open_root().expect("the new root opens");
                fs::remove_dir_all(&away).expect("the old root is removed");
            }
            fs::write(root.join("g"), format!("{round}")).expect("the file is written");
            drop(platform);
            most_counted = most_counted.max(lost_request_blocks());
            late.poll();
        }
        wait_for_late_packets(&mut late);
        eprintln!("at most {most_counted} blocks were counted at a time");
        assert_eq!(lost_request_blocks(), 0);
    }

    // <llm-prose>
    // Renaming over a differently cased name must generate a non-`Modified` event with
    // the new spelling (**measured** on NTFS and ReFS). Otherwise watchy would stat the
    // old name, find a file, and never list the directory.
    // </llm-prose>
    #[test]
    fn a_rename_over_another_case_leaves_the_new_spelling() {
        let (_dir, top) = temp_root();
        let root = top.join("root");
        for made in [root.clone(), root.join("d"), top.join("out")] {
            fs::create_dir(made).expect("the directory is made");
        }
        let (mut sys, _late) = native(&root);
        sys.open_handles().expect("the root opens");
        assert_eq!(take_events(&mut sys), []);
        let sources = [
            ("another directory in the root", root.join("d").join("f")),
            ("the same directory", root.join("f")),
            ("outside of the root", top.join("out").join("f")),
        ];
        for (index, (what, source)) in sources.into_iter().enumerate() {
            let (old, new) = (format!("old{index}"), format!("OLD{index}"));
            fs::write(root.join(&old), "").expect("the file is written");
            fs::write(&source, "").expect("the file is written");
            take_events(&mut sys);
            fs::rename(&source, root.join(&new)).expect("the file is renamed");
            let events = take_events(&mut sys);
            let (_, entries) =
                sys.list(&RelPath::root()).expect("the root can be listed");
            let listed: Vec<String> =
                entries.iter().map(|entry| format!("{:?}", entry.name)).collect();
            eprintln!("a source in {what}: events {events:?}, listed {listed:?}");
            assert!(listed.iter().any(|name| name.contains(&new)), "{what}: {listed:?}");
            assert!(!listed.iter().any(|name| name.contains(&old)), "{what}: {listed:?}");
            let new = RelPath::new(new.as_bytes()).expect("the path is valid");
            let names_it = |event: &WindowsEvent| {
                event.path == new && event.action != Action::Modified
            };
            assert!(events.iter().any(names_it), "{what}: no event names it: {events:?}");
        }
        sys.close_handles();
    }

    // <llm-prose>
    // No `ReadDirectoryChangesW` filter reports updates that move only a file's change
    // time, such as writing nothing to an empty file on NTFS. Missing those is a known
    // limit, whereas any other metadata change must generate an event.
    // </llm-prose>
    #[test]
    fn a_change_without_an_event_only_moves_the_change_time() {
        type Change = fn(&Path, usize) -> io::Result<()>;
        let changes: [(&str, Change); 6] = [
            ("write nothing to an empty file", |file, _| fs::write(file, "")),
            ("write the same contents", |file, _| {
                let contents = fs::read(file)?;
                fs::write(file, contents)
            }),
            ("set the same attributes", |file, _| {
                fs::set_permissions(file, fs::metadata(file)?.permissions())
            }),
            ("set the same modification time", |file, _| {
                let modified = fs::metadata(file)?.modified()?;
                OpenOptions::new().write(true).open(file)?.set_modified(modified)
            }),
            ("open for writing and close", |file, _| {
                OpenOptions::new().write(true).open(file).map(drop)
            }),
            ("add a hard link", |file, round| {
                fs::hard_link(file, file.with_extension(format!("link{round}")))
            }),
        ];
        let (_dir, root) = temp_root();
        for (index, _) in changes.iter().enumerate() {
            let contents = if index == 0 { "" } else { "contents" };
            fs::write(root.join(format!("f{index}")), contents)
                .expect("the file is written");
        }
        let (mut sys, _late) = native(&root);
        sys.open_handles().expect("the root opens");
        assert_eq!(take_events(&mut sys), []);
        for (index, (what, change)) in changes.into_iter().enumerate() {
            let name = format!("f{index}");
            let path = RelPath::new(name.as_bytes()).expect("the path is valid");
            // <llm-prose>
            // We repeat because file system timestamp granularity is coarse, and a change
            // time update within one step looks unchanged.
            // </llm-prose>
            for round in 0..20 {
                let before = sys.stat(&path).expect("the file is there");
                if let Err(error) = change(&root.join(&name), round) {
                    eprintln!("{what}, round {round}: not possible here: {error}");
                    break;
                }
                let events = take_events(&mut sys);
                let after = sys.stat(&path).expect("the file is there");
                let moved = if before == after {
                    "nothing"
                } else if (Stat { ctime: before.ctime, ..after }) == before {
                    "only the change time"
                } else {
                    "more than the change time"
                };
                eprintln!(
                    "{what}, round {round}: {} events, {moved} changed",
                    events.len()
                );
                assert!(
                    !events.is_empty() || moved != "more than the change time",
                    "{what}: no event, and {before:?} became {after:?}"
                );
            }
        }
        sys.close_handles();
    }

    // <llm-prose>
    // Reading a directory can make Windows generate an event (`windows-first-look-event`
    // in `docs/platform-defects.md`). That makes watchy read it again, so the second read
    // must generate nothing.
    // </llm-prose>
    #[test]
    fn our_own_look_at_a_directory_sends_at_most_one_event() {
        let (_dir, root) = temp_root();
        fs::create_dir(root.join("src")).expect("the directory is made");
        fs::write(root.join("src").join("a"), "").expect("the file is written");
        let (mut sys, _late) = native(&root);
        sys.open_handles().expect("the root opens");
        assert_eq!(take_events(&mut sys), []);
        fs::write(root.join("src").join("b"), "").expect("the file is written");
        fs::write(root.join("src").join("a"), "changed").expect("the file is written");
        eprintln!("after the changes: {:?}", take_events(&mut sys));
        let src = RelPath::new(b"src").expect("the path is valid");
        let mut after_each_look = Vec::new();
        for look in 0..5 {
            sys.list(&src).expect("the directory can be listed");
            sys.stat(&src).expect("the directory is there");
            let events = take_events(&mut sys);
            eprintln!("after look {look}: {events:?}");
            after_each_look.push(events.len());
        }
        assert!(after_each_look[0] <= 1, "{after_each_look:?}");
        assert_eq!(after_each_look[1..], [0, 0, 0, 0], "the looks' own events end");
        sys.close_handles();
    }

    // --- The model against Windows ---

    const PATHS: &[&str] = &[
        "root/a",
        "root/b",
        "root/a/a",
        "root/a/b",
        "root/b/a",
        "root/a/a/a",
        "out/a",
        "out/b",
        "root/A",
    ];

    #[hegel::composite]
    fn ops(tc: &TestCase) -> Op {
        let path = || SimPath::from(tc.draw(gs::sampled_from(PATHS)));
        match tc.draw(gs::integers::<u8>().max_value(22)) {
            0..=3 => Op::Create(path()),
            4..=7 => Op::Mkdir(path()),
            8 | 9 => Op::Link(path(), path()),
            10..=12 => Op::Remove(path()),
            13..=19 => Op::Rename(path(), path()),
            _ => Op::Write(path()),
        }
    }

    #[derive(Debug)]
    struct Plan {
        setup: Vec<Op>,
        changes: Vec<Op>,
    }

    #[hegel::composite]
    fn plans(tc: &TestCase) -> Plan {
        let mut fs = new_world().borrow().fs.clone();
        let mut draw = |most| -> Vec<Op> {
            let count = tc.draw(gs::integers::<u8>().max_value(most));
            let mut working = || {
                let mut attempts = (0..10).map(|_| tc.draw(ops()));
                attempts.find(|op| {
                    let is_silent = op.is_silent();
                    fs.apply(op).is_ok_and(|effects| is_silent || !effects.is_empty())
                })
            };
            (0..count).filter_map(|_| working()).collect()
        };
        Plan { setup: draw(8), changes: draw(10) }
    }

    fn new_world() -> SharedWorld {
        let world = World::new(CaseRule::Insensitive, Duration::from_nanos(1));
        world.borrow_mut().system = System::Windows;
        world.borrow_mut().fs.keeps_given_spelling = true;
        world
    }

    struct RealTree {
        dir: TempDir,
    }

    impl RealTree {
        fn new() -> Self {
            let dir = TempDir::new().expect("a temporary directory can be made");
            for name in ["root", "out"] {
                fs::create_dir(dir.path().join(name)).expect("the directory is made");
            }
            Self { dir }
        }

        fn path(&self, path: &SimPath) -> PathBuf {
            let top = self.dir.path().canonicalize().expect("the directory is there");
            // <llm-prose>
            // Windows doesn't treat `/` as a path separator in a canonical `\\?\` path,
            // so we join each component separately.
            // </llm-prose>
            let names = path.as_rel_path().components();
            names.fold(top, |so_far, name| {
                so_far.join(str::from_utf8(name).expect("the test's names are ASCII"))
            })
        }

        fn apply(&self, op: &Op) -> io::Result<()> {
            match op {
                Op::Create(path) => {
                    let path = self.path(path);
                    OpenOptions::new().write(true).create_new(true).open(path).map(drop)
                }
                Op::Mkdir(path) => fs::create_dir(self.path(path)),
                Op::Link(from, to) => fs::hard_link(self.path(from), self.path(to)),
                Op::Remove(path) => {
                    let path = self.path(path);
                    if path.is_dir() {
                        fs::remove_dir(path)
                    } else {
                        fs::remove_file(path)
                    }
                }
                Op::Rename(from, to) => fs::rename(self.path(from), self.path(to)),
                Op::Write(path) => {
                    let mut file =
                        OpenOptions::new().append(true).open(self.path(path))?;
                    file.write_all(b"x")
                }
                Op::WriteKeepingTimes(_)
                | Op::Open(_)
                | Op::WriteOpen(_)
                | Op::Close(_)
                | Op::Symlink(_)
                | Op::Exchange(..)
                | Op::Chmod(..)
                | Op::SetMtimeAhead(..)
                | Op::AdvanceClock(_)
                | Op::TurnBackClock(_)
                | Op::SetClockAhead(_)
                | Op::Mount(_)
                | Op::Unmount(_)
                | Op::FailToUnmount
                | Op::FailInPorts(..)
                | Op::TakeSnapshot
                | Op::RollBack => unreachable!("the plans have no such change"),
            }
        }
    }

    fn take_events<S: WindowsSys>(sys: &mut S) -> Vec<WindowsEvent> {
        let mut taken = Vec::new();
        loop {
            sys.start_request().expect("a request starts");
            match sys.take_packet() {
                None => return taken,
                Some(Packet::Events(events)) => taken.extend(events),
                Some(packet) => panic!("no events are lost in this test: {packet:?}"),
            }
        }
    }

    // <llm-prose>
    // If the model generated an event that Windows doesn't, watchy could rely on it while
    // simulator tests still pass. Windows may generate extra events.
    //
    // A name event can satisfy a `Modified` event for the same path, because watchy reads
    // at least as much for it and NTFS and ReFS differ here.
    //
    // The plans don't hold files open, because Windows reports a deleted file only when
    // its last handle closes, which the model doesn't simulate.
    // </llm-prose>
    #[hegel::test(test_cases = 1000)]
    fn the_model_sends_no_event_that_windows_doesnt(tc: TestCase) {
        let plan = tc.draw(plans());
        let world = new_world();
        let real = RealTree::new();
        for op in &plan.setup {
            world.borrow_mut().apply(op);
            if real.apply(op).is_err() {
                return;
            }
        }
        let mut model = SimWindows::new(world.clone());
        let (mut windows, _late) = native(&real.path(&SimPath::root()));
        model.open_handles().expect("the simulated root opens");
        windows.open_handles().expect("the root opens");
        assert_eq!(take_events(&mut model), []);
        assert_eq!(take_events(&mut windows), []);
        for op in &plan.changes {
            world.borrow_mut().apply(op);
            if real.apply(op).is_err() {
                break;
            }
            let from_model = take_events(&mut model);
            let from_windows = take_events(&mut windows);
            for event in &from_model {
                let covers = |real: &WindowsEvent| {
                    let is_about_a_name = match real.action {
                        Action::Added
                        | Action::Removed
                        | Action::RenamedOld
                        | Action::RenamedNew => true,
                        Action::Modified => false,
                    };
                    real.path == event.path
                        && (is_about_a_name || event.action == Action::Modified)
                };
                assert!(
                    from_windows.iter().any(covers),
                    "{op:?}: the model sent {event:?}, and Windows only sent \
                     {from_windows:?}\nsetup: {:?}\nchanges: {:?}",
                    plan.setup,
                    plan.changes
                );
            }
        }
        windows.close_handles();
    }
}
