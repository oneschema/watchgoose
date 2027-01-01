// SPDX-License-Identifier: MPL-2.0

use super::{changed_dirs::KeptChanges, *};
use crate::{
    clock::Moment,
    errno::{Errno, ErrnoKind},
    full_crawls::FullCrawls,
    path::{Name, RelPath},
    platform::{
        Barrier, ChangedDirs, ChangedFiles, Coverage, Hint, ListError, Listed, ListedId,
        Looked, LossReason, MountState, Platform, Scope, WatcherStats,
    },
    stat::{DeviceId, FileId, FileKind, Gid, Ino, Permissions, Stat, Timestamp, Uid},
    store::{Evidence, HiddenPaths, Store, Tick, UnixTime, Visibility},
    uncovered::Uncovered,
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
    time::Duration,
};

const ENOENT: Errno = Errno::from_unix(2);

const ROOT_STAT: Stat = Stat {
    kind: FileKind::Dir,
    id: FileId::from_unix(DeviceId(1), Ino(1)),
    size: 0,
    permissions: Permissions::new(0o755),
    uid: Uid(0),
    gid: Gid(0),
    nlink: 1,
    mtime: Timestamp { secs: 0, nanos: 0 },
    ctime: Timestamp { secs: 0, nanos: 0 },
    birth: None,
};

fn moment_at(secs: i64) -> Moment {
    Moment::new(Duration::ZERO, Timestamp { secs, nanos: 0 }, Duration::ZERO)
}

fn looked(observed: Timestamp, stat: Stat) -> Looked {
    Looked { observed, stat, coverage: Coverage::Events, mount: MountState::Same }
}

fn listed(names: BTreeSet<Name>, ids: BTreeMap<Name, ListedId>) -> Listed {
    Listed {
        stat: ROOT_STAT,
        names,
        ids,
        coverage: Coverage::Events,
        mount: MountState::Same,
    }
}

fn changed_since(store: &Store, before: Tick) -> BTreeSet<RelPath> {
    let deltas = store.since(before).expect("nothing is forgotten");
    deltas.map(|(path, ..)| path).filter(|path| !path.is_root()).collect()
}

#[derive(Debug)]
struct TemporaryFiles {
    names_per_listing: u32,
    listings: u32,
    secs: i64,
    last_look: UnixTime,
}

impl TemporaryFiles {
    fn new(names_per_listing: u32) -> Self {
        let last_look = UnixTime::default();
        Self { names_per_listing, listings: 0, secs: 0, last_look }
    }
}

impl Platform for TemporaryFiles {
    type Root = ();

    fn moment(&mut self) -> Moment {
        self.secs += 1;
        moment_at(self.secs)
    }

