// SPDX-License-Identifier: MPL-2.0

use super::{
    imp::NODES_PER_GROUP,
    nodes::{SLOTS_PER_BLOCK, Status},
    reference::{self, View},
    *,
};
#[cfg(windows)]
use crate::stat::BirthTime;
use crate::{
    errno::Errno,
    path::{Name, RelPath},
    stat::{
        DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat, Timestamp, Uid,
    },
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    iter,
};

// <llm-prose>
// Observing `FILE` at `EARLY` makes a racy state, while observing it at `LATER` doesn't.
// </llm-prose>
const EARLY: Timestamp = Timestamp { secs: 0, nanos: 0 };
const LATER: Timestamp = Timestamp { secs: 1_000, nanos: 0 };
const EACCES: Errno = Errno::from_unix(13);

const FILE: Stat = Stat {
    kind: FileKind::File,
    id: FileId::from_unix(DeviceId(1), Ino(2)),
    size: 0,
    permissions: Permissions::new(0o644),
    uid: Uid(0),
    gid: Gid(0),
    nlink: 1,
    mtime: EARLY,
    ctime: EARLY,
    birth: None,
};
const DIR: Stat = Stat { kind: FileKind::Dir, ..FILE };

fn leaf(size: u64) -> State {
    State::leaf(Stat { size, ..FILE }, LATER)
}

fn with_upper_half(high: u64) -> State {
    let id = FileId { ino_high: InoHigh(high), ..FILE.id };
    State::leaf(Stat { id, ..FILE }, LATER)
}

fn path(path: &str) -> RelPath {
    RelPath::new(path.as_bytes()).expect("path is valid")
}

fn name(name: &str) -> Name {
    Name::new(name.as_bytes()).expect("name is valid")
}

impl Store {
    fn entries(&self) -> BTreeMap<RelPath, (Delta, History)> {
        let entries = self.nodes.iter().filter_map(|(id, node)| {
            let delta = match node.status {
                Status::Present(_) => Delta::Present(self.state(id)?),
                Status::Deleted(last_known) | Status::ListedAgain(last_known) => {
                    Delta::Deleted { last_known: self.last_known(id, last_known) }
                }
                Status::Listed | Status::Structural => return None,
            };
            Some((self.path_of(id), (delta, node.history)))
        });
        entries.collect()
    }

    fn tombstone_paths(&self) -> BTreeSet<(Tick, RelPath)> {
        self.tombstones
            .iter()
            .map(|id| (self.nodes.get(id).history.changed, self.path_of(id)))
            .collect()
    }

    fn put_dir(&mut self, dir: &RelPath, names: &[&str]) {
        let id = self.listed(dir).expect("the directory is listed");
        self.put(id, State::dir(DIR, LATER), Evidence::Look);
        let names = names.iter().map(|text| name(text)).collect();
        for gone in self.list(id, &names).gone {
            self.remove(gone);
        }
    }

    fn put_childless(&mut self, path: &RelPath, state: State) {
        let id = self.listed(path).expect("the path is listed");
        for child in self.children(id) {
            self.remove(child);
        }
        self.put(id, state, Evidence::Look);
    }

    fn remove(&mut self, id: NodeId) -> Vec<Removed> {
        let mut removal = self.start_removal(id);
        let mut removed = Vec::new();
        while let Some(path) = self.remove_next(&mut removal) {
            removed.push(path);
        }
        removed.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        removed
    }

    fn prune_tombstones(&mut self, keep: usize) {
        while self.tombstone_count() > keep {
            self.prune_oldest_tombstone();
        }
        self.compact();
    }

    fn note_transients_below(&mut self, top: &RelPath) {
        let mut pending = self.start_transients(top);
        while self.note_next_transient(&mut pending) {}
    }

    fn remove_path(&mut self, path: &RelPath) {
        let id = self.listed(path).expect("the path is listed");
        self.remove(id);
    }

    fn history(&self, path: &RelPath) -> Option<History> {
        self.entries().get(path).map(|(_, history)| *history)
    }
}

fn snapshot(store: &Store) -> BTreeMap<RelPath, State> {
    store.iter().map(|(path, state, _)| (path, state)).collect()
}

// --- Comparison with the reference ---

impl From<reference::Delta<'_>> for Delta {
    fn from(delta: reference::Delta<'_>) -> Self {
        match delta {
            reference::Delta::Present(node) => Self::Present(node.into()),
            reference::Delta::Deleted { last_known } => {
                Self::Deleted { last_known: last_known.copied() }
            }
        }
    }
}

impl From<&reference::Node> for State {
    fn from(node: &reference::Node) -> Self {
        match node {
            reference::Node::Leaf { stat, is_racy } => {
                Self::Leaf { stat: *stat, is_racy: *is_racy }
            }
            reference::Node::Dir { stat, is_racy, listing } => match listing.error() {
                None => Self::Dir { stat: *stat, is_racy: *is_racy },
                Some(error) => {
                    Self::UnreadableDir { stat: *stat, is_racy: *is_racy, error }
                }
            },
            reference::Node::StatFailed(error) => Self::StatFailed(*error),
        }
    }
}

type Dirs = BTreeSet<(FileId, NodeId, RelPath)>;

#[derive(Debug, Default)]
struct Both {
    store: Store,
    view: View,
    last_change: Tick,
    // <llm-prose>
    /// Paths that `scan` added without a state yet. `check_invariants` fails while any
    /// remain, so `compare` skips it.
    // </llm-prose>
    unseen: BTreeSet<RelPath>,
    // <llm-prose>
    /// The engine keeps directory nodes and looks up their paths later, so the
    /// directories must not change while `DirsVersion` stays the same.
    // </llm-prose>
    dir_ids: Option<(DirsVersion, Dirs)>,
}

impl Both {
    fn put(&mut self, path: &RelPath, state: State, evidence: Evidence) {
        let id = self.store.listed(path).expect("the path is listed");
        let names = self.view.take_children(path).unwrap_or_default();
        let node = match state {
            State::Dir { stat, is_racy } => {
                let listing = reference::Listing::Read(names);
                reference::Node::Dir { stat, is_racy, listing }
            }
            State::Leaf { .. } | State::UnreadableDir { .. } | State::StatFailed(_) => {
                self.remove_children(path, id, names);
                match state {
                    State::Leaf { stat, is_racy } => {
                        reference::Node::Leaf { stat, is_racy }
                    }
                    State::UnreadableDir { stat, is_racy, error } => {
                        let listing = reference::Listing::Failed(error);
                        reference::Node::Dir { stat, is_racy, listing }
                    }
                    State::StatFailed(error) => reference::Node::StatFailed(error),
                    State::Dir { .. } => unreachable!("directories keep their names"),
                }
            }
        };
        let old = self.store.put(id, state, evidence);
        assert_eq!(old, self.view.put(path, node, evidence), "metadata from before");
        self.unseen.remove(path);
    }

    fn remove_children(&mut self, dir: &RelPath, id: NodeId, names: BTreeSet<Name>) {
        let children = self.store.children(id);
        assert_eq!(children.len(), names.len(), "both have the same names");
        for (child, name) in children.into_iter().zip(names) {
            self.remove_node(&dir.join(&name), child);
        }
    }

