// SPDX-License-Identifier: MPL-2.0

use crate::backend::gander;
#[cfg(target_os = "macos")]
use crate::helpers::open_to_register;
use crate::{
    helpers::{reliable, runtime, test_dir, volume_misses_deletes},
    mirror::Mirror,
};
use gander::{
    Changes, Clock, FileKind, Filter, PathState, Permissions, Query, RelPath,
    RemovedPath, SyncMode, WatchedRoot,
};
use hegel::{TestCase, generators as gs};
#[cfg(target_os = "macos")]
use rustix::{
    fd::OwnedFd,
    process::{Resource, Rlimit, getrlimit, setrlimit},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Path, PathBuf},
    sync::{
        RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "macos")]
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    sync::{Arc, atomic::AtomicUsize},
};

#[cfg(target_os = "macos")]
use gander::Timestamp;
#[cfg(target_os = "macos")]
use watchgoose_core::kqueue::{KqueueSys, Note, RegistrationId};
#[cfg(target_os = "macos")]
use watchgoose_sys::kqueue::MacKqueue;

// <llm-prose>
// With `WATCHGOOSE_TEST_SCALE=10`, randomized tests run ten times as many cases and
// concurrent tests run ten times as long.
// </llm-prose>
pub(crate) fn scale() -> u64 {
    match env::var("WATCHGOOSE_TEST_SCALE") {
        Ok(scale) => scale.parse().expect("WATCHGOOSE_TEST_SCALE is a number"),
        Err(_) => 1,
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Op {
    Write(PathBuf, u8),
    Mkdir(PathBuf),
    Remove(PathBuf),
    Rename(PathBuf, PathBuf),
    Symlink(PathBuf),
    Chmod(PathBuf, Permissions),
}

impl Op {
    fn apply_beside_others(&self, base: &Path, renames: &RwLock<()>) {
        match self {
            Self::Rename(from, to)
                if is_strictly_below(from, to) || is_strictly_below(to, from) => {}
            _ if cfg!(any(target_os = "linux", windows)) => self.apply(base),
            Self::Rename(..) => {
                let _alone = renames.write().expect("no thread has panicked");
                self.apply(base);
            }
            Self::Write(..)
            | Self::Mkdir(_)
            | Self::Remove(_)
            | Self::Symlink(_)
            | Self::Chmod(..) => {
                let _shared = renames.read().expect("no thread has panicked");
                self.apply(base);
            }
        }
    }

    pub(crate) fn apply(&self, base: &Path) {
        let _ = match self {
            Self::Write(path, byte) => fs::write(base.join(path), [*byte]),
            Self::Mkdir(path) => fs::create_dir(base.join(path)),
            Self::Remove(path) => {
                let path = base.join(path);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
                    Ok(_) => fs::remove_file(path),
                    Err(error) => Err(error),
                }
            }
            Self::Rename(from, to) if is_unreported_rename(base, from, to) => Ok(()),
            Self::Rename(from, to) => fs::rename(base.join(from), base.join(to)),
            Self::Symlink(path) => symlink(&base.join(path)),
            Self::Chmod(path, permissions) => {
                let path = base.join(path);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if !metadata.is_symlink() => {
                        set_mode(&path, *permissions)
                    }
                    Ok(_) => Ok(()),
                    Err(error) => Err(error),
                }
            }
        };
    }
}

#[cfg(unix)]
fn symlink(path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink("target", path)
}

#[cfg(windows)]
fn symlink(path: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file("target", path)
}

#[cfg(unix)]
fn set_mode(path: &Path, permissions: Permissions) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(permissions.bits()))
}

#[cfg(windows)]
fn set_mode(_path: &Path, _permissions: Permissions) -> io::Result<()> {
    Ok(())
}

// <llm-prose>
// ReFS sometimes generates no event for a directory rename that at most changes its case
// (a known limit). Renaming `A` to `A` can change the case too.
// </llm-prose>
fn is_unreported_rename(base: &Path, from: &Path, to: &Path) -> bool {
    let at_most_changes_case =
        from.to_string_lossy().eq_ignore_ascii_case(&to.to_string_lossy());
    cfg!(windows) && at_most_changes_case && base.join(from).is_dir()
}