    fn open_root(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn barrier(&mut self, _hints: &mut Vec<Hint>) -> Barrier {
        Ok(())
    }

    fn stat(&mut self, _root: &mut (), path: &RelPath) -> Result<Looked, Errno> {
        if !path.is_root() {
            return Err(ENOENT);
        }
        let observed = self.moment().clock;
        self.last_look = UnixTime(observed.secs);
        Ok(looked(observed, ROOT_STAT))
    }

    fn list(
        &mut self,
        _root: &mut (),
        _path: &RelPath,
        _full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        self.listings += 1;
        assert!(self.listings < 100, "the pass ends");
        let names = (0..self.names_per_listing).map(|index| {
            let name = format!("tmp{}.{index}", self.listings);
            Name::new(name.as_bytes()).expect("name is valid")
        });
        Ok(listed(names.collect(), BTreeMap::new()))
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats::default()
    }
}

#[test]
fn a_stream_of_temporary_files_does_not_keep_a_pass_going() {
    let mut engine = Engine::new(TemporaryFiles::new(1));
    let mut store = Store::new();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    store.check_invariants();
    assert_eq!(engine.platform.listings, 2);
}

#[test]
fn a_query_lists_a_directory_that_kept_changing_again() {
    for (mode, listings) in [(SyncMode::Events, 2), (SyncMode::Normal, 4)] {
        let mut engine = Engine::new(TemporaryFiles::new(2));
        let mut store = Store::new();
        engine.sync(SyncMode::Normal, &mut store).expect("the root is there");
        assert_eq!(engine.platform.listings, 2);
        let reason = engine.uncovered.get(&RelPath::root());
        assert_eq!(reason, Some(Uncovered::KeepsChanging));
        engine.sync(mode, &mut store).expect("the root is there");
        assert_eq!(engine.platform.listings, listings, "{mode:?}");
    }
}

#[test]
fn hidden_files_leave_no_memory_behind() {
    let hidden = HiddenPaths::new(|_| Visibility::Hidden);
    let mut store = Store::with_hidden(Some(hidden));
    let mut engine = Engine::new(TemporaryFiles::new(10_000));
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let slots = store.slot_count();
    assert!(slots < 5_000, "{slots} slots are left for the root alone");
}

#[test]
fn a_change_isnt_older_than_the_look_that_found_it() {
    let mut engine = Engine::new(TemporaryFiles::new(1));
    let mut store = Store::new();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    assert_eq!(engine.platform.listings, 2, "the sync looked at the root twice");
    assert_eq!(store.last_tick_before(engine.platform.last_look), Tick(0));
}

// --- Files that the platform names by their IDs ---

#[derive(Debug)]
struct NamedByIds {
    lists_ids: bool,
    links: u64,
    is_f9_removed: bool,
    changed: VecDeque<ChangedDirs>,
    new_hints: Vec<Hint>,
    open_error: Option<Errno>,
    next_root_stat_error: Option<Errno>,
    secs: i64,
}

impl NamedByIds {
    const FILES: u64 = 10;

    fn new() -> Self {
        Self {
            lists_ids: true,
            links: 1,
            is_f9_removed: false,
            changed: VecDeque::new(),
            new_hints: Vec::new(),
            open_error: None,
            next_root_stat_error: None,
            secs: 0,
        }
    }

    fn synced(self, limits: Limits) -> (Engine<Self>, Store) {
        let mut engine = Engine::new(self);
        engine.set_limits(limits);
        let mut store = Store::new();
        for _ in 0..2 {
            engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        }
        (engine, store)
    }

    fn id(file: u64) -> FileId {
        FileId::from_unix(DeviceId(1), Ino(100 + file))
    }

    fn name(file: u64) -> Name {
        Name::new(format!("f{file}").as_bytes()).expect("name is valid")
    }

    fn path(file: u64) -> RelPath {
        RelPath::root().join(&Self::name(file))
    }

    fn say_changed<I: IntoIterator<Item = u64>>(&mut self, files: I) {
        let files = files.into_iter().map(|file| ListedId::of(Self::id(file)));
        let dirs = BTreeMap::from([(ROOT_STAT.id, ChangedFiles::Ids(files.collect()))]);
        self.changed.push_back(ChangedDirs::Ids(dirs));
    }
}

impl Platform for NamedByIds {
    type Root = ();

    fn moment(&mut self) -> Moment {
        self.secs += 100;
        moment_at(self.secs)
    }

    fn open_root(&mut self) -> Result<(), Errno> {
        self.open_error.map_or(Ok(()), Err)
    }

    fn barrier(&mut self, _hints: &mut Vec<Hint>) -> Barrier {
        Ok(())
    }

    fn collect_hints(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        hints.append(&mut self.new_hints);
        Ok(())
    }

    fn stat(&mut self, _root: &mut (), path: &RelPath) -> Result<Looked, Errno> {
        let file = (0..Self::FILES).find(|file| {
            path.split_last().is_some_and(|(_, name)| name == Self::name(*file))
        });
        let stat = match file {
            Some(file) => {
                let (kind, id) = (FileKind::File, Self::id(file));
                Stat { kind, id, nlink: self.links, ..ROOT_STAT }
            }
            None if path.is_root() => match self.next_root_stat_error.take() {
                Some(error) => return Err(error),
                None => ROOT_STAT,
            },
            None => return Err(ENOENT),
        };
        Ok(looked(self.moment().clock, stat))
    }