    fn scan(
        &mut self,
        dir: &RelPath,
        state: State,
        names: &BTreeSet<Name>,
        evidence: Evidence,
    ) {
        let (State::Dir { stat, is_racy }
        | State::Leaf { stat, is_racy }
        | State::UnreadableDir { stat, is_racy, .. }) = state
        else {
            unreachable!("a directory that was read has metadata")
        };
        let id = self.store.listed(dir).expect("the directory is listed");
        let old = self.store.put(id, state, evidence);
        let Listing { added, gone } = self.store.list(id, names);

        let old_names = self.view.take_children(dir).unwrap_or_default();
        let old_gone: Vec<Name> = old_names.difference(names).cloned().collect();
        assert_eq!(gone.len(), old_gone.len(), "the same names are gone");
        for (id, name) in gone.into_iter().zip(old_gone) {
            self.remove_node(&dir.join(&name), id);
        }
        assert!(added.iter().copied().eq(names.difference(&old_names)), "new names");
        let listing = reference::Listing::Read(names.clone());
        let node = reference::Node::Dir { stat, is_racy, listing };
        assert_eq!(old, self.view.put(dir, node, evidence), "metadata from before");
        self.unseen.remove(dir);
        self.unseen.extend(added.into_iter().map(|name| dir.join(name)));
    }

    fn remove(&mut self, path: &RelPath) {
        let id = self.store.listed(path).expect("the path is listed");
        self.remove_node(path, id);
        let (parent, name) = path.split_last().expect("the root isn't removed");
        self.view.unlist(&parent, &name);
    }

    fn remove_node(&mut self, path: &RelPath, id: NodeId) {
        let removed = self.store.remove(id).into_iter();
        let removed: Vec<_> =
            removed.map(|Removed { path, stat }| (path, stat)).collect();
        let mut expected = self.view.remove_subtree(path);
        for unseen in self.unseen.extract_if(.., |unseen| unseen.is_at_or_below(path)) {
            self.view.note_transient(&unseen);
            expected.push((unseen, None));
        }
        expected.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(removed, expected, "removed paths");
    }

    fn note_transient(&mut self, path: &RelPath) {
        self.store.note_transient(path);
        self.view.note_transient(path);
    }

    fn note_transients_below(&mut self, top: &RelPath) {
        self.store.note_transients_below(top);
        self.view.note_transients_below(top);
    }

    fn advance(&mut self) {
        self.store.advance();
        self.view.advance();
    }

    fn announce_doubts(&mut self) {
        for node in self.store.doubted_nodes() {
            self.store.announce_doubt(node);
        }
        self.view.announce_doubts();
    }

    fn prune(&mut self, keep: usize) {
        let before = self.store.tombstone_paths();
        self.store.prune_tombstones(keep);
        let left = self.store.tombstone_paths();
        assert_eq!(left.len(), before.len().min(keep), "as many as asked for are left");
        self.view.prune_tombstones(before.difference(&left).cloned().collect());
    }

    fn compare(&mut self) {
        let Self { store, view, last_change, unseen, dir_ids } = self;
        store.check_consistency();
        let ids: Dirs =
            store.dir_nodes().map(|(id, node)| (id, node, store.path_of(node))).collect();
        if let Some((version, old)) = dir_ids
            && *version == store.dirs_version()
        {
            assert_eq!(*old, ids, "the same version means the same directories");
        }
        *dir_ids = Some((store.dirs_version(), ids));
        if unseen.is_empty() {
            store.check_invariants();
        }
        assert_eq!(store.now(), view.now());
        assert_eq!(store.live_len(), view.live_len());
        assert_eq!(store.forgotten_through, view.pruned_through());
        // <llm-prose>
        // Pruning a deletion doesn't lower `Store::last_change`, so we keep the highest
        // `view.last_change()`.
        // </llm-prose>
        *last_change = view.last_change().max(*last_change);
        assert_eq!(store.last_change(), *last_change);
        assert_eq!(store.last_news(), view.last_news());

        let entries: BTreeMap<_, _> = view
            .entries()
            .map(|(path, delta, history)| (path.clone(), (delta.into(), history)))
            .collect();
        assert_eq!(store.entries(), entries);
        let exist = view
            .iter()
            .map(|(path, node, history)| (path.clone(), State::from(node), history));
        assert!(store.iter().eq(exist), "both have the same paths in the same order");
        for path in entries.keys().chain(&*unseen) {
            assert_eq!(store.get(path), view.get(path).map(State::from), "{path:?}");
            let names: Option<BTreeSet<Name>> = store.names(path).map(Iterator::collect);
            assert_eq!(names.as_ref(), view.children(path), "names in {path:?}");
        }

        let pruned_below: BTreeSet<RelPath> = store
            .unreadable
            .iter()
            .filter(|(_, unreadable)| unreadable.has_pruned)
            .map(|(id, _)| store.path_of(id))
            .collect();
        assert_eq!(&pruned_below, view.pruned_below());

        for tick in (0..=store.now().0 + 1).map(Tick) {
            let ours = store.since(tick).map(|deltas| {
                let mut deltas: Vec<_> = deltas.collect();
                deltas.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                deltas
            });
            let theirs = view.since(tick).map(|deltas| {
                let mut deltas: Vec<_> = deltas
                    .map(|(path, delta, history)| (path.clone(), delta.into(), history))
                    .collect();
                deltas.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                deltas
            });
            assert_eq!(ours, theirs, "since {tick:?}");
            for path in entries.keys() {
                let record = store.record(path).expect("the store has the path");
                let is_news = record.is_news_since(tick);
                assert_eq!(is_news, view.is_news_since(path, tick), "{path:?}, {tick:?}");
            }
        }
    }
}

const NAMES: [&str; 6] = ["a", "ab", "abc", "a.", "b", "\u{e9}"];
const MAX_DEPTH: usize = 4;

#[hegel::composite]
fn stats(tc: &TestCase, kind: FileKind) -> Stat {
    let number = || gs::sampled_from(vec![1, 2, u64::from(u32::MAX), u64::MAX]);
    let small = || gs::sampled_from(vec![0, 1, u32::MAX]);
    let time = || gs::sampled_from(vec![(0, 0), (-1, 999_999_999), (i64::MIN, 1)]);
    // <llm-prose>
    // We vary only `size` most of the time, so `put` often sees unchanged metadata.
    // </llm-prose>
    if tc.draw(gs::integers::<u8>().max_value(3)) != 0 {
        return Stat { kind, size: tc.draw(gs::integers::<u64>().max_value(1)), ..FILE };
    }
    let (mtime_secs, mtime_nanos) = tc.draw(time());
    let (ctime_secs, ctime_nanos) = tc.draw(time());
    Stat {
        kind,
        id: FileId {
            dev: DeviceId(tc.draw(number())),
            ino: Ino(tc.draw(number())),
            ino_high: InoHigh(tc.draw(gs::sampled_from(vec![0, 0, 1, u64::MAX]))),
        },
        size: tc.draw(number()),
        permissions: Permissions::new(tc.draw(small())),
        uid: Uid(tc.draw(small())),
        gid: Gid(tc.draw(small())),
        nlink: tc.draw(number()),
        mtime: Timestamp { secs: mtime_secs, nanos: mtime_nanos },
        ctime: Timestamp { secs: ctime_secs, nanos: ctime_nanos },
        #[cfg(windows)]
        birth: BirthTime::from_windows(tc.draw(gs::sampled_from(vec![
            0,
            0,
            1,
            i64::MAX,
        ]))),
        #[cfg(not(windows))]
        birth: None,
    }
}