// <llm-prose>
// `root/A` and `root/a` are the same directory on macOS, so this compares
// case-insensitively.
// </llm-prose>
fn is_strictly_below(path: &Path, dir: &Path) -> bool {
    let [path, dir] = [path, dir].map(|path| {
        path.to_str().expect("the test's paths are UTF-8").to_ascii_lowercase()
    });
    path != dir && Path::new(&path).starts_with(&dir)
}

// <llm-prose>
// `out` isn't watched, so renames with it move entries into and out of the root. On
// macOS, `root/A` and `root/a` usually refer to the same file.
// </llm-prose>
pub(crate) const PATHS: &[&str] = &[
    "root/a",
    "root/b",
    "root/c",
    "root/a/a",
    "root/a/b",
    "root/b/a",
    "root/b/b",
    "root/a/a/a",
    "root/a/a/b",
    "root/b/a/a",
    "out/a",
    "out/b",
    "out/a/a",
    "out/a/b",
    "root/A",
    "root/a/B",
];

#[hegel::composite]
fn paths(tc: &TestCase) -> PathBuf {
    PathBuf::from(tc.draw(gs::sampled_from(PATHS)))
}

#[hegel::composite]
pub(crate) fn ops(tc: &TestCase) -> Op {
    let path = || tc.draw(paths());
    match tc.draw(gs::integers::<u8>().max_value(24)) {
        0..=5 => Op::Write(path(), tc.draw(gs::integers::<u8>())),
        6..=10 => Op::Mkdir(path()),
        11..=14 => Op::Remove(path()),
        15..=22 => Op::Rename(path(), path()),
        23 => Op::Symlink(path()),
        _ => {
            let mode = tc.draw(gs::sampled_from(&[0o755, 0o700]));
            Op::Chmod(path(), Permissions::new(mode))
        }
    }
}

// <llm-prose>
// `Op` omits hard links because on Linux and macOS, gander may see a write under a file's
// other names only in a later background check.
// </llm-prose>
#[hegel::test(test_cases = 150 * scale(), suppress_health_check = hegel::HealthCheck::all())]
fn deltas_match_an_independent_walk(tc: TestCase) {
    let batches = tc.draw(gs::vecs(gs::vecs(ops()).max_size(8)).min_size(1).max_size(12));
    let base = test_dir();
    for dir in ["root", "out"] {
        fs::create_dir(base.path().join(dir)).expect("directory created");
    }
    let runtime = runtime();
    let _in_runtime = runtime.enter();
    let gander = runtime.block_on(gander());
    let root = runtime.block_on(gander.watch(base.path().join("root")));
    let mut mirror = Mirror::new(root.expect("root watched"));
    // <llm-prose>
    // Events may miss changes on uncovered paths. On HFS+, gander can't register
    // directories, and on illumos, a new root is always uncovered.
    // </llm-prose>
    let first = runtime.block_on(mirror.root.query(Query::default()));
    let uncovered = first.expect("root is there").uncovered;
    if !uncovered.is_empty() {
        mirror.sync = reliable();
    }
    runtime.block_on(mirror.update()).expect("root is there");
    for batch in batches {
        for op in &batch {
            op.apply(base.path());
        }
        runtime.block_on(mirror.check());
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).expect("the limit is a usize")
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.next(256)).expect("a number below 256 fits in a byte")
    }

    fn path(&mut self) -> PathBuf {
        let mut path = PathBuf::from(if self.next(8) == 0 { "out" } else { "root" });
        for _ in 0..=self.next(4) {
            path.push(["a", "b", "c", "d", "e"][self.next(5)]);
        }
        path
    }

    fn op(&mut self) -> Op {
        match self.next(24) {
            0..=7 => Op::Write(self.path(), self.byte()),
            8..=13 => Op::Mkdir(self.path()),
            14..=16 => Op::Remove(self.path()),
            17..=21 => Op::Rename(self.path(), self.path()),
            22 => Op::Symlink(self.path()),
            _ => {
                let mode = [0o755, 0o700][self.next(2)];
                Op::Chmod(self.path(), Permissions::new(mode))
            }
        }
    }
}