    fn list(
        &mut self,
        _root: &mut (),
        _path: &RelPath,
        _full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let files = (0..Self::FILES).filter(|file| *file != 9 || !self.is_f9_removed);
        let ids = files
            .clone()
            .filter(|_| self.lists_ids)
            .map(|file| (Self::name(file), ListedId::of(Self::id(file))));
        Ok(listed(files.map(Self::name).collect(), ids.collect()))
    }

    fn has_changed_dirs(&self) -> bool {
        !self.changed.is_empty()
    }

    fn next_changed_dirs(&mut self) -> Option<ChangedDirs> {
        self.changed.pop_front()
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats::default()
    }
}

#[test]
fn more_changed_ids_never_report_fewer_files() {
    struct Case {
        lists_ids: bool,
        kept_ids: usize,
        named: u64,
        reported: u64,
    }
    let cases = [
        Case { lists_ids: true, kept_ids: 65_536, named: 1, reported: 1 },
        Case { lists_ids: true, kept_ids: 65_536, named: 9, reported: 9 },
        Case { lists_ids: true, kept_ids: 8, named: 8, reported: 8 },
        Case { lists_ids: true, kept_ids: 8, named: 9, reported: 10 },
        Case { lists_ids: false, kept_ids: 65_536, named: 1, reported: 10 },
    ];
    for Case { lists_ids, kept_ids, named, reported } in cases {
        let limits = Limits { changed_ids: kept_ids, ..Limits::default() };
        let (mut engine, mut store) =
            NamedByIds { lists_ids, ..NamedByIds::new() }.synced(limits);
        let before = store.now();
        engine.platform.say_changed(0..named);
        engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        let expected: BTreeSet<RelPath> = (0..reported).map(NamedByIds::path).collect();
        assert_eq!(
            changed_since(&store, before),
            expected,
            "{named} named, {kept_ids} kept, IDs in the listing: {lists_ids}"
        );
    }
}

#[test]
fn a_query_that_changes_nothing_shares_every_group_of_uncovered_paths() {
    let mut engine = Engine::new(NamedByIds { links: 2, ..NamedByIds::new() });
    let mut store = Store::new();
    engine.sync(SyncMode::Normal, &mut store).expect("the root is there");
    let before = engine.uncovered.clone();
    let expected = BTreeMap::from([(Uncovered::SeveralLinks, 10)]);
    assert_eq!(*before.counts(), expected);
    engine.sync(SyncMode::Normal, &mut store).expect("the root is there");
    assert!(engine.uncovered.shares_all_groups(&before));
}

#[test]
fn a_directory_that_goes_over_the_budget_drops_its_ids() {
    let part = |dirs: &[(u64, Range<u64>)]| {
        let dirs = dirs.iter().map(|(dir, files)| {
            let files = files.clone().map(|file| ListedId::of(NamedByIds::id(file)));
            (
                FileId::from_unix(DeviceId(1), Ino(*dir)),
                ChangedFiles::Ids(files.collect()),
            )
        });
        ChangedDirs::Ids(dirs.collect())
    };
    let kept = |changes: &KeptChanges| -> Vec<Option<usize>> {
        let kept = changes.dirs.values().map(|files| match files {
            ChangedFiles::Ids(files) => Some(files.len()),
            ChangedFiles::Many => None,
        });
        kept.collect()
    };
    let mut changes = KeptChanges::default();
    changes.add(part(&[(1, 0..3), (2, 0..5)]), 10);
    assert_eq!((kept(&changes), changes.id_count), (vec![Some(3), Some(5)], 8));
    changes.add(part(&[(1, 0..3)]), 10);
    assert_eq!((kept(&changes), changes.id_count), (vec![Some(3), Some(5)], 8));
    changes.add(part(&[(2, 5..8), (3, 0..2)]), 10);
    assert_eq!((kept(&changes), changes.id_count), (vec![Some(3), None, Some(2)], 5));
    changes.add(part(&[(2, 0..1)]), 10);
    assert_eq!((kept(&changes), changes.id_count), (vec![Some(3), None, Some(2)], 5));
    changes.add(ChangedDirs::All, 10);
    assert!(changes.has_lost_track);
    assert_eq!(kept(&changes), [Some(3), None, Some(2)], "a loss keeps the IDs");
}

#[hegel::test(test_cases = 5000)]
fn a_named_file_is_reported_however_the_parts_come(tc: TestCase) {
    let kept_ids = tc.draw(gs::sampled_from(vec![0, 3, 65_536]));
    let (mut engine, mut store) =
        NamedByIds::new().synced(Limits { changed_ids: kept_ids, ..Limits::default() });
    let before = store.now();
    let mut named = BTreeSet::new();
    for _ in 0..tc.draw(gs::integers::<usize>().max_value(6)) {
        if tc.draw(gs::booleans()) {
            engine.platform.changed.push_back(ChangedDirs::All);
        } else {
            let files = tc.draw(
                gs::vecs(gs::integers::<u64>().max_value(NamedByIds::FILES - 1))
                    .max_size(4),
            );
            named.extend(files.iter().copied());
            engine.platform.say_changed(files);
        }
        if tc.draw(gs::booleans()) {
            engine.peek(&store);
        }
    }
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let reported = changed_since(&store, before);
    for file in named {
        let path = NamedByIds::path(file);
        assert!(reported.contains(&path), "{path:?} was named, and isn't reported");
    }
}

#[test]
fn failed_syncs_keep_the_named_files_within_the_budget() {
    let (mut engine, mut store) =
        NamedByIds::new().synced(Limits { changed_ids: 3, ..Limits::default() });
    let before = store.now();
    engine.platform.open_error = Some(ENOENT);
    let mut most_kept = 0;
    for file in 0..NamedByIds::FILES / 2 {
        engine.platform.say_changed([file * 2, file * 2 + 1]);
        engine.sync(SyncMode::Events, &mut store).expect_err("the root can't be opened");
        most_kept = most_kept.max(engine.changed_dirs.kept.id_count);
        assert!(
            engine.changed_dirs.kept.id_count <= 3,
            "{} IDs are kept",
            engine.changed_dirs.kept.id_count
        );
    }
    assert_eq!(most_kept, 2, "the first failed sync kept its two IDs");
    engine.platform.open_error = None;
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let all: BTreeSet<RelPath> = (0..NamedByIds::FILES).map(NamedByIds::path).collect();
    assert_eq!(changed_since(&store, before), all);
}

#[test]
fn a_burst_during_a_sync_doesnt_take_away_the_named_files() {
    let (mut engine, mut store) = NamedByIds::new().synced(Limits {
        paths_between_events: 1,
        pending_paths: Some(1),
        ..Limits::default()
    });
    let before = store.now();
    engine.platform.say_changed([0]);
    engine.platform.is_f9_removed = true;
    engine.platform.new_hints = [4, 5]
        .map(|file| Hint {
            path: NamedByIds::path(file),
            scope: Scope::Stat,
            evidence: Evidence::Event,
        })
        .into();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    assert_eq!(changed_since(&store, before), [0, 9].map(NamedByIds::path).into());
    let lost = engine.lost_events().map(|lost| lost.reason);
    assert_eq!(lost, Some(LossReason::TooManyPaths), "the hints were dropped");
}

#[test]
fn a_sync_that_cant_stat_the_root_keeps_the_named_files() {
    let (mut engine, mut store) = NamedByIds::new().synced(Limits::default());
    let before = store.now();
    engine.platform.say_changed([0]);
    engine.platform.next_root_stat_error = Some(ENOENT);
    engine.sync(SyncMode::Events, &mut store).expect_err("the stat of the root fails");
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    assert_eq!(changed_since(&store, before), [NamedByIds::path(0)].into());
}

// --- Names that no listing has ---

#[derive(Debug)]
struct RestlessRoot {
    script: Vec<u8>,
    calls: usize,
    hints: Vec<Hint>,
}

impl RestlessRoot {
    const NAMES: [&'static [u8]; 4] = [b"a", b"b", b"c", b"d"];

    fn next(&mut self) -> u8 {
        self.calls += 1;
        assert!(self.calls < 1000, "the pass ends");
        self.script[self.calls % self.script.len()]
    }

    fn file(choice: u8) -> Stat {
        let id = FileId::from_unix(DeviceId(1), Ino(10 + u64::from(choice % 2)));
        Stat { kind: FileKind::File, id, ..ROOT_STAT }
    }
}

impl Platform for RestlessRoot {
    type Root = ();