#[hegel::composite]
fn evidence(tc: &TestCase) -> Evidence {
    tc.draw(gs::sampled_from(vec![Evidence::Look, Evidence::Names, Evidence::Event]))
}

#[hegel::composite]
fn childless_states(tc: &TestCase) -> State {
    let observed = tc.draw(gs::sampled_from(vec![LATER, EARLY]));
    let error = Errno::from_unix(tc.draw(gs::sampled_from(vec![5, 13])));
    match tc.draw(gs::integers::<u8>().max_value(4)) {
        0 => State::leaf(tc.draw(stats(FileKind::Symlink)), observed),
        1 | 2 => State::leaf(tc.draw(stats(FileKind::File)), observed),
        3 => State::unreadable_dir(tc.draw(stats(FileKind::Dir)), observed, error),
        _ => State::StatFailed(error),
    }
}

#[hegel::composite]
fn dir_states(tc: &TestCase) -> State {
    let observed = tc.draw(gs::sampled_from(vec![LATER, EARLY]));
    State::dir(tc.draw(stats(FileKind::Dir)), observed)
}

fn step(tc: &TestCase, both: &mut Both, max_names: usize) {
    let unseen: Vec<RelPath> = both.unseen.iter().cloned().collect();
    let mut listed: Vec<RelPath> = both.store.iter().map(|(path, ..)| path).collect();
    listed.extend(unseen.iter().cloned());
    if listed.is_empty() {
        listed.push(RelPath::root());
    }
    let any = gs::sampled_from(listed);
    let path = if !unseen.is_empty() && tc.draw(gs::booleans()) {
        tc.draw(gs::sampled_from(unseen))
    } else {
        tc.draw(any)
    };
    match tc.draw(gs::integers::<u8>().max_value(16)) {
        0..=2 => both.advance(),
        15 => both.announce_doubts(),
        3..=6 if path.components().count() < MAX_DEPTH => {
            let mut names: BTreeSet<Name> = NAMES
                .iter()
                .filter(|_| tc.draw(gs::booleans()))
                .map(|n| name(n))
                .collect();
            let many = tc.draw(gs::integers::<usize>().max_value(max_names));
            names.extend((0..many).map(|index| name(&format!("n{index}"))));
            both.scan(&path, tc.draw(dir_states()), &names, tc.draw(evidence()));
        }
        3..=8 => both.put(&path, tc.draw(childless_states()), tc.draw(evidence())),
        9 => {
            // <llm-prose>
            // Updating a directory without calling `list` must leave its existing names
            // intact.
            // </llm-prose>
            if both.store.names(&path).is_some() {
                both.put(&path, tc.draw(dir_states()), tc.draw(evidence()));
            }
        }
        10 | 11 => {
            if !path.is_root() {
                both.remove(&path);
            }
        }
        12 => {
            let mut gone = path;
            for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(2)) {
                gone = gone.join(&name(tc.draw(gs::sampled_from(NAMES.to_vec()))));
            }
            if both.store.listed(&gone).is_none() {
                both.note_transient(&gone);
            }
        }
        13 => both.note_transients_below(&path),
        _ => both.prune(tc.draw(gs::integers::<usize>().max_value(4))),
    }
}

#[hegel::test(test_cases = 20_000)]
fn matches_the_reference(tc: TestCase) {
    let mut both = Both::default();
    both.advance();
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(40)) {
        step(&tc, &mut both, 0);
        both.compare();
    }
}

#[hegel::test(test_cases = 300)]
fn matches_the_reference_with_large_directories(tc: TestCase) {
    let mut both = Both::default();
    both.advance();
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(25)) {
        step(&tc, &mut both, 2 * NODES_PER_GROUP);
        both.compare();
    }
}

// --- Snapshots ---

// <llm-prose>
/// Comparing `Debug` strings checks every private field and shares nothing with `Store`.
// </llm-prose>
#[derive(Debug)]
struct Snapshot {
    store: Store,
    contents: String,
}

impl Snapshot {
    fn new(store: &Store) -> Self {
        Self { store: store.clone(), contents: format!("{store:?}") }
    }

    fn check(&self) {
        assert_eq!(format!("{:?}", self.store), self.contents);
    }
}

#[hegel::test(test_cases = 1_000)]
fn snapshots_never_change(tc: TestCase) {
    const MAX_SNAPSHOTS: usize = 3;
    let mut both = Both::default();
    both.advance();
    let mut snapshots = Vec::new();
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(40)) {
        match tc.draw(gs::integers::<u8>().max_value(5)) {
            0 if snapshots.len() < MAX_SNAPSHOTS => {
                snapshots.push(Snapshot::new(&both.store));
            }
            0 | 1 if !snapshots.is_empty() => {
                let last = snapshots.len() - 1;
                let dropped = tc.draw(gs::integers::<usize>().max_value(last));
                snapshots.swap_remove(dropped);
            }
            _ => step(&tc, &mut both, 2 * NODES_PER_GROUP),
        }
        for snapshot in &snapshots {
            snapshot.check();
        }
    }
    both.store.check_consistency();
    for snapshot in &snapshots {
        snapshot.store.check_consistency();
    }
}

// --- History ---

const DIRS: [&str; 2] = ["a", "a/b"];
const PATHS: [&str; 5] = ["a", "a/b", "a/b/c", "a/d", "e"];

struct Tree {
    store: Store,
    exists: BTreeSet<&'static str>,
    unreadable: BTreeSet<&'static str>,
}

impl Tree {
    fn scan(&mut self, top: &RelPath) {
        if self.store.listed(top).is_none() {
            return;
        }
        let candidates = PATHS.into_iter().filter(|candidate| {
            path(candidate).parent().as_ref() == Some(top)
                && self.exists.contains(candidate)
        });
        let children: Vec<&str> = candidates.collect();
        let names: Vec<&str> = children
            .iter()
            .map(|child| child.rsplit('/').next().expect("a path has a name"))
            .collect();
        self.store.put_dir(top, &names);
        for child in children {
            if !DIRS.contains(&child) {
                self.store.put_childless(&path(child), leaf(1));
            } else if self.unreadable.contains(child) {
                let state = State::unreadable_dir(DIR, LATER, EACCES);
                self.store.put_childless(&path(child), state);
            } else {
                self.scan(&path(child));
            }
        }
    }
}