fn missing_setup() -> Option<&'static str> {
    if cfg!(target_os = "illumos") && env::var_os("WATCHGOOSE_TEST_DIR").is_none() {
        return Some("set WATCHGOOSE_TEST_DIR to a directory on ZFS to run this test");
    }
    if volume_misses_deletes() && env::var_os("WATCHGOOSE_TEST_ALL_VOLUMES").is_none() {
        return Some(
            "this test only runs on NTFS. To run it on another volume, set \
             WATCHGOOSE_TEST_ALL_VOLUMES",
        );
    }
    None
}

// <llm-prose>
// On macOS and illumos, an event-based query can miss an earlier change, so `reliable()`
// crawls there. On ReFS, events are enough only because gander reads the volume's change
// journal.
// </llm-prose>
#[test]
fn deltas_match_after_concurrent_changes() {
    check_concurrent_changes(reliable());
}

// <llm-prose>
// Events can be late on macOS, but gander still gets entry names right in registered
// directories. By default, it registers at most a quarter of the process's open-file
// limit, and this tree never exceeds about 800 directories, so we raise the limit to
// 4,096.
// </llm-prose>
#[cfg(target_os = "macos")]
#[test]
fn names_match_after_concurrent_changes() {
    let files = Rlimit { current: Some(4_096), ..getrlimit(Resource::Nofile) };
    setrlimit(Resource::Nofile, files).expect("limit raised");
    check_concurrent_changes(SyncMode::Normal);
}

