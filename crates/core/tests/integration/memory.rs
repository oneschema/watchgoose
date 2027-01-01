// SPDX-License-Identifier: MPL-2.0

use dhat::{Alloc, HeapStats, Profiler};
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};
use watchgoose_core::{
    path::{Name, RelPath},
    stat::{DeviceId, FileId, FileKind, Gid, Ino, Permissions, Stat, Timestamp, Uid},
    store::{Evidence, State, Store},
};

#[global_allocator]
static ALLOCATOR: Alloc = Alloc;

// <llm-prose>
/// dhat allows only one active profiler per process, and `cargo test` runs tests in the
/// same process.
// </llm-prose>
static ONLY_PROFILER: Mutex<()> = Mutex::new(());

const FILES: usize = 100_000;
const FILES_PER_DIR: usize = 50;
// <llm-prose>
// Each file on Windows also carries an 8-byte birth time.
// </llm-prose>
const BYTES_PER_FILE: usize = if cfg!(windows) { 128 } else { 120 };

const FILE: Stat = Stat {
    kind: FileKind::File,
    id: FileId::from_unix(DeviceId(1), Ino(1)),
    size: 1,
    permissions: Permissions::new(0o644),
    uid: Uid(1),
    gid: Gid(1),
    nlink: 1,
    mtime: EARLY,
    ctime: EARLY,
    birth: None,
};
const EARLY: Timestamp = Timestamp { secs: 0, nanos: 0 };
const LATER: Timestamp = Timestamp { secs: 1_000, nanos: 0 };

fn put(store: &mut Store, path: &RelPath, state: State) {
    let id = store.listed(path).expect("the path is listed");
    store.put(id, state, Evidence::Look);
}

fn list(store: &mut Store, path: &RelPath, names: &[String]) -> Vec<RelPath> {
    let stat = Stat { kind: FileKind::Dir, ..FILE };
    put(store, path, State::dir(stat, LATER));
    let names: BTreeSet<Name> = names
        .iter()
        .map(|name| Name::new(name.as_bytes()).expect("the name is valid"))
        .collect();
    let dir = store.listed(path).expect("the path is listed");
    for gone in store.list(dir, &names).gone {
        let mut removal = store.start_removal(gone);
        while store.remove_next(&mut removal).is_some() {}
    }
    names.iter().map(|name| path.join(name)).collect()
}

fn sync(store: &mut Store, tree: &[Vec<String>]) {
    store.advance();
    let dirs = Vec::from_iter((0..tree.len()).map(|index| format!("directory{index}")));
    let dirs = list(store, &RelPath::root(), &dirs);
    // <llm-prose>
    // `list` returns directories in lexicographical order (`directory10` before
    // `directory2`).
    // </llm-prose>
    let mut sorted = Vec::from_iter((0..tree.len()).map(|index| index.to_string()));
    sorted.sort_unstable();
    for (dir, index) in dirs.iter().zip(sorted) {
        let index: usize = index.parse().expect("it was a number");
        for file in list(store, dir, &tree[index]) {
            put(store, &file, State::leaf(FILE, LATER));
        }
    }
}

fn tree(files: usize) -> Vec<Vec<String>> {
    let files = Vec::from_iter((0..files).map(|file| format!("file_name_{file:07}.c")));
    files.chunks(FILES_PER_DIR).map(<[String]>::to_vec).collect()
}

fn prune_tombstones(store: &mut Store, keep: usize) {
    while store.tombstone_count() > keep {
        store.prune_oldest_tombstone();
    }
    store.compact();
}

#[test]
fn a_file_needs_few_bytes() {
    let _only = ONLY_PROFILER.lock().unwrap_or_else(PoisonError::into_inner);
    let tree = tree(FILES);
    let profiler = Profiler::builder().testing().build();
    let mut store = Store::new();
    sync(&mut store, &tree);
    prune_tombstones(&mut store, 0);
    let stats = HeapStats::get();
    drop(profiler);
    assert_eq!(store.live_len(), FILES + FILES / FILES_PER_DIR + 1);
    let peak = stats.max_bytes / FILES;
    assert!(peak <= BYTES_PER_FILE, "the store needed {peak} bytes for each file");
}

#[test]
fn a_snapshot_costs_only_what_changes() {
    const FEW_BYTES: u64 = 100_000;
    let _only = ONLY_PROFILER.lock().unwrap_or_else(PoisonError::into_inner);
    let mut tree = tree(FILES);
    let mut store = Store::new();
    sync(&mut store, &tree);
    let profiler = Profiler::builder().testing().build();
    let snapshot = store.clone();
    let for_snapshot = HeapStats::get().total_bytes;
    store.advance();
    let ids = store.dirs().map(|(path, _)| store.listed(&path).expect("it's listed"));
    let ids: Vec<_> = ids.flat_map(|dir| store.children(dir)).collect();
    let before_look = HeapStats::get();
    for id in ids {
        let state = store.state(id).expect("every path has a state");
        store.put(id, state, Evidence::Look);
    }
    let for_look = HeapStats::get().total_bytes - before_look.total_bytes;
    tree[0][0] = "another_name.c".to_owned();
    let before_change = HeapStats::get();
    let dir = RelPath::new(b"directory0").expect("the path is valid");
    let file = &list(&mut store, &dir, &tree[0])[0];
    put(&mut store, file, State::leaf(FILE, LATER));
    let after_change = HeapStats::get();
    drop(profiler);
    assert_eq!(for_snapshot, 0, "a snapshot allocates nothing");
    assert_eq!(for_look, 0, "looking at unchanged files copies nothing");
    let for_change = after_change.curr_bytes - before_change.curr_bytes;
    let for_change = u64::try_from(for_change).expect("a usize fits");
    assert!(for_change < FEW_BYTES, "one new name took {for_change} bytes");
    drop(snapshot);
}

#[test]
fn memory_doesnt_grow_while_files_come_and_go() {
    const FILES: usize = 10_000;
    const ROUNDS: usize = 100;
    const REPLACED_PER_ROUND: usize = 500;
    const TOMBSTONES: usize = 1_000;
    let _only = ONLY_PROFILER.lock().unwrap_or_else(PoisonError::into_inner);
    let profiler = Profiler::builder().testing().build();
    let mut tree = tree(FILES);
    let mut next_name = FILES;
    let mut store = Store::new();
    sync(&mut store, &tree);
    let mut sizes = Vec::new();
    for round in 0..ROUNDS {
        for index in 0..REPLACED_PER_ROUND {
            let place = (round * 7_919 + index * 104_729) % FILES;
            let name = &mut tree[place / FILES_PER_DIR][place % FILES_PER_DIR];
            *name = format!("file_name_{next_name:07}.c");
            next_name += 1;
        }
        let snapshot = store.clone();
        sync(&mut store, &tree);
        prune_tombstones(&mut store, TOMBSTONES);
        drop(snapshot);
        sizes.push(HeapStats::get().curr_bytes);
    }
    drop(profiler);
    store.check_invariants();
    let halfway = sizes[ROUNDS / 2];
    let most = sizes.iter().copied().max().expect("there was a round");
    assert!(most <= halfway + halfway / 20, "it grew from {halfway} to {most} bytes");
}