#[hegel::test(test_cases = 20_000)]
fn callers_hear_what_became_of_unreachable_paths(tc: TestCase) {
    #[derive(Default)]
    struct Caller {
        clock: Tick,
        known: BTreeMap<RelPath, State>,
        unreachable: BTreeSet<RelPath>,
    }
    let mut tree = Tree {
        store: Store::new(),
        exists: BTreeSet::new(),
        unreadable: BTreeSet::new(),
    };
    let mut callers: [Caller; 3] = Default::default();
    let toggle = |set: &mut BTreeSet<&'static str>, path| {
        if !set.remove(path) {
            set.insert(path);
        }
    };
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(25)) {
        tree.store.advance();
        for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(2)) {
            if tc.draw(gs::integers::<u8>().max_value(2)) == 2 {
                toggle(&mut tree.unreadable, tc.draw(gs::sampled_from(DIRS.to_vec())));
            } else {
                toggle(&mut tree.exists, tc.draw(gs::sampled_from(PATHS.to_vec())));
            }
            tree.scan(&RelPath::root());
        }
        tree.store.prune_tombstones(tc.draw(gs::integers::<usize>().max_value(4)));
        tree.store.check_invariants();
        for caller in &mut callers {
            if tc.draw(gs::booleans()) {
                continue;
            }
            match tree.store.since(caller.clock) {
                None => {
                    caller.known = snapshot(&tree.store);
                    caller.unreachable.clear();
                }
                Some(deltas) => {
                    for (path, delta, _) in deltas {
                        caller.known.remove(&path);
                        caller.unreachable.remove(&path);
                        match delta {
                            Delta::Present(state) => {
                                caller.known.insert(path, state);
                            }
                            Delta::Deleted { .. } if tree.store.is_unreachable(&path) => {
                                caller.unreachable.insert(path);
                            }
                            Delta::Deleted { .. } => {}
                        }
                    }
                }
            }
            caller.clock = tree.store.now();
            assert_eq!(caller.known, snapshot(&tree.store));
            for path in &caller.unreachable {
                assert!(
                    tree.store.is_unreachable(path),
                    "nobody said what became of {path:?}"
                );
            }
        }
    }
}

#[hegel::test(test_cases = 3000)]
fn deltas_fold_from_every_earlier_tick(tc: TestCase) {
    let mut both = Both::default();
    let mut history = vec![(both.store.now(), snapshot(&both.store))];
    both.advance();
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(60)) {
        let before = both.store.now();
        let state_before = snapshot(&both.store);
        step(&tc, &mut both, 0);
        let store = &both.store;
        if store.now() != before {
            history.push((before, state_before));
        }
        let current = snapshot(store);
        for (tick, old) in &history {
            let Some(deltas) = store.since(*tick) else {
                assert!(*tick < store.forgotten_through);
                continue;
            };
            let mut folded = old.clone();
            for (path, delta, _) in deltas {
                match delta {
                    Delta::Present(state) => {
                        folded.insert(path, state);
                    }
                    Delta::Deleted { .. } => {
                        folded.remove(&path);
                    }
                }
            }
            assert_eq!(visible(&folded), visible(&current));
        }
    }
}

// <llm-prose>
// `put` can set `is_racy` without counting as a change, so `visible` omits it.
// </llm-prose>
fn visible(
    states: &BTreeMap<RelPath, State>,
) -> BTreeMap<&RelPath, (Option<&Stat>, Option<Errno>)> {
    states.iter().map(|(path, state)| (path, (state.stat(), state.error()))).collect()
}

// <llm-prose>
// Removing `other` creates a newer tombstone, which makes `prune_tombstones(1)` drop the
// tombstone for `dir/file`.
// </llm-prose>
#[test]
fn unreachable_paths_are_settled_even_if_they_were_pruned() {
    for (is_pruned, is_removed) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let mut store = Store::new();
        store.advance();
        store.put_dir(&RelPath::root(), &["dir", "other"]);
        store.put_dir(&path("dir"), &["file"]);
        store.put_childless(&path("dir/file"), leaf(1));
        store.put_childless(&path("other"), leaf(1));
        store.advance();
        let unreadable = State::unreadable_dir(DIR, LATER, EACCES);
        store.put_childless(&path("dir"), unreadable);
        let told = store.now();
        store.advance();
        store.remove_path(&path("other"));
        store.prune_tombstones(if is_pruned { 1 } else { 2 });
        assert!(store.since(told).is_some(), "this caller has heard about the file");

        store.advance();
        if is_removed {
            store.remove_path(&path("dir"));
        } else {
            store.put_dir(&path("dir"), &[]);
        }
        let hears_about_file = store
            .since(told)
            .map(|mut deltas| deltas.any(|(changed, ..)| changed == path("dir/file")));
        let expected = if is_pruned { None } else { Some(true) };
        assert_eq!(hears_about_file, expected, "removed: {is_removed}");
    }
}

#[test]
fn an_unreadable_directory_is_found_above_a_deleted_one() {
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["a"]);
    store.put_dir(&path("a"), &["b"]);
    store.put_dir(&path("a/b"), &["c"]);
    store.put_childless(&path("a/b/c"), leaf(1));
    store.advance();
    store.remove_path(&path("a/b/c"));
    store.advance();
    store.put_childless(&path("a"), State::unreadable_dir(DIR, LATER, EACCES));
    let told = store.now();
    store.advance();
    store.prune_tombstones(1);
    assert!(store.since(told).is_some(), "nothing new has happened");
    store.advance();
    store.put_dir(&path("a"), &[]);
    assert!(store.since(told).is_none(), "nothing can say what became of a/b/c");
}

#[cfg(windows)]
#[test]
fn a_birth_time_is_kept_and_its_change_is_a_change() {
    let born = |file_time| {
        State::leaf(Stat { birth: BirthTime::from_windows(file_time), ..FILE }, LATER)
    };
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["a", "b"]);
    store.put_childless(&path("a"), born(1));
    store.put_childless(&path("b"), born(0));
    assert_eq!(store.get(&path("a")), Some(born(1)));
    assert_eq!(store.get(&path("b")), Some(born(0)));

    let before = store.now();
    store.advance();
    store.put_childless(&path("a"), born(2));
    assert_eq!(store.get(&path("a")), Some(born(2)));
    assert_eq!(store.last_change(), store.now());
    assert_ne!(store.last_change(), before);
}

#[test]
fn the_upper_half_of_a_file_id_is_kept_while_the_path_has_it() {
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["a", "b"]);
    store.put_childless(&path("a"), with_upper_half(7));
    store.put_childless(&path("b"), with_upper_half(8));
    assert_eq!(store.get(&path("a")), Some(with_upper_half(7)));
    assert_eq!(store.get(&path("b")), Some(with_upper_half(8)));
    let found: Vec<_> = store.leaves_with_ids(|id| id.ino_high == InoHigh(8)).collect();
    assert_eq!(found, [(FileId { ino_high: InoHigh(8), ..FILE.id }, path("b"))]);
    assert_eq!(store.metadata.nodes_with_high_inos().count(), 2);

    store.advance();
    store.put_childless(&path("a"), with_upper_half(0));
    store.remove_path(&path("b"));
    store.prune_tombstones(0);
    assert_eq!(store.get(&path("a")), Some(with_upper_half(0)));
    assert_eq!(store.metadata.nodes_with_high_inos().count(), 0);
    store.check_invariants();
}

#[test]
fn a_racy_file_counts_as_changed_when_looked_at_again() {
    let mut store = Store::new();
    store.advance();
    let root = RelPath::root();
    store.put_childless(&root, State::leaf(FILE, EARLY));
    let first = store.now();

    store.advance();
    store.put_childless(&root, leaf(0));
    let second = store.now();
    assert_eq!(store.since(first).expect("tick is known").count(), 1);

    store.advance();
    store.put_childless(&root, leaf(0));
    let record = store.record(&root).expect("the store has the path");
    assert_eq!(record.changed().tick, second);
    let since_now =
        |store: &Store| store.since(store.now()).expect("tick is known").count();
    assert_eq!(since_now(&store), 1, "the doubt is still there");
    store.announce_doubt(NodeId::ROOT);
    assert_eq!(since_now(&store), 0);
}