    fn moment(&mut self) -> Moment {
        moment_at(100)
    }

    fn open_root(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        hints.append(&mut self.hints);
        Ok(())
    }

    fn stat(&mut self, _root: &mut (), path: &RelPath) -> Result<Looked, Errno> {
        let stat = if path.is_root() {
            ROOT_STAT
        } else {
            match self.next() % 8 {
                0 => return Err(ENOENT),
                1 => return Err(Errno::from_unix(5)),
                choice => Self::file(choice),
            }
        };
        Ok(looked(self.moment().clock, stat))
    }

    fn list(
        &mut self,
        _root: &mut (),
        path: &RelPath,
        _full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        if !path.is_root() {
            return Err(ENOENT.into());
        }
        let choice = self.next();
        let chosen =
            Self::NAMES.iter().enumerate().filter(|(bit, _)| choice >> bit & 1 == 1);
        let ids = chosen.map(|(bit, name)| {
            let name = Name::new(name).expect("name is valid");
            (name, ListedId::of(Self::file(choice >> (4 + bit)).id))
        });
        let ids: BTreeMap<Name, ListedId> = ids.collect();
        let names = ids.keys().cloned().collect();
        Ok(listed(names, if choice == 0xff { BTreeMap::new() } else { ids }))
    }

    fn has_unlisted_names(&self) -> bool {
        true
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats::default()
    }
}

#[hegel::test(test_cases = 20_000)]
fn names_that_keep_changing_dont_keep_a_pass_going(tc: TestCase) {
    let script = tc.draw(gs::vecs(gs::integers::<u8>()).min_size(1).max_size(40));
    let paths = ["x", "y", "a", "d", "x/below", "a/below"];
    let scopes = [Scope::Stat, Scope::Listing, Scope::Shallow, Scope::Subtree];
    let evidence = [Evidence::Look, Evidence::Names, Evidence::Event];
    let hint = |tc: &TestCase| Hint {
        path: RelPath::new(tc.draw(gs::sampled_from(paths.to_vec())).as_bytes())
            .expect("the path is valid"),
        scope: tc.draw(gs::sampled_from(scopes.to_vec())),
        evidence: tc.draw(gs::sampled_from(evidence.to_vec())),
    };
    let mut engine = Engine::new(RestlessRoot { script, calls: 0, hints: Vec::new() });
    let mut store = Store::new();
    for _ in 0..3 {
        let count = tc.draw(gs::integers::<usize>().max_value(4));
        engine.platform.hints = (0..count).map(|_| hint(&tc)).collect();
        engine.platform.calls = 0;
        engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        store.check_invariants();
    }
}

#[derive(Debug)]
struct ShortNameLikeAnotherFile {
    lists_ids: bool,
    hints: Vec<Hint>,
}

impl ShortNameLikeAnotherFile {
    const OTHER: &'static str = "f~①";
    const LONG: &'static str = "long";
    const SHORT: &'static str = "f~1";

