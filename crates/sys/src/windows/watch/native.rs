// SPDX-License-Identifier: MPL-2.0

use crate::{
    requests::{self, Batch, Budget, Late, Reclaim, Record, Watch, real},
    root::{EventReach, OpenError},
    windows::{self, errno, errno_of, imp::stat_handle, journal::Journal, now, nt, stat},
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
use watchgoose_core::{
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
        windows::list(open.directory(), path, open.file_system)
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
