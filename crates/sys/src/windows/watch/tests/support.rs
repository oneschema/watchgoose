// SPDX-License-Identifier: MPL-2.0

pub(super) use crate::{
    root::EventReach,
    windows::watch::{LatePackets, NativeWindows, lost_request_blocks, request_memory},
};
pub(super) use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Barrier as Gate,
    thread,
    time::{Duration, Instant},
};
pub(super) use tempfile::TempDir;
pub(super) use watchgoose_core::{
    engine::{Engine, SyncMode},
    errno::{Errno, ErrnoKind},
    path::{Name, RelPath},
    platform::{FileSystem, JournalUse, ListedId, Platform},
    stat::{Stat, Timestamp},
    store::{State, Store},
    windows::{
        Action, JournalBatch, JournalId, JournalRecord, JournalState, OpenedRoot, Packet,
        Usn, Windows, WindowsEntry, WindowsEvent, WindowsSys,
    },
};
pub(super) use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE, FILE_READ_ATTRIBUTES,
};

pub(super) struct LateAtTheEnd(pub(super) LatePackets);

impl Drop for LateAtTheEnd {
    fn drop(&mut self) {
        if !thread::panicking() {
            wait_for_late_packets(&mut self.0);
        }
    }
}

pub(super) fn temp_root() -> (TempDir, PathBuf) {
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
pub(super) fn native(root: &Path) -> (NativeWindows, LateAtTheEnd) {
    let (memory, late) = request_memory(|| {});
    let sys = NativeWindows::new(root, EventReach::Tree, &memory)
        .expect("the root is on a local drive");
    (sys, LateAtTheEnd(late))
}

pub(super) fn wait_for_late_packets(late: &mut LatePackets) {
    let started = Instant::now();
    while late.poll() > 0 {
        assert!(started.elapsed() < Duration::from_secs(60), "a packet never came");
        thread::yield_now();
    }
}

pub(super) fn open_for_attributes(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path).expect("the path opens for its attributes")
}

pub(super) fn open_for_listing(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path).expect("the directory opens")
}

pub(super) struct Logged {
    sys: NativeWindows,
    log: Rc<RefCell<Vec<String>>>,
    hides_journal: Rc<Cell<bool>>,
}

impl WindowsSys for Logged {
    fn now(&mut self) -> Timestamp {
        self.sys.now()
    }

    fn uptime(&mut self) -> Duration {
        self.sys.uptime()
    }

    fn stat_root_path(&mut self) -> Result<Stat, Errno> {
        self.sys.stat_root_path()
    }

    fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
        self.sys.open_handles()
    }

    fn close_handles(&mut self) {
        self.sys.close_handles();
    }

    fn start_request(&mut self) -> Result<(), Errno> {
        self.sys.start_request()
    }

    fn take_packet(&mut self) -> Option<Packet> {
        let packet = self.sys.take_packet();
        match &packet {
            Some(Packet::Events(events)) => {
                let events = events
                    .iter()
                    .map(|event| format!("{:?} {}", event.action, event.path));
                self.log.borrow_mut().extend(events);
            }
            Some(Packet::Lost | Packet::Failed(_)) | None => {}
        }
        packet
    }

    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
        let stat = self.sys.stat(path);
        self.log.borrow_mut().push(format!("stat {path}: {}", stat.is_ok()));
        stat
    }

    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
        let listed = self.sys.list(path);
        self.log.borrow_mut().push(format!("list {path}: {}", listed.is_ok()));
        listed
    }

    fn journal_state(&mut self) -> Result<JournalState, Errno> {
        if self.hides_journal.get() {
            const JOURNAL_NOT_ACTIVE: i32 = 1179;
            return Err(Errno::new(ErrnoKind::Other, JOURNAL_NOT_ACTIVE));
        }
        self.sys.journal_state()
    }

    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno> {
        let batch = self.sys.read_journal(journal, from);
        let records = batch.as_ref().map(|batch| batch.records.len());
        self.log.borrow_mut().push(format!("journal: {records:?} records"));
        batch
    }
}

pub(super) fn spin(rounds: u64) {
    for _ in 0..rounds {
        std::hint::spin_loop();
    }
}