    fn file(ino: u64) -> Stat {
        let id = FileId::from_unix(DeviceId(1), Ino(ino));
        Stat { kind: FileKind::File, id, ..ROOT_STAT }
    }
}

impl Platform for ShortNameLikeAnotherFile {
    type Root = ();

    fn moment(&mut self) -> Moment {
        moment_at(100)
    }

    fn open_root(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        hints.append(&mut self.hints);
        Ok(())
    }

    fn stat(&mut self, _root: &mut (), path: &RelPath) -> Result<Looked, Errno> {
        let stat = match path.as_bytes() {
            b"" => ROOT_STAT,
            name if name == Self::OTHER.as_bytes() => Self::file(10),
            name if name == Self::LONG.as_bytes() || name == Self::SHORT.as_bytes() => {
                Self::file(11)
            }
            _ => return Err(ENOENT),
        };
        Ok(looked(self.moment().clock, stat))
    }

    fn list(
        &mut self,
        _root: &mut (),
        _path: &RelPath,
        _full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let name = |name: &str| Name::new(name.as_bytes()).expect("name is valid");
        let files = [(Self::OTHER, 10), (Self::LONG, 11)];
        let ids = files
            .iter()
            .filter(|_| self.lists_ids)
            .map(|(file, ino)| (name(file), ListedId::of(Self::file(*ino).id)));
        let names = files.iter().map(|(file, _)| name(file)).collect();
        Ok(listed(names, ids.collect()))
    }

