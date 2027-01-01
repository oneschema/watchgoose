// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{PATIENCE, volume_misses_deletes};
use gander::{
    Changes, Clock, Error, FileId, FileKind, FileState, Gid, PathState, Permissions,
    Query, RelPath, RemovedPath, SyncMode, Timestamp, Uid, Uncovered, WatchedRoot,
};
#[cfg(unix)]
use gander::{DeviceId, Ino};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    mem,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(crate) fn changed_paths(changes: &Changes) -> Vec<String> {
    let files = match changes {
        Changes::Fresh { files } => files,
        Changes::FreshWithoutFiles => panic!("the query asks for the files"),
        Changes::Delta { changed, .. } => changed,
    };
    files.iter().map(|file| file.path.to_string()).collect()
}

// <llm-prose>
/// Queries changes since `since` and returns `path`'s state, expecting it to have been
/// written with `size` bytes.
///
/// On macOS with `SyncMode::Normal`, the write's event can be late, so we keep querying
/// until it arrives.
// </llm-prose>
pub(crate) async fn written_file(
    root: &WatchedRoot,
    since: Clock,
    sync: SyncMode,
    path: &str,
    size: u64,
) -> FileState {
    let end = Instant::now() + PATIENCE;
    loop {
        let query = Query { since: Some(since), sync, ..Query::default() };
        let changes = root.query(query).await.expect("query answered").changes;
        let Changes::Delta { changed, .. } = changes else {
            panic!("the clock is from this root")
        };
        let mut changed = changed.into_iter();
        match changed.find(|file| file.path.as_bytes() == path.as_bytes()) {
            Some(file) if file.state.stat().is_some_and(|stat| stat.size == size) => {
                return file;
            }
            file => {
                let can_be_late = cfg!(target_os = "macos") && sync == SyncMode::Normal;
                let may_wait = can_be_late && Instant::now() < end;
                assert!(may_wait, "{path} has {size} bytes: {file:?}");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Facts {
    is_dir: bool,
    is_symlink: bool,
    // <llm-prose>
    // On ReFS, the half of the ID exposed as the inode number is 0 for every directory.
    // </llm-prose>
    id: FileId,
    size: u64,
    permissions: Permissions,
    uid: Uid,
    gid: Gid,
    nlink: u64,
    mtime: Timestamp,
    ctime: Timestamp,
}

impl Facts {
    fn reported(state: &FileState) -> Self {
        match &state.state {
            PathState::Known { stat } => Self {
                is_dir: stat.kind == FileKind::Dir,
                is_symlink: stat.kind == FileKind::Symlink,
                id: stat.id,
                size: stat.size,
                permissions: stat.permissions,
                uid: stat.uid,
                gid: stat.gid,
                nlink: stat.nlink,
                mtime: stat.mtime,
                ctime: stat.ctime,
            },
            PathState::UnreadableDir { error, .. } => {
                panic!("{} can be listed: {error}", state.path)
            }
            PathState::Unknown { error } => panic!("{} can be read: {error}", state.path),
        }
    }

    #[cfg(unix)]
    fn on_disk(path: &Path) -> Self {
        let metadata = fs::symlink_metadata(path).expect("the tree is quiet");
        let time = |secs, nanos| Timestamp {
            secs,
            nanos: u32::try_from(nanos).expect("nanos are in range"),
        };
        Self {
            is_dir: metadata.is_dir(),
            is_symlink: metadata.is_symlink(),
            id: FileId::from_unix(DeviceId(metadata.dev()), Ino(metadata.ino())),
            size: metadata.size(),
            permissions: Permissions::new(metadata.mode()),
            uid: Uid(metadata.uid()),
            gid: Gid(metadata.gid()),
            nlink: metadata.nlink(),
            mtime: time(metadata.mtime(), metadata.mtime_nsec()),
            ctime: time(metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    #[cfg(windows)]
    fn on_disk(path: &Path) -> Self {
        let file = watchgoose_sys::open_file(path).expect("the tree is quiet");
        let file = file.expect("the tree is quiet, so the file is there");
        let stat = watchgoose_sys::stat_file(&file).expect("the tree is quiet");
        Self {
            is_dir: stat.kind == FileKind::Dir,
            is_symlink: stat.kind == FileKind::Symlink,
            id: stat.id,
            size: stat.size,
            permissions: stat.permissions,
            uid: stat.uid,
            gid: stat.gid,
            nlink: stat.nlink,
            mtime: stat.mtime,
            ctime: stat.ctime,
        }
    }
}

// <llm-prose>
// On ReFS, a failed rename over a symlink can turn it into an empty regular file without
// an event (see "Known limits" in `docs/design.md`).
// </llm-prose>
fn is_symlink_that_refs_stripped(reported: Facts, on_disk: Facts) -> bool {
    let as_stripped = Facts { is_symlink: false, ..reported };
    volume_misses_deletes()
        && reported.is_symlink
        && on_disk.size == 0
        && on_disk == as_stripped
}

// <llm-prose>
// Closing a deleted file's last file handle changes a directory's timestamps without an
// event on ReFS, another known limit.
// </llm-prose>
fn is_dir_whose_times_refs_moved(reported: Facts, on_disk: Facts) -> bool {
    let with_new_times = Facts { mtime: on_disk.mtime, ctime: on_disk.ctime, ..reported };
    volume_misses_deletes() && reported.is_dir && on_disk == with_new_times
}

static LATE_TIMES: AtomicUsize = AtomicUsize::new(0);

type Tree = BTreeMap<PathBuf, Facts>;

fn walk(root: &Path) -> Tree {
    let mut tree = Tree::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let path = root.join(&relative);
        let facts = Facts::on_disk(&path);
        if facts.is_dir {
            for entry in fs::read_dir(&path).expect("the tree is quiet") {
                let entry = entry.expect("the tree is quiet");
                pending.push(relative.join(entry.file_name()));
            }
        }
        tree.insert(relative, facts);
    }
    tree
}

// <llm-prose>
// `Mirror` keeps a copy of the tree updated only from query results, so `check` fails if
// gander omits a change.
// </llm-prose>
pub(crate) struct Mirror {
    pub(crate) root: WatchedRoot,
    pub(crate) sync: SyncMode,
    clock: Option<Clock>,
    uncovered: BTreeMap<Uncovered, usize>,
    pub(crate) states: BTreeMap<RelPath, FileState>,
    pub(crate) contents: BTreeMap<RelPath, Vec<u8>>,
    // <llm-prose>
    // Files that `read` couldn't load. `update` retries them because the next query
    // result might not list them.
    // </llm-prose>
    unread: Vec<RelPath>,
    pub(crate) removed: Option<BTreeSet<RelPath>>,
}

impl Mirror {
    pub(crate) fn new(root: WatchedRoot) -> Self {
        Self {
            root,
            sync: SyncMode::Normal,
            clock: None,
            uncovered: BTreeMap::new(),
            states: BTreeMap::new(),
            contents: BTreeMap::new(),
            unread: Vec::new(),
            removed: None,
        }
    }

    // <llm-prose>
    /// Updates the mirror once and checks that it matches disk.
    ///
    /// On macOS, a write's event can be late even when nothing else is running.
    // </llm-prose>
    pub(crate) async fn check(&mut self) {
        self.update().await.expect("root is there");
        if cfg!(target_os = "macos") && self.sync == SyncMode::Normal {
            self.assert_names_match_disk();
            self.check_eventually().await;
        } else {
            self.assert_matches_disk();
        }
    }

    pub(crate) async fn check_eventually(&mut self) {
        let start = Instant::now();
        let mut is_announced = false;
        loop {
            let differences = self.differences();
            let stale = self.stale_contents();
            let is_current =
                differences.is_empty() && stale.is_empty() && self.unread.is_empty();
            if is_current {
                return;
            }
            if start.elapsed() >= PATIENCE {
                break;
            }
            // <llm-prose>
            // Hegel prints a failure only after shrinking the example, and nextest can
            // stop the test before then, so we print early.
            // </llm-prose>
            if !is_announced && start.elapsed() >= Duration::from_secs(5) {
                eprintln!("still waiting: {differences:#?}");
                eprintln!("stale contents: {stale:?}, unread: {:?}", self.unread);
                is_announced = true;
            }
            self.update().await.expect("root is there");
        }
        self.assert_matches_disk();
    }

    pub(crate) async fn update(&mut self) -> Result<(), Error> {
        let query = Query { since: self.clock, sync: self.sync, ..Query::default() };
        let result = self.root.query(query).await?;
        self.clock = Some(result.clock);
        self.uncovered = result.uncovered;
        let mut to_read = mem::take(&mut self.unread);
        let changed = match result.changes {
            Changes::Fresh { files } => {
                self.states.clear();
                self.contents.clear();
                self.removed = None;
                files
            }
            Changes::FreshWithoutFiles => panic!("the query asks for the files"),
            Changes::Delta { changed, removed } => {
                let removed = removed.into_iter().map(|RemovedPath { path, .. }| path);
                let removed: BTreeSet<_> = removed.collect();
                for path in &removed {
                    self.states.remove(path);
                    self.contents.remove(path);
                }
                self.removed = Some(removed);
                changed
            }
        };
        for file in changed {
            to_read.push(file.path.clone());
            self.states.insert(file.path.clone(), file);
        }
        for path in to_read {
            self.read(path);
        }
        Ok(())
    }

    fn read(&mut self, path: RelPath) {
        self.contents.remove(&path);
        let Some(FileState { state, .. }) = self.states.get(&path) else { return };
        if state.stat().is_none_or(|stat| stat.kind != FileKind::File) {
            return;
        }
        let full_path = self.root.path().join(path.to_path_buf());
        let contents = state.read_file(&full_path, Vec::new(), Vec::write_all);
        match contents {
            Ok(Some(contents)) => {
                self.contents.insert(path, contents);
            }
            Ok(None) | Err(_) => self.unread.push(path),
        }
    }

    fn tree(&self) -> Tree {
        let states = self.states.values();
        states.map(|state| (state.path.to_path_buf(), Facts::reported(state))).collect()
    }

    // <llm-prose>
    // A crawl lists every directory, so it has to see timestamps that ReFS updates late.
    // </llm-prose>
    fn can_have_old_dir_times(&self) -> bool {
        match self.sync {
            SyncMode::None | SyncMode::Normal | SyncMode::Events => true,
            SyncMode::Crawl => false,
        }
    }

    fn differences(&self) -> Vec<Difference> {
        let mut on_disk = walk(self.root.path());
        let mut differences = Vec::new();
        for (path, reported) in self.tree() {
            let on_disk = on_disk.remove(&path);
            if on_disk != Some(reported) {
                if on_disk.is_some_and(|on_disk| {
                    is_symlink_that_refs_stripped(reported, on_disk)
                }) {
                    println!(
                        "known limit: {} is a symlink in the view, and ReFS has made it \
                         a plain file without an event: {reported:?} {on_disk:?}",
                        path.display()
                    );
                    continue;
                }
                if self.can_have_old_dir_times()
                    && on_disk.is_some_and(|on_disk| {
                        is_dir_whose_times_refs_moved(reported, on_disk)
                    })
                {
                    let count = LATE_TIMES.fetch_add(1, Ordering::Relaxed) + 1;
                    println!(
                        "known limit (number {count} in this process): the directory {} \
                         has other times than the view, and ReFS writes a directory's \
                         times without an event: {reported:?} {on_disk:?}",
                        path.display()
                    );
                    continue;
                }
                differences.push(Difference { path, reported: Some(reported), on_disk });
            }
        }
        let missing = on_disk.into_iter().map(|(path, facts)| Difference {
            path,
            reported: None,
            on_disk: Some(facts),
        });
        differences.extend(missing);
        differences
    }

    fn stale_contents(&self) -> BTreeMap<&RelPath, io::Result<Vec<u8>>> {
        let mut stale = BTreeMap::new();
        for (path, contents) in &self.contents {
            let on_disk = fs::read(self.root.path().join(path.to_path_buf()));
            if !on_disk.as_ref().is_ok_and(|on_disk| on_disk == contents) {
                stale.insert(path, on_disk);
            }
        }
        stale
    }

    pub(crate) fn assert_names_match_disk(&self) {
        let [actual, expected] = [self.tree(), walk(self.root.path())].map(|tree| {
            let names = tree.into_iter().map(|(path, facts)| {
                let dir = facts.is_dir.then_some(facts);
                (path, (facts.id, facts.is_symlink, dir))
            });
            names.collect::<BTreeMap<_, _>>()
        });
        assert_eq!(actual, expected, "uncovered: {:?}", self.uncovered);
    }

    pub(crate) fn assert_matches_disk(&self) {
        assert_eq!(self.differences(), Vec::new());
        let stale = self.stale_contents();
        assert!(stale.is_empty(), "the mirror has the contents on disk: {stale:?}");
        assert_eq!(self.unread, Vec::new(), "every reported file could be read");
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Difference {
    path: PathBuf,
    reported: Option<Facts>,
    on_disk: Option<Facts>,
}
