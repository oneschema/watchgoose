// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use rustix::{
    fd::OwnedFd,
    fs::{CWD, Mode, OFlags, openat},
    io::Errno as RawErrno,
};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(windows)]
use std::{collections::BTreeSet, sync::OnceLock, thread};
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};
use watchy::{
    Errno, Error, LocalRoot, LocalWatchy, SyncMode, Wait, WaitOutcome, WatchedRoot,
};
#[cfg(windows)]
use watchy::{Uncovered, stats::JournalUse};

// <llm-prose>
// On illumos, set `WATCHY_TEST_DIR` to a directory on ZFS.
// </llm-prose>
pub(crate) fn test_dir() -> TempDir {
    match env::var_os("WATCHY_TEST_DIR") {
        Some(dir) => TempDir::new_in(dir).expect("test directory created"),
        None => TempDir::new().expect("test directory created"),
    }
}

#[cfg(windows)]
pub(crate) fn set_of(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

pub(crate) struct LinkedRoot {
    _base: TempDir,
    pub(crate) path: PathBuf,
    pub(crate) link: PathBuf,
}

impl LinkedRoot {
    pub(crate) fn new() -> Self {
        let base = test_dir();
        let path = base.path().join("root");
        let link = base.path().join("link");
        fs::create_dir(&path).expect("directory created");
        fs::write(path.join("file"), "old").expect("file written");
        fs::hard_link(path.join("file"), &link).expect("link created");
        Self { _base: base, path, link }
    }
}

// <llm-prose>
/// Matches watchy's `O_EVTONLY` open flags so kernel behavior observed in tests also
/// applies to watchy.
// </llm-prose>
#[cfg(target_os = "macos")]
pub(crate) fn open_to_register(path: &Path) -> Result<Arc<OwnedFd>, RawErrno> {
    const O_EVTONLY: OFlags = OFlags::from_bits_retain(0x8000);
    let flags = O_EVTONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(CWD, path, flags, Mode::empty()).map(Arc::new)
}

// <llm-prose>
/// This timeout is only for stopping broken tests, so it's generous on busy machines.
// </llm-prose>
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);
pub(crate) const LONG_WAIT: Duration = Duration::from_secs(240);

// <llm-prose>
/// Returns a sync mode that finds every earlier change.
///
/// Events are enough only on Linux and on Windows volumes whose change journal watchy can
/// read, since the journal holds changes events miss.
// </llm-prose>
#[cfg(not(windows))]
pub(crate) fn reliable() -> SyncMode {
    if cfg!(target_os = "linux") { SyncMode::Normal } else { SyncMode::Crawl }
}

#[cfg(windows)]
pub(crate) fn reliable() -> SyncMode {
    match test_volume().journal {
        JournalUse::Reading => SyncMode::Normal,
        // <llm-prose>
        // If watchy stopped reading the journal, tests that use only events could still
        // pass.
        // </llm-prose>
        JournalUse::NotNeeded => panic!("a root on Windows reads the volume's journal"),
        JournalUse::Unusable { step, error } => {
            println!(
                "this volume's journal can't be read ({step:?}: {error}), so the tests \
                 read the whole tree"
            );
            SyncMode::Crawl
        }
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct TestVolume {
    journal: JournalUse,
    misses_deletes: bool,
}

#[cfg(windows)]
fn test_volume() -> TestVolume {
    static VOLUME: OnceLock<TestVolume> = OnceLock::new();
    *VOLUME.get_or_init(|| {
        // <llm-prose>
        // Callers can already be inside a Tokio runtime, where `block_on` would panic.
        // </llm-prose>
        let volume = thread::spawn(|| {
            let dir = test_dir();
            runtime().block_on(async {
                let root =
                    LocalWatchy::new().watch(dir.path()).await.expect("root watched");
                root.clock().await.expect("query answered");
                let stats = root.stats().await.expect("root is watched");
                TestVolume {
                    journal: stats.watcher.journal,
                    misses_deletes: stats
                        .uncovered
                        .contains_key(&Uncovered::UnreportedDeletes),
                }
            })
        });
        volume.join().expect("no panic")
    })
}

#[cfg(windows)]
pub(crate) fn volume_misses_deletes() -> bool {
    test_volume().misses_deletes
}

#[cfg(not(windows))]
pub(crate) fn volume_misses_deletes() -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode set");
}

pub(crate) fn runtime() -> Runtime {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(2).enable_all().build().expect("runtime created")
}

// <llm-prose>
/// Catches an event source that always appears ready, which would make the root's task
/// sync forever. Waiting for five changes in a second watched directory lets time pass
/// without sleeping.
// </llm-prose>
pub(crate) async fn assert_goes_quiet(root: &LocalRoot) {
    let dir = test_dir();
    let other = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    let mut after = other.clock().await.expect("query answered");
    let clock_of = |root: &LocalRoot| root.view().expect("the view is whole").clock();
    let end = Instant::now() + PATIENCE;
    // <llm-prose>
    // NTFS generates no event when writing zero bytes to an already empty file, so
    // writing `""` would make the wait time out.
    // </llm-prose>
    let mut writes = 0_u32;
    loop {
        let before = clock_of(root);
        for _ in 0..5 {
            writes += 1;
            fs::write(dir.path().join("file"), writes.to_string()).expect("file written");
            let wait = Wait { after, settle: Duration::ZERO, timeout: Some(PATIENCE) };
            assert_eq!(other.wait(wait).await, Ok(WaitOutcome::Changed));
            after = clock_of(&other);
        }
        if clock_of(root) == before {
            return;
        }
        assert!(Instant::now() < end, "the root stops syncing");
    }
}

pub(crate) fn root_is_missing(root: &WatchedRoot) -> Error {
    Error::RootUnavailable { root: root.path().to_owned(), error: Errno::from_unix(2) }
}