#[test]
fn a_failed_stat_keeps_the_creation_tick() {
    let mut store = Store::new();
    store.advance();
    let root = RelPath::root();
    store.put_childless(&root, leaf(1));
    let created = store.now();
    for state in [State::StatFailed(Errno::from_unix(5)), leaf(1)] {
        store.advance();
        store.put_childless(&root, state);
        let changed = store.now();
        assert_eq!(store.history(&root), Some(History { created, changed }));
    }
}

#[test]
fn a_replaced_or_recreated_path_starts_a_new_history() {
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["a"]);
    store.put_childless(&path("a"), leaf(1));
    let symlink = Stat { kind: FileKind::Symlink, ..FILE };

    store.advance();
    store.put_childless(&path("a"), State::leaf(symlink, LATER));
    let replaced = store.now();
    let new = History { created: replaced, changed: replaced };
    assert_eq!(store.history(&path("a")), Some(new));

    store.advance();
    store.remove_path(&path("a"));
    let removed = History { created: replaced, changed: store.now() };
    let deltas: Vec<_> = store.since(replaced).expect("tick is known").collect();
    let deleted = Delta::Deleted { last_known: Some(symlink) };
    assert_eq!(deltas, [(path("a"), deleted, removed)]);

    store.advance();
    store.put_dir(&RelPath::root(), &["a"]);
    store.put_childless(&path("a"), leaf(1));
    let new = History { created: store.now(), changed: store.now() };
    assert_eq!(store.history(&path("a")), Some(new));
}

// --- Memory ---

#[test]
fn space_of_forgotten_paths_is_used_again() {
    let mut store = Store::new();
    let first = Vec::from_iter((0..1_000).map(|index| format!("first{index}")));
    let second = Vec::from_iter((0..1_000).map(|index| format!("other{index}")));
    let mut sizes = BTreeSet::new();
    for names in [&first, &second, &first, &second] {
        store.advance();
        let names = Vec::from_iter(names.iter().map(String::as_str));
        store.put_dir(&RelPath::root(), &names);
        for name in names {
            store.put_childless(&path(name), leaf(1));
        }
        store.prune_tombstones(0);
        store.check_invariants();
        sizes.insert(store.nodes.slot_count());
    }
    // <llm-prose>
    // The store needs 2,001 slots (2,004 in whole blocks), and the count can stay there
    // because only trailing empty blocks are freed.
    // </llm-prose>
    assert_eq!(sizes, BTreeSet::from([1_004, 2_004]));
}

#[derive(Debug, PartialEq, Eq)]
struct Sizes {
    slots: usize,
    index_chunks: usize,
    tombstone_chunks: usize,
    groups: usize,
}

impl Store {
    fn sizes(&self) -> Sizes {
        let groups = [
            self.newest.len(),
            self.earlier.group_count(),
            self.deleted_at.group_count(),
            self.unreadable.group_count(),
        ];
        Sizes {
            slots: self.nodes.slot_count(),
            index_chunks: self.by_name.chunk_count(),
            tombstone_chunks: self.tombstones.chunk_count(),
            groups: groups.into_iter().max().expect("there are several tables"),
        }
    }
}

#[hegel::test(test_cases = 200)]
fn sizes_stay_bounded_while_files_come_and_go(tc: TestCase) {
    const MAX_NAMES: usize = 200;
    const ROUNDS: usize = 60;
    let dirs = ["a", "b", "c"];
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &dirs);
    for dir in dirs {
        store.put_dir(&path(dir), &[]);
    }
    let mut most_nodes = store.nodes.iter().count();
    let mut snapshots = VecDeque::new();
    for _ in 0..ROUNDS {
        store.advance();
        let dir = path(tc.draw(gs::sampled_from(dirs.to_vec())));
        let first = tc.draw(gs::integers::<usize>().max_value(MAX_NAMES));
        let len = tc.draw(gs::integers::<usize>().max_value(MAX_NAMES));
        let names =
            (first..first + len).map(|index| name(&format!("f{index}"))).collect();
        let id = store.listed(&dir).expect("the directory is listed");
        let Listing { gone, .. } = store.list(id, &names);
        most_nodes = most_nodes.max(store.nodes.iter().count());
        for gone in gone {
            store.remove(gone);
        }
        let error = Errno::from_unix(tc.draw(gs::sampled_from(vec![5, 13])));
        for child in store.children(id) {
            let state =
                if tc.draw(gs::booleans()) { leaf(1) } else { State::StatFailed(error) };
            store.put(child, state, Evidence::Event);
        }
        store.prune_tombstones(tc.draw(gs::integers::<usize>().max_value(MAX_NAMES)));
        store.check_invariants();
        if tc.draw(gs::booleans()) {
            snapshots.push_back(store.clone());
        }
        if snapshots.len() > 2 {
            snapshots.pop_front();
        }

        // <llm-prose>
        // Free slots are reused before allocating a new block, and neighboring chunks
        // together are more than half full.
        // </llm-prose>
        let most_slots = most_nodes.next_multiple_of(SLOTS_PER_BLOCK);
        let most_chunks = |len: usize| 4 * len / index::CHUNK_LEN + 1;
        let sizes = store.sizes();
        let is_bounded = sizes.slots <= most_slots
            && sizes.index_chunks <= most_chunks(store.by_name.len())
            && sizes.tombstone_chunks <= most_chunks(store.tombstones.len())
            && sizes.groups <= most_slots.div_ceil(NODES_PER_GROUP);
        assert!(is_bounded, "{sizes:?} for at most {most_nodes} nodes");
    }
}

// --- Records ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    File { size: u64 },
    Symlink,
    FailsToStat,
    Dir { is_readable: bool },
}

struct Remembered {
    store: Store,
    transient: BTreeSet<RelPath>,
    hidden: BTreeSet<&'static str>,
    items: BTreeMap<&'static str, Item>,
    snapshots: BTreeMap<Tick, BTreeMap<RelPath, Item>>,
    changes: BTreeMap<RelPath, BTreeSet<Tick>>,
    unreadable: BTreeSet<RelPath>,
}

impl Remembered {
    fn new(hidden: BTreeSet<&'static str>, with_contents: bool) -> Self {
        let rule = hidden.clone();
        let hidden_paths = HiddenPaths::new(move |path| {
            let mut ancestors = iter::successors(Some(path.clone()), RelPath::parent);
            let hides = |path: &RelPath| {
                rule.iter().any(|hidden| hidden.as_bytes() == path.as_bytes())
            };
            if with_contents && ancestors.any(|path| hides(&path)) {
                Visibility::HiddenWithContents
            } else if !with_contents && hides(path) {
                Visibility::Hidden
            } else {
                Visibility::Reported
            }
        });
        Self {
            store: Store::with_hidden(Some(hidden_paths)),
            hidden: PATHS
                .into_iter()
                .filter(|candidate| {
                    hidden.iter().any(|hidden| {
                        *candidate == *hidden
                            || (with_contents
                                && path(candidate).is_at_or_below(&path(hidden)))
                    })
                })
                .collect(),
            transient: BTreeSet::new(),
            items: BTreeMap::new(),
            snapshots: BTreeMap::from([(Tick(0), BTreeMap::new())]),
            changes: BTreeMap::new(),
            unreadable: BTreeSet::new(),
        }
    }