    fn has_unlisted_names(&self) -> bool {
        true
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats::default()
    }
}

#[test]
fn a_name_with_the_same_key_isnt_taken_for_the_file() {
    let path = |path: &str| RelPath::new(path.as_bytes()).expect("the path is valid");
    let name = |name: &str| Name::new(name.as_bytes()).expect("name is valid");
    let [other, short] =
        [ShortNameLikeAnotherFile::OTHER, ShortNameLikeAnotherFile::SHORT].map(name);
    assert_eq!(other.spelling_key(), short.spelling_key(), "the test needs equal keys");
    for lists_ids in [true, false] {
        let platform = ShortNameLikeAnotherFile { lists_ids, hints: Vec::new() };
        let mut engine = Engine::new(platform);
        let mut store = Store::new();
        for _ in 0..2 {
            engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        }
        let before = store.now();
        engine.platform.hints = vec![Hint {
            path: path(ShortNameLikeAnotherFile::SHORT),
            scope: Scope::Listing,
            evidence: Evidence::Names,
        }];
        engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        let reported = changed_since(&store, before);
        assert!(
            reported.contains(&path(ShortNameLikeAnotherFile::LONG)),
            "IDs in the listing: {lists_ids}; reported: {reported:?}"
        );
    }
}

// --- Failures that a query retries ---

#[derive(Debug)]
struct UnreadableFile {
    error: Errno,
    stats_of_file: u32,
}

impl Platform for UnreadableFile {
    type Root = ();

    fn moment(&mut self) -> Moment {
        moment_at(100)
    }

    fn open_root(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn barrier(&mut self, _hints: &mut Vec<Hint>) -> Barrier {
        Ok(())
    }

    fn stat(&mut self, _root: &mut (), path: &RelPath) -> Result<Looked, Errno> {
        if !path.is_root() {
            self.stats_of_file += 1;
            return Err(self.error);
        }
        Ok(looked(self.moment().clock, ROOT_STAT))
    }

    fn list(
        &mut self,
        _root: &mut (),
        _path: &RelPath,
        _full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let name = Name::new(b"f").expect("name is valid");
        Ok(listed([name].into(), BTreeMap::new()))
    }

    fn forget(&mut self, _path: &RelPath) {}

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats::default()
    }
}

// <llm-prose>
// A `Gone` file is statted twice because the engine lists the root again and still sees
// `f`.
// </llm-prose>
#[test]
fn a_query_looks_again_after_every_kind_of_failure() {
    for (kind, stats) in [(ErrnoKind::Gone, 2), (ErrnoKind::Denied, 1)] {
        let error = Errno::new(kind, 5);
        let mut engine = Engine::new(UnreadableFile { error, stats_of_file: 0 });
        let mut store = Store::new();
        let mut stats_in = |mode| {
            let before = engine.platform.stats_of_file;
            engine.sync(mode, &mut store).expect("the root is there");
            engine.platform.stats_of_file - before
        };
        assert_eq!(stats_in(SyncMode::Normal), stats, "{error:?}");
        assert_eq!(stats_in(SyncMode::Events), 0, "{error:?}");
        assert_eq!(stats_in(SyncMode::Normal), stats, "{error:?}");
    }
}