// <llm-prose>
/// Stops the worker threads even on panic, or `thread::scope` would wait for them
/// forever.
// </llm-prose>
struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn check_concurrent_changes(mode: SyncMode) {
    if let Some(missing) = missing_setup() {
        println!("skipped: {missing}");
        return;
    }
    let base = test_dir();
    for dir in ["root", "out"] {
        fs::create_dir(base.path().join(dir)).expect("directory created");
    }
    let runtime = runtime();
    let _in_runtime = runtime.enter();
    let gander = runtime.block_on(gander());
    let root = runtime.block_on(gander.watch(base.path().join("root")));
    let mut mirror = Mirror::new(root.expect("root watched"));
    mirror.sync = mode;
    if cfg!(target_os = "macos") && mode == SyncMode::Normal {
        let first = runtime.block_on(mirror.root.query(Query::default()));
        let uncovered = first.expect("root is there").uncovered;
        assert_eq!(uncovered, BTreeMap::new(), "gander registers directories here");
    }
    // <llm-prose>
    // Gander must already be watching these directories before a file in them comes and
    // goes.
    // </llm-prose>
    for path in Witness::paths() {
        let path = mirror.root.path().join(path);
        let dir = path.parent().expect("the file is in a directory");
        fs::create_dir_all(dir).expect("directory created");
    }
    runtime.block_on(mirror.update()).expect("root is there");
    let end = Instant::now() + Duration::from_secs(5 * scale());
    // <llm-prose>
    // The fixed default seed makes each thread repeat its changes to help reproduce
    // failures. Set `WATCHGOOSE_TEST_SEED` to try other changes.
    // </llm-prose>
    let seed: u64 = match env::var("WATCHGOOSE_TEST_SEED") {
        Ok(seed) => seed.parse().expect("WATCHGOOSE_TEST_SEED is a number"),
        Err(_) => 0,
    };
    let mut rounds = 0;
    let mut queries = 0;
    let mut seen = 0;
    let changes = AtomicU64::new(0);
    while Instant::now() < end {
        rounds += 1;
        let is_over = AtomicBool::new(false);
        let renames = &RwLock::new(());
        thread::scope(|scope| {
            let end_of_round = SetOnDrop(&is_over);
            for thread in 0..4 {
                let is_over = &is_over;
                let changes = &changes;
                let base = base.path();
                let mut random =
                    Random(0x9E37_79B9_7F4A_7C15 ^ (seed << 32) ^ (rounds * 16 + thread));
                scope.spawn(move || {
                    while !is_over.load(Ordering::Relaxed) {
                        random.op().apply_beside_others(base, renames);
                        changes.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            let (witnesses, finished) = mpsc::channel();
            let (give_back, idle) = mpsc::channel();
            for path in Witness::paths() {
                give_back.send(path).expect("the other end is still here");
            }
            let root = mirror.root.path().to_owned();
            let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ (seed << 32) ^ rounds);
            scope.spawn(move || {
                for path in idle {
                    let witness = Witness::change(&root, path, &mut random);
                    if witnesses.send(witness).is_err() {
                        return;
                    }
                }
            });
            let mut removed = BTreeSet::new();
            for query in 0..(rounds % 12) {
                let marker = Marker::change(&mirror.root, rounds * 100 + query);
                let done: Vec<Witness> = finished.try_iter().collect();
                runtime.block_on(mirror.update()).expect("root is there");
                marker.assert_seen(&mirror);
                // <llm-prose>
                // The previous query may already have reported a witness file as removed
                // if the thread finished with it right before that query ran.
                // </llm-prose>
                match &mirror.removed {
                    Some(paths) => removed.extend(paths.iter().cloned()),
                    None => removed.extend(Witness::paths().map(|path| relative(&path))),
                }
                for witness in done {
                    let is_listed = removed.remove(&relative(&witness.path));
                    witness.assert_seen(&mirror, is_listed);
                    seen += 1;
                    give_back.send(witness.path).expect("the thread waits for paths");
                }
                queries += 1;
            }
            drop((give_back, finished));
            drop(end_of_round);
        });
        runtime.block_on(mirror.update()).expect("root is there");
        queries += 1;
        match mode {
            SyncMode::Normal if cfg!(target_os = "macos") => {
                mirror.assert_names_match_disk();
            }
            SyncMode::Normal | SyncMode::Events | SyncMode::Crawl | SyncMode::None => {
                mirror.assert_matches_disk();
            }
        }
    }
    let changes = changes.into_inner();
    assert!(seen > 0, "some changes finish while the others go on");
    println!(
        "{rounds} quiet points, {queries} queries, {changes} attempted changes, {seen} \
         witnesses"
    );
}

// <llm-prose>
// Tests the real macOS kernel directly, without gander. Whenever a note arrives, the test
// stats that directory, so at the end every directory must still match its last stat.
// </llm-prose>
#[cfg(target_os = "macos")]
#[test]
fn every_concurrent_change_posts_a_note() {
    const EXTRA_DIRS: usize = 600;
    let files = Rlimit { current: Some(4_096), ..getrlimit(Resource::Nofile) };
    setrlimit(Resource::Nofile, files).expect("limit raised");
    let base = test_dir();
    let extra = |index: usize| base.path().join(format!("extra/{index}"));
    for index in 0..EXTRA_DIRS {
        fs::create_dir_all(extra(index)).expect("directory created");
    }
    let mut kqueue = MacKqueue::new().expect("a kqueue is available");
    let mut next_id = 0;
    let mut found = 0;
    let end = Instant::now() + Duration::from_secs(5 * scale());
    let mut seed = 0;
    while Instant::now() < end {
        for dir in ["root", "out", "root/a", "root/b", "root/a/b", "root/b/c", "out/a"] {
            let _ = fs::create_dir(base.path().join(dir));
        }
        let mut dirs = BTreeMap::new();
        for name in walk_dirs(base.path()) {
            let Ok(dir) = open_to_register(&base.path().join(name)) else { continue };
            next_id += 1;
            kqueue.register(RegistrationId(next_id), &dir).expect("directory registered");
            let facts = Facts::of(&dir);
            dirs.insert(RegistrationId(next_id), (dir, facts));
        }
        for _ in 0..5 {
            let writers = AtomicUsize::new(4);
            let renames = &RwLock::new(());
            thread::scope(|scope| {
                for _ in 0..4 {
                    seed += 1;
                    let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed);
                    let base = base.path();
                    let writers = &writers;
                    let extra = &extra;
                    scope.spawn(move || {
                        for step in 0..200 {
                            random.op().apply_beside_others(base, renames);
                            let file = extra(random.next(EXTRA_DIRS)).join("file");
                            if step % 2 == 0 {
                                let _ = fs::write(file, "");
                            } else {
                                let _ = fs::remove_file(file);
                            }
                        }
                        writers.fetch_sub(1, Ordering::Release);
                    });
                }
                while writers.load(Ordering::Acquire) > 0 {
                    found += look_at_noted(&mut kqueue, &mut dirs);
                }
            });
            look_at_noted(&mut kqueue, &mut dirs);
            for (id, (dir, facts)) in &dirs {
                assert_eq!(Facts::of(dir), *facts, "{id:?} has changed without a note");
            }
        }
        for (id, (dir, _)) in &dirs {
            kqueue.unregister(*id, dir);
        }
    }
    println!("{found} notes were read while files were changing");
    assert!(found > 1_000, "{found} notes are enough");
}

#[cfg(target_os = "macos")]
fn look_at_noted(
    kqueue: &mut MacKqueue,
    dirs: &mut BTreeMap<RegistrationId, (Arc<OwnedFd>, Option<Facts>)>,
) -> usize {
    let waiting = kqueue.waiting().expect("the notes can be counted");
    let mut notes = Vec::new();
    let mut read = 0;
    while read < waiting {
        // <llm-prose>
        // `waiting` can be too high if a directory changes while its note is being read,
        // so the loop could otherwise never finish.
        // </llm-prose>
        match kqueue.read_notes(&mut notes).expect("notes are readable") {
            0 => break,
            count => read += count,
        }
    }
    let mut looked_at = 0;
    for note in notes {
        match note {
            Note::Dir { id, .. } => {
                let (dir, facts) =
                    dirs.get_mut(&id).expect("the directory is registered");
                *facts = Facts::of(dir);
                looked_at += 1;
            }
            Note::MountsChanged | Note::Woken => {}
        }
    }
    looked_at
}

#[cfg(target_os = "macos")]
fn walk_dirs(base: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![base.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("nothing changes the tree now") {
            let entry = entry.expect("nothing changes the tree now");
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            }
        }
        found.push(dir);
    }
    found
}

// <llm-prose>
/// Any change to a directory's names or permissions updates at least one of these fields.
// </llm-prose>
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Facts {
    size: u64,
    permissions: Permissions,
    nlink: u64,
    mtime: Timestamp,
    ctime: Timestamp,
}

#[cfg(target_os = "macos")]
impl Facts {
    // <llm-prose>
    /// Returns `None` for a deleted directory, because macOS won't stat one through a
    /// file descriptor opened with `O_EVTONLY`.
    // </llm-prose>
    fn of(dir: &Arc<OwnedFd>) -> Option<Self> {
        let dir = File::from(dir.try_clone().expect("descriptor cloned"));
        let metadata = dir.metadata().ok()?;
        Some(Self {
            size: metadata.size(),
            permissions: Permissions::new(metadata.mode()),
            nlink: metadata.nlink(),
            mtime: Timestamp::from_raw(metadata.mtime(), metadata.mtime_nsec()),
            ctime: Timestamp::from_raw(metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

fn relative(path: &Path) -> RelPath {
    RelPath::new(path.as_os_str().as_encoded_bytes()).expect("path is valid")
}

// <llm-prose>
// The other threads use only the names `a` through `e`, so the test knows the exact state
// to expect under `marker/`.
// </llm-prose>
struct Marker {
    present: PathBuf,
    absent: PathBuf,
    contents: Vec<u8>,
}

impl Marker {
    fn change(root: &WatchedRoot, step: u64) -> Self {
        let at = |path: &Path| root.path().join(path);
        fs::create_dir_all(at(Path::new("marker/deep"))).expect("directory created");
        let contents = step.to_string().into_bytes();
        let file = PathBuf::from("marker/deep/file");
        let other = PathBuf::from("marker/renamed");
        let (from, to) =
            if step.is_multiple_of(2) { (&file, &other) } else { (&other, &file) };
        fs::write(at(from), &contents).expect("file written");
        fs::rename(at(from), at(to)).expect("file renamed");
        Self { present: to.clone(), absent: from.clone(), contents }
    }

    fn assert_seen(&self, mirror: &Mirror) {
        let contents = mirror.contents.get(&relative(&self.present));
        assert_eq!(contents, Some(&self.contents), "{} is fresh", self.present.display());
        assert_eq!(
            mirror.states.get(&relative(&self.absent)),
            None,
            "the old name is gone"
        );
    }
}

// <llm-prose>
/// A completed change from the witness thread. That thread touches this path again only
/// after the query result has been checked.
// </llm-prose>
struct Witness {
    path: PathBuf,
    contents: Option<Vec<u8>>,
}

impl Witness {
    fn paths() -> impl Iterator<Item = PathBuf> {
        (0..64).map(|index| PathBuf::from(format!("witness/{}/{index}", index % 4)))
    }

    fn change(root: &Path, path: PathBuf, random: &mut Random) -> Self {
        let on_disk = root.join(&path);
        let contents = vec![random.byte(); 1 + random.next(3)];
        fs::write(&on_disk, &contents).expect("file written");
        if random.next(3) == 0 {
            fs::remove_file(&on_disk).expect("file removed");
            return Self { path, contents: None };
        }
        Self { path, contents: Some(contents) }
    }

    fn assert_seen(&self, mirror: &Mirror, is_listed_as_removed: bool) {
        let path = relative(&self.path);
        // <llm-prose>
        // On macOS, an event-based query guarantees only the file names. And without an
        // event, gander can't tell that a transient file came and went.
        // </llm-prose>
        let has_every_event =
            mirror.sync == SyncMode::Normal && !cfg!(target_os = "macos");
        match &self.contents {
            Some(contents) if has_every_event || mirror.sync == SyncMode::Crawl => {
                assert_eq!(mirror.contents.get(&path), Some(contents), "{path} is fresh");
            }
            Some(_) => assert!(mirror.states.contains_key(&path), "{path} is there"),
            None => {
                assert_eq!(mirror.states.get(&path), None, "{path} is gone");
                assert!(is_listed_as_removed || !has_every_event, "{path} is listed");
            }
        }
    }
}

struct FilteredCaller {
    filter: Filter,
    clock: Option<Clock>,
    states: BTreeMap<RelPath, PathState>,
}

impl FilteredCaller {
    fn new(filter: Filter) -> Self {
        Self { filter, clock: None, states: BTreeMap::new() }
    }

    async fn update(&mut self, root: &WatchedRoot) {
        let query =
            Query { since: self.clock, filter: self.filter.clone(), ..Query::default() };
        let result = root.query(query).await.expect("query answered");
        self.clock = Some(result.clock);
        let changed = match result.changes {
            Changes::Fresh { files } => {
                self.states.clear();
                files
            }
            Changes::FreshWithoutFiles => panic!("the query asks for the files"),
            Changes::Delta { changed, removed } => {
                for RemovedPath { path, .. } in removed {
                    self.states.remove(&path);
                }
                changed
            }
        };
        self.states.extend(changed.into_iter().map(|file| (file.path, file.state)));
    }
}

#[hegel::test(test_cases = 60 * scale(), suppress_health_check = hegel::HealthCheck::all())]
fn filtered_deltas_fold(tc: TestCase) {
    let dir = test_dir();
    let runtime = runtime();
    let _in_runtime = runtime.enter();
    let root = runtime
        .block_on(async { gander().await.watch(dir.path()).await })
        .expect("root watched");
    let below_a = Filter::Below(RelPath::new(b"a").expect("path is valid"));
    let mut callers = [
        Filter::Kind(FileKind::File),
        Filter::Not(Box::new(Filter::Kind(FileKind::Dir))),
        Filter::AnyOf(vec![Filter::Kind(FileKind::Dir), below_a]),
    ]
    .map(FilteredCaller::new);
    for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(12)) {
        let path = PathBuf::from(tc.draw(gs::sampled_from(&["a", "b", "a/a"])));
        Op::Remove(path.clone()).apply(dir.path());
        match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => {}
            1 => Op::Write(path, 0).apply(dir.path()),
            _ => Op::Mkdir(path).apply(dir.path()),
        }
        runtime.block_on(root.sync(reliable(), None)).expect("the root is there");
        for caller in &mut callers {
            if tc.draw(gs::booleans()) {
                continue;
            }
            runtime.block_on(caller.update(&root));
            let mut newcomer = FilteredCaller::new(caller.filter.clone());
            runtime.block_on(newcomer.update(&root));
            assert_eq!(caller.states, newcomer.states, "{:?}", caller.filter);
        }
    }
}