    fn scan(&mut self, top: &RelPath, evidence: Evidence) {
        let children = self
            .items
            .iter()
            .filter(|(child, _)| path(child).parent().as_ref() == Some(top));
        let children: Vec<(&'static str, Item)> =
            children.map(|(path, item)| (*path, *item)).collect();
        let names: Vec<&str> = children
            .iter()
            .map(|(child, _)| child.rsplit('/').next().expect("a path has a name"))
            .collect();
        self.store.put_dir(top, &names);
        for (child, item) in children {
            let child = path(child);
            let state = match item {
                Item::File { size } => leaf(size),
                Item::Symlink => {
                    State::leaf(Stat { kind: FileKind::Symlink, ..FILE }, LATER)
                }
                Item::FailsToStat => State::StatFailed(EACCES),
                Item::Dir { is_readable: false } => {
                    State::unreadable_dir(DIR, LATER, EACCES)
                }
                Item::Dir { is_readable: true } => {
                    self.scan(&child, evidence);
                    continue;
                }
            };
            if state.error().is_some() {
                self.unreadable.insert(child.clone());
            }
            let id = self.store.listed(&child).expect("the path is listed");
            for below in self.store.children(id) {
                self.store.remove(below);
            }
            self.store.put(id, state, evidence);
        }
    }

    fn note_transients(&mut self, top: &'static str) {
        let below: Vec<RelPath> = self
            .store
            .tombstone_paths()
            .into_iter()
            .map(|(_, below)| below)
            .filter(|below| *below != path(top) && below.is_at_or_below(&path(top)))
            .collect();
        self.store.note_transients_below(&path(top));
        self.transient.extend(below);
        if self.store.listed(&path(top)).is_none() {
            self.store.note_transient(&path(top));
            if !self.hidden.contains(top) {
                self.transient.insert(path(top));
            }
        }
    }

    fn visible_items(&self) -> BTreeMap<RelPath, Item> {
        let is_reachable = |child: &RelPath| {
            child.ancestors().filter(|ancestor| !ancestor.is_root()).all(|ancestor| {
                let ancestor = str::from_utf8(ancestor.as_bytes())
                    .expect("the test's paths are UTF-8");
                self.items.get(ancestor) == Some(&Item::Dir { is_readable: true })
            })
        };
        let visible = self.items.iter().filter(|(path, _)| !self.hidden.contains(*path));
        visible
            .map(|(child, item)| (path(child), *item))
            .filter(|(child, _)| is_reachable(child))
            .collect()
    }

    fn finish_tick(&mut self, secs: i64, keep: usize) {
        let now = self.store.now();
        self.store.record_time(UnixTime(secs));
        for (path, record) in self.store.records_since(Tick(now.0 - 1), Doubts::Include) {
            assert_eq!(record.changed(), Stamp { tick: now, found_by: UnixTime(secs) });
            self.transient.remove(&path);
            self.changes.entry(path).or_default().insert(now);
        }
        assert_eq!(self.transient, BTreeSet::new(), "these paths are reported");
        self.store.prune_tombstones(keep);
        self.store.check_invariants();
        self.snapshots.insert(now, self.visible_items());
    }

    fn check(&self) {
        let Self { store, snapshots, changes, .. } = self;
        let root = RelPath::root();
        let now = &snapshots[&store.now()];
        let mut existing = store.records(&root, Which::Existing);
        let mut found = Vec::new();
        while let Some((path, record)) = existing.next() {
            assert!(record.exists());
            found.push(path.to_path());
        }
        found.retain(|path| !path.is_root());
        assert!(found.iter().eq(now.keys()), "{found:?} and {now:?}");
        for which in [Which::Existing, Which::Everything] {
            let walk = |skipped: Option<&RelPath>| {
                let mut records = store.records(&root, which);
                let mut found = Vec::new();
                while let Some((path, _)) = records.next() {
                    let path = path.to_path();
                    let is_skipped = Some(&path) == skipped;
                    found.push(path);
                    if is_skipped {
                        records.skip_contents();
                    }
                }
                found
            };
            let all = walk(None);
            for skipped in &all {
                let is_left =
                    |path: &&RelPath| *path == skipped || !path.is_at_or_below(skipped);
                let expected: Vec<RelPath> =
                    all.iter().filter(is_left).cloned().collect();
                assert_eq!(walk(Some(skipped)), expected, "without {skipped:?}");
            }
        }
        assert_eq!(
            store.live_len(),
            now.len() + 1,
            "hidden paths don't count, and the root does"
        );

        let forgotten = store.forgotten().through.tick;
        for (tick, _) in snapshots.range(..forgotten) {
            for (path, record) in store.records_since(*tick, Doubts::Include) {
                assert_eq!(record.at(*tick), Past::Unknown { kind: None }, "{path:?}");
                assert!(record.may_have_changed_between(*tick, store.now()), "{path:?}");
            }
        }
        for (tick, before) in snapshots.range(forgotten..) {
            let records = store.records_since(*tick, Doubts::Include);
            let order = |path: &RelPath, record: &Record<'_>| {
                (record.changed().tick, path.clone())
            };
            assert!(
                records.windows(2).all(|pair| {
                    order(&pair[0].0, &pair[0].1) > order(&pair[1].0, &pair[1].1)
                }),
                "the latest changes come first"
            );
            let mut unsorted: Vec<RelPath> = store
                .unsorted_records_since(*tick, Doubts::Include)
                .map(Record::path)
                .collect();
            unsorted.sort_unstable();
            let mut sorted: Vec<RelPath> =
                records.iter().map(|(path, _)| path.clone()).collect();
            sorted.sort_unstable();
            assert_eq!(unsorted, sorted, "both have the same records");
            let records: BTreeMap<_, _> =
                records.into_iter().filter(|(path, _)| !path.is_root()).collect();
            for path in before.keys().chain(now.keys()) {
                if before.get(path) != now.get(path) {
                    assert!(records.contains_key(path), "{path:?} since {tick:?}");
                }
            }
            for (path, record) in &records {
                assert_eq!(record.exists(), now.contains_key(path), "{path:?}");
                let existed_since =
                    snapshots.range(tick..).any(|(_, items)| items.contains_key(path));
                // <llm-prose>
                // A path that came and went within one tick after `tick` isn't in any
                // snapshot, and a deletion is reported again once a directory above it
                // becomes readable again or is gone.
                // </llm-prose>
                let came_and_went = record.created() == record.changed();
                let was_unreachable = self.was_unreachable(path);
                assert!(
                    existed_since || came_and_went || was_unreachable,
                    "{path:?} was already deleted at {tick:?}"
                );
                self.check_past(path, *record, *tick, before.get(path));
                for (through, _) in snapshots.range(Tick(tick.0 + 1)..) {
                    let between = changes[path].range(Tick(tick.0 + 1)..=*through);
                    let has_changed = between.count() > 0;
                    let answer = record.may_have_changed_between(*tick, *through);
                    // <llm-prose>
                    // Because the store keeps only the last two change ticks,
                    // `may_have_changed_between` can return a false positive when both
                    // are after `through`.
                    // </llm-prose>
                    let is_known =
                        changes[path].iter().rev().nth(1).is_none_or(|c| c <= through);
                    if has_changed || is_known {
                        assert_eq!(answer, has_changed, "{path:?} until {through:?}");
                    }
                }
            }
        }
    }