// <llm-prose>
// Skips multithreaded race tests on non-NTFS volumes unless `WATCHGOOSE_TEST_ALL_VOLUMES`
// is set.
// </llm-prose>
pub(super) fn skips_other_volumes(root: &Path) -> bool {
    if std::env::var_os("WATCHGOOSE_TEST_ALL_VOLUMES").is_some() {
        return false;
    }
    let (mut sys, _late) = native(root);
    let file_system = sys.open_handles().map(|opened| opened.file_system);
    sys.close_handles();
    match file_system {
        Ok(FileSystem::Ntfs) => false,
        Ok(FileSystem::Refs | FileSystem::Other | FileSystem::Unknown(_)) | Err(_) => {
            println!(
                "skipped: this test only runs on NTFS. To run it on another volume, set \
                 WATCHGOOSE_TEST_ALL_VOLUMES."
            );
            true
        }
    }
}

pub(super) struct Random(u64);

impl Random {
    pub(super) fn new() -> Self {
        Self(0x9e37_79b9_7f4a_7c15)
    }

    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

pub(super) struct Watcher {
    pub(super) engine: Engine<Windows<Logged>>,
    pub(super) store: Store,
    pub(super) log: Rc<RefCell<Vec<String>>>,
    hides_journal: Rc<Cell<bool>>,
    _late: LateAtTheEnd,
}

impl Watcher {
    pub(super) fn new(root: &Path) -> Self {
        let (sys, late) = native(root);
        let log = Rc::new(RefCell::new(Vec::new()));
        let hides_journal = Rc::new(Cell::new(false));
        let logged = Logged {
            sys,
            log: Rc::clone(&log),
            hides_journal: Rc::clone(&hides_journal),
        };
        let engine = Engine::new(Windows::new(logged));
        Self { engine, store: Store::new(), log, hides_journal, _late: late }
    }

    // <llm-prose>
    // Windows creates a change journal on a new volume within seconds, so tests can't
    // rely on a real volume having none.
    // </llm-prose>
    pub(super) fn hide_journal(&self, hides_journal: bool) {
        self.hides_journal.set(hides_journal);
    }

    pub(super) fn sync(&mut self, mode: SyncMode) {
        self.engine.sync(mode, &mut self.store).expect("the root can be read");
    }

    // <llm-prose>
    // The second sync consumes events generated by the first sync's own reads, so they
    // can't lead a later sync to a change.
    // </llm-prose>
    pub(super) fn settle(&mut self) {
        self.sync(SyncMode::Events);
        self.sync(SyncMode::Events);
        self.log.borrow_mut().clear();
    }

    // <llm-prose>
    // Directories map to `None` instead of their metadata because directory timestamps on
    // ReFS can change without an event, which is a known limit.
    // </llm-prose>
    pub(super) fn view(&self) -> BTreeMap<String, Option<Stat>> {
        let entries = self.store.iter().map(|(path, state, _)| {
            let stat = match state {
                State::Leaf { stat, .. } => Some(stat),
                State::Dir { .. } => None,
                State::UnreadableDir { .. } | State::StatFailed(_) => {
                    panic!("{path} can be read: {state:?}")
                }
            };
            (path.to_string(), stat)
        });
        entries.collect()
    }

    pub(super) fn expect_journal(&self) {
        let journal = self.engine.platform().watcher_stats().journal;
        assert_eq!(journal, JournalUse::Reading, "the volume's journal is read");
    }
}

pub(super) fn view_from_scratch(root: &Path) -> BTreeMap<String, Option<Stat>> {
    let mut watcher = Watcher::new(root);
    watcher.sync(SyncMode::Events);
    watcher.view()
}

// --- The change journal ---

pub(super) fn id_at(sys: &mut NativeWindows, path: &str) -> ListedId {
    let path = RelPath::new(path.as_bytes()).expect("the path is valid");
    ListedId::of(sys.stat(&path).expect("the entry is there").id)
}

pub(super) fn records_since(
    sys: &mut NativeWindows,
    before: JournalState,
) -> Vec<JournalRecord> {
    let after = sys.journal_state().expect("the volume has a journal");
    assert_eq!(after.id, before.id);
    let mut next = before.next;
    let mut records = Vec::new();
    while next < after.next {
        let batch = sys.read_journal(before.id, next).expect("the journal can be read");
        assert!(batch.next > next, "a read moves ahead");
        next = batch.next;
        records.extend(batch.records);
    }
    records
}