    fn was_unreachable(&self, path: &RelPath) -> bool {
        path.ancestors().any(|dir| self.unreadable.contains(&dir))
    }

    fn check_past(
        &self,
        path: &RelPath,
        record: Record<'_>,
        tick: Tick,
        before: Option<&Item>,
    ) {
        let kind = |item: &Item| match item {
            Item::File { .. } => Some(FileKind::File),
            Item::Symlink => Some(FileKind::Symlink),
            Item::FailsToStat => None,
            Item::Dir { .. } => Some(FileKind::Dir),
        };
        match (record.at(tick), before) {
            (Past::Absent, Some(before)) => {
                panic!("{path:?} was {before:?} at {tick:?}, and that is forgotten");
            }
            (Past::Absent, None) | (Past::Unknown { kind: None }, Some(_)) => {}
            (Past::Unknown { kind: None }, None) => {
                let mut earlier = self.snapshots.range(..record.created().tick);
                let was_there = earlier.any(|(_, items)| items.contains_key(path));
                assert!(
                    was_there || self.was_unreachable(path),
                    "{path:?} was new after {tick:?}"
                );
            }
            (Past::Unknown { kind: Some(known) }, before) => {
                let before = before.expect("the path was there");
                assert_eq!(kind(before), Some(known), "{path:?} at {tick:?}");
            }
        }
    }
}

#[hegel::test(test_cases = 20_000)]
fn records_say_only_what_is_true(tc: TestCase) {
    let hidden = [vec![], vec!["e"], vec!["a/b"], vec!["a", "a/d"]];
    let hidden = tc.draw(gs::sampled_from(hidden.to_vec()));
    let mut remembered =
        Remembered::new(hidden.into_iter().collect(), tc.draw(gs::booleans()));
    let mut secs = 0;
    for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(25)) {
        remembered.store.advance();
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(2)) {
            let path = tc.draw(gs::sampled_from(PATHS.to_vec()));
            let item = match tc.draw(gs::integers::<u8>().max_value(8)) {
                0..=2 => None,
                size @ 3..=5 => Some(Item::File { size: size.into() }),
                6 => Some(Item::Symlink),
                7 => Some(Item::FailsToStat),
                _ => Some(Item::File { size: 0 }),
            };
            let item = if DIRS.contains(&path) && tc.draw(gs::integers::<u8>()) > 60 {
                Some(Item::Dir { is_readable: tc.draw(gs::integers::<u8>()) > 60 })
            } else {
                item
            };
            match item {
                Some(item) => remembered.items.insert(path, item),
                None => remembered.items.remove(path),
            };
            // <llm-prose>
            // We scan after each change because a sync can record two states in one tick.
            // `put_dir` still uses `Look` for readable directories.
            // </llm-prose>
            let evidence = if tc.draw(gs::integers::<u8>()) > 200 {
                Evidence::Event
            } else {
                Evidence::Look
            };
            remembered.scan(&RelPath::root(), evidence);
        }
        remembered.scan(&RelPath::root(), Evidence::Look);
        if tc.draw(gs::integers::<u8>()) > 200 {
            remembered.note_transients(tc.draw(gs::sampled_from(PATHS.to_vec())));
        }
        secs += tc.draw(gs::integers::<i64>().min_value(0).max_value(1));
        if tc.draw(gs::integers::<u8>()) > 230 {
            remembered.store.forget_history(UnixTime(secs));
            let kept = remembered.store.earlier.iter().count();
            assert_eq!(kept, 0, "nobody can ask about the time before the loss");
        }
        remembered.finish_tick(secs, tc.draw(gs::sampled_from(vec![0, 1, 2, 100])));
        if tc.draw(gs::integers::<u8>()) > 230 {
            remembered.store.prune_tombstones_until(UnixTime(secs - 1));
            remembered.store.check_invariants();
        }
        remembered.check();
    }
}

#[test]
fn nothing_is_known_about_the_time_before_a_loss() {
    let mut store = Store::new();
    let states = [State::dir(DIR, LATER), State::StatFailed(EACCES), leaf(1)];
    for state in states {
        store.advance();
        store.put_dir(&RelPath::root(), &["p"]);
        store.put_childless(&path("p"), state);
    }
    store.forget_history(UnixTime(1));
    let record = store.record(&path("p")).expect("it exists");
    assert_eq!(record.at(Tick(1)), Past::Unknown { kind: None });
    assert!(record.may_have_changed_between(Tick(1), Tick(2)));
}

#[test]
fn a_transient_path_is_deleted_again_each_time() {
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["known"]);
    store.put_childless(&path("known"), leaf(1));
    store.advance();
    store.remove_path(&path("known"));
    let known = Delta::Deleted { last_known: Some(Stat { size: 1, ..FILE }) };
    let new = Delta::Deleted { last_known: None };
    for _ in 0..2 {
        let before = store.now();
        store.advance();
        store.note_transient(&path("known"));
        store.note_transient(&path("a/new"));
        store.check_invariants();
        let now = store.now();
        let history = History { created: now, changed: now };
        let mut deltas: Vec<_> = store.since(before).expect("tick is known").collect();
        deltas.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let expected = [(path("a/new"), new, history), (path("known"), known, history)];
        assert_eq!(deltas, expected);
        let records = store.records_since(before, Doubts::Include);
        let records: Vec<_> =
            records.into_iter().map(|(path, record)| (path, record.latest())).collect();
        assert_eq!(records, [(path("known"), known), (path("a/new"), new)]);
    }
}

#[test]
fn a_hidden_change_is_no_change() {
    let hidden = HiddenPaths::new(|candidate| {
        if candidate.is_root() {
            Visibility::Hidden
        } else if candidate.is_at_or_below(&path("build")) {
            Visibility::HiddenWithContents
        } else {
            Visibility::Reported
        }
    });
    let mut store = Store::with_hidden(Some(hidden));
    store.advance();
    store.put_dir(&RelPath::root(), &["build", "src"]);
    store.put_childless(&path("src"), leaf(1));
    let before = store.last_change();
    assert_eq!(before, store.now());
    // <llm-prose>
    // A non-zero upper half makes `check_invariants` fail if removing a hidden file
    // leaves an entry in the side table.
    // </llm-prose>
    let hidden_file = with_upper_half(7);
    for names in [&["a", "b"][..], &["b"], &[]] {
        store.advance();
        store.put_dir(&RelPath::root(), &["build", "src"]);
        store.put_dir(&path("build"), names);
        for name in names {
            store.put_childless(&path("build").join_path(&path(name)), hidden_file);
        }
        store.note_transient(&path("build/transient"));
        store.note_transient(&path("build/dir/transient"));
        store.check_invariants();
        assert_eq!(store.last_change(), before);
        assert_eq!(store.records_since(before, Doubts::Include).len(), 0);
        assert_eq!(store.live_len(), 1);
    }
    store.prune_tombstones(0);
    assert_eq!(store.forgotten(), Forgotten::default());
    assert!(store.since(Tick(0)).is_some(), "nothing that was reported is forgotten");
    assert_eq!(store.nodes.iter().count(), 3, "hidden paths leave nothing behind");
}

#[test]
fn only_the_root_can_have_a_doubt_if_it_is_hidden() {
    for (doubted, has_doubt) in [(path("file"), false), (RelPath::root(), true)] {
        let mut store =
            Store::with_hidden(Some(HiddenPaths::new(|_| Visibility::Hidden)));
        let recent = State::Leaf { stat: FILE, is_racy: true };
        let put_doubted = |store: &mut Store| {
            let id = store.listed(&doubted).expect("the path is listed");
            let recent_dir = State::Dir { stat: DIR, is_racy: true };
            let state = if doubted.is_root() { recent_dir } else { recent };
            store.put(id, state, Evidence::Look);
        };
        store.advance();
        store.put_dir(&RelPath::root(), &["file"]);
        store.put_childless(&path("file"), recent);
        put_doubted(&mut store);
        let known = store.now();
        store.advance();
        put_doubted(&mut store);
        assert_eq!(store.has_doubts(), has_doubt);
        assert_eq!(store.last_news(), known);
        assert!(!store.root_is_news_since(known));
        assert_eq!(store.root_changed_since(store.now()), has_doubt);
        store.check_invariants();
        for node in store.doubted_nodes() {
            store.announce_doubt(node);
        }
        assert_eq!(store.root_is_news_since(known), has_doubt);
        assert_eq!(store.last_news(), if has_doubt { store.now() } else { known });
    }
}

#[test]
fn an_announced_doubt_may_be_a_change_from_any_earlier_tick() {
    let mut store = Store::new();
    let recent = State::Leaf { stat: FILE, is_racy: true };
    store.advance();
    store.put_dir(&RelPath::root(), &["file"]);
    store.put_childless(&path("file"), recent);
    store.advance();
    let id = store.listed(&path("file")).expect("the path is listed");
    store.put(id, recent, Evidence::Look);
    let since = store.now();
    store.advance();
    let through = store.now();
    store.advance();
    let may_have_changed = |store: &Store| {
        let record = store.record(&path("file")).expect("the store has the path");
        record.may_have_changed_between(since, through)
    };
    assert!(!may_have_changed(&store));
    store.announce_doubt(id);
    assert!(may_have_changed(&store));
    store.check_invariants();
}

#[test]
fn a_hidden_directory_that_cant_be_read_is_reported() {
    for (visibility, is_reported) in
        [(Visibility::Hidden, true), (Visibility::HiddenWithContents, false)]
    {
        let hidden = HiddenPaths::new(move |candidate| {
            if *candidate == path("dir") { visibility } else { Visibility::Reported }
        });
        let mut store = Store::with_hidden(Some(hidden));
        store.advance();
        store.put_dir(&RelPath::root(), &["dir"]);
        store.put_dir(&path("dir"), &["file"]);
        store.put_childless(&path("dir/file"), leaf(1));
        let unreadable = |error| State::unreadable_dir(DIR, LATER, error);
        let states =
            [Some(unreadable(EACCES)), Some(unreadable(Errno::from_unix(5))), None];
        for state in states {
            store.advance();
            match state {
                Some(state) => store.put_childless(&path("dir"), state),
                None => store.remove_path(&path("dir")),
            }
            let error = state.and_then(|state| state.error());
            let expected: Vec<_> = error
                .filter(|_| is_reported)
                .map(|error| (path("dir"), error))
                .into_iter()
                .collect();
            assert_eq!(store.unreadable_paths(), expected, "{visibility:?}");
            assert_eq!(store.last_change() == store.now(), is_reported, "{state:?}");
            store.check_consistency();
        }
    }
}

#[test]
fn times_that_no_path_needs_are_dropped() {
    let mut store = Store::new();
    for secs in 1..10_000 {
        store.advance();
        let names = match secs {
            1 => &["gone", "often"][..],
            2 => &["often"],
            _ => &["often", "once"],
        };
        store.put_dir(&RelPath::root(), names);
        if secs == 1 {
            store.put_childless(&path("gone"), leaf(0));
        }
        store.put_childless(&path("often"), leaf(secs));
        match secs {
            3 | 4 => store.put_childless(&path("once"), leaf(0)),
            5 => store.put_childless(&path("once"), leaf(1)),
            _ => {}
        }
        store.record_time(UnixTime(secs.cast_signed()));
        store.prune_tombstones(0);
        assert!(store.times.len() <= 1024);
    }
    let through = Stamp { tick: Tick(2), found_by: UnixTime(2) };
    assert_eq!(store.forgotten(), Forgotten { through, noticed_at: Tick(2) });
    let created = store.record(&path("once")).expect("it exists").created();
    assert_eq!(created, Stamp { tick: Tick(3), found_by: UnixTime(3) });
    let changed = |name: &str| store.record(&path(name)).expect("it exists").changed();
    assert_eq!(changed("once"), Stamp { tick: Tick(5), found_by: UnixTime(5) });
    assert_eq!(changed("often"), Stamp { tick: Tick(9_999), found_by: UnixTime(9_999) });
}

#[test]
fn the_time_of_a_hidden_roots_change_is_kept() {
    let hidden = HiddenPaths::new(|candidate| {
        if candidate.is_root() { Visibility::Hidden } else { Visibility::Reported }
    });
    let mut store = Store::with_hidden(Some(hidden));
    for secs in 1..3_000 {
        store.advance();
        match secs {
            1 => store.put_dir(&RelPath::root(), &["often"]),
            2 => {
                let changed = State::dir(Stat { size: 1, ..DIR }, LATER);
                store.put(NodeId::ROOT, changed, Evidence::Look);
            }
            _ => {}
        }
        store.put_childless(&path("often"), leaf(secs));
        store.record_time(UnixTime(secs.cast_signed()));
    }
    assert!(store.root_changed_since(store.last_tick_before(UnixTime(2))));
}

#[test]
fn everything_below_hidden_contents_is_hidden() {
    for (visibility, is_dir_hidden) in
        [(Visibility::ContentsHidden, false), (Visibility::HiddenWithContents, true)]
    {
        let hidden = HiddenPaths::new(move |candidate| {
            assert!(candidate.names().count() < 2, "only `dir` itself is asked about");
            if *candidate == path("dir") { visibility } else { Visibility::Reported }
        });
        let store = Store::with_hidden(Some(hidden));
        for (name, is_hidden) in [
            ("dir", is_dir_hidden),
            ("dir/file", true),
            ("dir/sub/file", true),
            ("file", false),
        ] {
            assert_eq!(store.is_hidden(&path(name)), is_hidden, "{visibility:?}, {name}");
        }
    }
}

#[test]
fn a_refreshed_directory_counts_as_changed_once_it_may_be_another_one() {
    let mut store = Store::new();
    store.advance();
    store.put_dir(&RelPath::root(), &["dir"]);
    let dir = store.listed(&path("dir")).expect("it is listed");
    store.put(dir, State::dir(DIR, LATER), Evidence::Look);

    let before = store.now();
    store.advance();
    let stat = Stat { nlink: DIR.nlink + 1, ..DIR };
    store.refresh_dir(dir, stat, false);
    assert_eq!(
        store.get(&path("dir")).and_then(|state| state.stat().copied()),
        Some(stat)
    );
    let changed = |store: &Store| {
        let changes = store.since(before).expect("nothing is forgotten");
        changes.map(|(path, _, _)| path).collect::<Vec<_>>()
    };
    assert_eq!(changed(&store), []);
    store.put(dir, State::dir(stat, LATER), Evidence::Look);
    assert_eq!(changed(&store), [path("dir")]);
}
