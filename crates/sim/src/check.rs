// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Runs watchy against the simulated file system and checks promises P1 to P5 from
//! `docs/design.md`.
//!
//! The `check_...` functions here verify watchy and aren't the background checks of
//! `SyncMode::Check`.
// </llm-prose>

mod associations;
mod callers;
mod clients;
pub mod coverage;
mod links;
mod looks;
mod losses;
mod notes;
pub mod observed;
pub mod seen;
mod watches;
mod windows;

use crate::{
    check::{
        callers::{Caller, Folded, WaitingCaller},
        clients::{Clients, clients},
        coverage::looks_at,
        observed::Observed,
        seen::{Seen, diff, everything, visible, walk},
        windows::WindowsExcuses,
    },
    fs::{EMFILE, Object, SimFs, Version},
    hidden::Hidden,
    kqueue::KqueueKernel,
    owed::{Owed, Report},
    path::SimPath,
    platform::SimPlatform,
    world::{OpenedFile, Scheduled, SharedWorld, System, Touched, World},
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    iter, mem,
};
use watchy_core::{
    engine::{CrawlReason, Engine, Limits, RootUnavailable, SyncMode},
    path::RelPath,
    platform::{ChangedDirs, ChangedFiles, ListedId, LossReason, Platform},
    stat::{FileId, FileKind, Gid, Ino, Permissions, Stat, Timestamp, Uid},
    store::{Doubts, Evidence, HiddenPaths, State, Store, Tick, Visibility},
    uncovered::Uncovered,
};

#[derive(Clone, Debug)]
pub struct Checker<P> {
    world: SharedWorld,
    pub case: String,
    pub engine: Engine<Observed<P>>,
    limits: Limits,
    pub store: Store,
    pub changes_left_after_sync: usize,
    pub changes_left_after_looks: usize,
    pub outdated_syncs: usize,
    // <llm-prose>
    /// Counts paths that didn't change during a sync but were wrong afterward and
    /// excused.
    ///
    /// This excludes late events on macOS, as well as `SyncMode::Events` and
    /// `SyncMode::EventsOnly`, which don't look at uncovered paths.
    // </llm-prose>
    pub excused_paths: Cell<usize>,
    // <llm-prose>
    // Files whose writes watchy may miss, such as a write through a hard link outside the
    // root, so the checker can excuse out-of-date state for them.
    // </llm-prose>
    hidden_links: BTreeSet<Object>,
    // <llm-prose>
    // Files still open for writing when the current sync started. macOS reports those
    // writes only when the file is closed.
    // </llm-prose>
    held_writes: BTreeSet<Object>,
    // <llm-prose>
    // Watchy notices a setback only at the end of a sync, so the sync can have relied on
    // repeated timestamps.
    // </llm-prose>
    has_setback: bool,
    known_links: Vec<(RelPath, Stat)>,
    // <llm-prose>
    /// Files that lost a hard link and got it back while watchy looked at them, mapped to
    /// a path and link count that watchy saw both before and after.
    ///
    /// Watchy only learns from the event that the link count of the file's other paths
    /// may have changed.
    // </llm-prose>
    returned_links: BTreeMap<Object, (RelPath, u64)>,
    discoverable: BTreeMap<Object, Vec<RelPath>>,
    caller: Caller,
    slow_caller: Caller,
    waiting_caller: WaitingCaller,
    named_in_failed_syncs: BTreeSet<RelPath>,
    early_caller: Caller,
    syncs: u32,
    has_read_tree: bool,
    contents: BTreeMap<RelPath, Version>,
    // <llm-prose>
    // A fresh result doesn't clear this, because the daemon's hash cache isn't cleared
    // either.
    // </llm-prose>
    cached: BTreeMap<RelPath, (Tick, Version)>,
    hidden: Option<Hidden>,
    unread: BTreeSet<RelPath>,
    owed: Owed,
    unheard: Touched,
    windows: WindowsExcuses,
    pub clients: Clients,
}

impl<P: SimPlatform> Checker<P> {
    pub fn new<F: FnOnce(SharedWorld) -> P>(world: &SharedWorld, platform: F) -> Self {
        let platform = platform(world.clone());
        world.borrow_mut().clients = clients(None);
        Self {
            engine: Engine::new(Observed::new(world.clone(), platform)),
            limits: Limits::default(),
            world: world.clone(),
            case: String::new(),
            store: Store::new(),
            changes_left_after_sync: 0,
            changes_left_after_looks: 0,
            outdated_syncs: 0,
            excused_paths: Cell::new(0),
            hidden_links: BTreeSet::new(),
            held_writes: BTreeSet::new(),
            has_setback: false,
            known_links: Vec::new(),
            returned_links: BTreeMap::new(),
            discoverable: BTreeMap::new(),
            caller: Caller::default(),
            slow_caller: Caller::default(),
            waiting_caller: WaitingCaller::default(),
            named_in_failed_syncs: BTreeSet::new(),
            early_caller: Caller::default(),
            syncs: 0,
            has_read_tree: false,
            contents: BTreeMap::new(),
            cached: BTreeMap::new(),
            hidden: None,
            unread: BTreeSet::new(),
            owed: Owed::default(),
            unheard: Touched::default(),
            windows: WindowsExcuses::new(),
            clients: Clients::default(),
        }
    }

    pub fn world(&self) -> &SharedWorld {
        &self.world
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
        self.engine.set_limits(limits);
    }

    // <llm-prose>
    /// Gives `path` and every path below it `visibility`.
    ///
    /// Normally `Visibility::Hidden` hides only one path, while here it also applies to
    /// every path below `path`. This replaces the store with an empty one, so call it
    /// before the first sync.
    // </llm-prose>
    pub fn hide(&mut self, path: RelPath, visibility: Visibility) {
        let hidden = Hidden { path, visibility };
        self.world.borrow_mut().clients = clients(Some(&hidden));
        self.hidden = Some(hidden.clone());
        self.store = Store::with_hidden(Some(HiddenPaths::new(move |path| {
            let is_included = path.is_at_or_below(&hidden.path);
            if is_included { hidden.visibility } else { Visibility::Reported }
        })));
    }

    // <llm-prose>
    /// Runs one sync and checks watchy's promises.
    ///
    /// Changes in `during` run while the sync is in progress, or after the checks if they
    /// aren't due yet.
    // </llm-prose>
    pub fn round(
        &mut self,
        during: Vec<Scheduled>,
        mode: SyncMode,
    ) -> Result<(), String> {
        let (synced, touched) = self.sync_during(during, mode)?;
        self.check_promises(synced, &touched, mode)?;
        self.finish_round(synced, mode);
        Ok(())
    }

    #[track_caller]
    pub fn expect_round(&mut self, during: Vec<Scheduled>, mode: SyncMode) {
        let outcome = self.round(during, mode);
        self.expect(outcome);
    }

    #[track_caller]
    pub fn expect_faulted_round(&mut self, during: Vec<Scheduled>, mode: SyncMode) {
        let outcome = self.faulted_round(during, mode);
        self.expect(outcome);
    }

    #[track_caller]
    pub fn expect_unchecked_round(&mut self, during: Vec<Scheduled>, mode: SyncMode) {
        let outcome = self.unchecked_round(during, mode);
        self.expect(outcome);
    }

    #[track_caller]
    pub fn expect(&self, outcome: Result<(), String>) {
        if let Err(message) = outcome {
            panic!("{}: {message}\n{}", self.case, self.world.borrow().log());
        }
    }

    #[track_caller]
    pub fn expect_noticed(&self, outcome: Result<(), String>) {
        let log = || self.world.borrow().log();
        assert!(outcome.is_err(), "{}: the mistake is noticed\n{}", self.case, log());
    }

    // <llm-prose>
    /// Runs a sync when a second root shares the open file descriptor limit.
    ///
    /// Returns `false` if the sync ran out of descriptors. In that case, results must be
    /// right only where they have no error.
    // </llm-prose>
    pub fn crowded_round(
        &mut self,
        during: Vec<Scheduled>,
        mode: SyncMode,
    ) -> Result<bool, String> {
        let (synced, touched) = self.sync_during(during, mode)?;
        let had_descriptors = match synced {
            Err(RootUnavailable(error)) => error != EMFILE,
            Ok(()) => {
                let unreadable = self.store.unreadable_paths();
                unreadable.iter().all(|(_, error)| *error != EMFILE)
            }
        };
        self.check_after_failures(synced, &touched, mode, had_descriptors)?;
        self.finish_round(synced, mode);
        Ok(had_descriptors)
    }

    fn check_after_failures(
        &mut self,
        synced: Result<(), RootUnavailable>,
        touched: &Touched,
        mode: SyncMode,
        had_descriptors: bool,
    ) -> Result<(), String> {
        let is_answer = answers_a_query(mode);
        let has_failed = !had_descriptors || !self.world.borrow().injected.is_empty();
        if is_answer && !has_failed {
            return self.check_promises(synced, touched, mode);
        }
        if let Err(error) = synced {
            return self.check_failure(error, touched);
        }
        self.store.check_invariants();
        self.reveal_links(touched, mode);
        self.fold(mode)?;
        if is_answer {
            self.check_owed(mode)?;
            self.check_errors_are_visible(touched, mode)?;
        }
        Ok(())
    }

    // <llm-prose>
    /// Checks that non-directory entries in the view match the file system, without
    /// `round`'s excuse for hard links watchy can't know about.
    ///
    /// Call this only if nothing changed since the last sync started.
    // </llm-prose>
    pub fn check_files(&self) -> Result<(), String> {
        let world = self.world.borrow();
        let root = world.root_ino().expect("the root exists");
        let files = |seen: BTreeMap<RelPath, Seen>| -> BTreeMap<RelPath, Seen> {
            let is_file =
                |seen: &Seen| seen.stat().is_none_or(|stat| stat.kind != FileKind::Dir);
            seen.into_iter().filter(|(_, seen)| is_file(seen)).collect()
        };
        let expected = files(walk(&world.fs, root));
        let actual = files(visible(&self.store));
        if expected == actual {
            Ok(())
        } else {
            Err(format!("files: {expected:?}, but the view has {actual:?}"))
        }
    }

    // <llm-prose>
    /// Runs a sync without comparing the view to the file system, for rounds where an
    /// out-of-date result is legitimate.
    ///
    /// Deltas still have to fold (P2).
    // </llm-prose>
    pub fn unchecked_round(
        &mut self,
        during: Vec<Scheduled>,
        mode: SyncMode,
    ) -> Result<(), String> {
        let (synced, _) = self.sync_during(during, mode)?;
        if synced.is_ok() {
            self.store.check_invariants();
            self.fold(mode)?;
        }
        self.finish_round(synced, mode);
        Ok(())
    }

    pub fn faulted_round(
        &mut self,
        during: Vec<Scheduled>,
        mode: SyncMode,
    ) -> Result<(), String> {
        let (synced, touched) = self.sync_during(during, mode)?;
        self.check_after_failures(synced, &touched, mode, true)?;
        self.finish_round(synced, mode);
        Ok(())
    }

    fn finish_round(&mut self, synced: Result<(), RootUnavailable>, mode: SyncMode) {
        let mut world = self.world.borrow_mut();
        let root_changes = world.root_changes;
        if synced.is_ok() && answers_a_query(mode) {
            for client in &mut world.clients {
                client.query(&self.store, self.clients.plan, root_changes);
            }
        }
        world.run_clients();
        self.changes_left_after_looks = world.pending_changes();
        world.run_scheduled();
    }

    fn sync_during(
        &mut self,
        during: Vec<Scheduled>,
        mode: SyncMode,
    ) -> Result<(Result<(), RootUnavailable>, Touched), String> {
        self.start_sync(during, mode);
        let paths_before =
            self.needs_reasons_to_look(mode).then(|| everything(&self.store));
        let uncovered_before = self.engine.uncovered().iter();
        let own_looks: BTreeSet<RelPath> = uncovered_before
            .filter(|(_, reason)| looks_at(mode, *reason))
            .map(|(path, _)| path.clone())
            .collect();
        let root_association = self.root_association();
        let stats_before = self.world.borrow().looks.stats;
        let setbacks_before = self.world.borrow().setbacks;
        let had_dropped_hints = self.has_dropped_hints();
        let before = self.store.now();
        let view_before = self.view();
        let journal_before = self.engine.platform().watcher_stats().journal;
        let prepared = self.engine.prepare(mode, &mut self.store);
        let journal_after = self.engine.platform().watcher_stats().journal;
        self.windows.journal = [journal_before, journal_after];
        if self.view() != view_before {
            return Err("a sync changed the view before it was allowed to".to_owned());
        }
        self.early_caller
            .fold(&self.store, Doubts::Include)
            .map_err(|error| format!("early caller: {error}"))?;
        let unheard_changes = self.note_collected_events();
        self.world.borrow_mut().wait();
        let has_dropped_hints = self.has_dropped_hints();
        let had_loss =
            mem::take(&mut self.engine.platform_mut().has_loss) || has_dropped_hints;
        let synced =
            prepared.and_then(|prepared| self.engine.apply(prepared, &mut self.store));
        assert!(self.store.now() > before, "each sync has its own clock");
        self.check_loss(synced, mode, before, had_loss)?;
        if let Some(reason) = self.engine.platform().losses.unexplained {
            return Err(format!("{reason:?} was reported without a reason"));
        }
        if !had_dropped_hints && (has_dropped_hints || self.has_dropped_hints()) {
            self.check_dropped_hints()?;
        }
        if synced.is_err() {
            let named = self.named_by_events();
            self.named_in_failed_syncs.extend(named);
        }
        self.has_setback = self.world.borrow().setbacks != setbacks_before;
        let touched = self.note_synced(synced, unheard_changes);
        if let Some(paths_before) = &paths_before
            && synced.is_ok()
            && touched.is_empty()
        {
            let expected_stats = self.expected_root_stats(root_association);
            let stats = self.world.borrow().looks.stats - stats_before;
            self.check_looks(paths_before, &own_looks, stats, expected_stats)?;
        }
        self.check_unopened()?;
        self.check_associations()?;
        self.check_notes()?;
        Ok((synced, touched))
    }

    fn start_sync(&mut self, during: Vec<Scheduled>, mode: SyncMode) {
        self.find_hidden_links();
        self.owed.forget_undone(&self.world.borrow());
        self.add_doubts();
        {
            let mut world = self.world.borrow_mut();
            world.failed_removals.clear();
            world.rolled_back.clear();
            let new = world.take_reports();
            let changes = world.name_changes.len();
            self.owed.start_sync(new, changes, &self.store, self.hidden.as_ref());
            world.take_touched();
            world.injected.clear();
            world.note(|| format!("=== sync {mode:?}"));
            world.schedule(during);
            for client in &mut world.clients {
                client.resume();
            }
        }
        self.engine.platform_mut().forget_looks();
        self.engine.platform_mut().dirs_at_start = self.store.dirs().count();
        if !self.engine.has_pending() {
            let observed = self.engine.platform_mut();
            observed.hinted.clear();
            observed.dirs_in_journal = 0;
        }
    }

    fn note_collected_events(&mut self) -> usize {
        let mut world = self.world.borrow_mut();
        let undelivered = world.fsevents.unread().collect();
        self.owed.events_collected(world.take_reports(), undelivered);
        // <llm-prose>
        // When a write's journal record is lost and no event names the file, watchy
        // misses the write if it leaves the file's size and timestamps unchanged. That is
        // a known limit, though P1 still applies to every file whose metadata changed.
        // </llm-prose>
        if self.engine.platform().changed_dirs.contains(&ChangedDirs::All) {
            for path in self.owed.forget_journal() {
                let entry = world.fs.dirent(&SimPath::in_root(&path)).ok();
                let file = entry.and_then(|entry| world.fs.object(entry.ino));
                world.look_alikes.extend(file);
            }
        }
        self.unheard = world.take_heard();
        world.unheard.len()
    }

    fn note_synced(
        &mut self,
        synced: Result<(), RootUnavailable>,
        unheard_changes: usize,
    ) -> Touched {
        let mut world = self.world.borrow_mut();
        self.changes_left_after_sync = world.pending_changes();
        if synced.is_ok() && self.has_crawled() {
            world.unheard.drain(..unheard_changes);
            self.unheard = Touched::default();
        }
        let thrown_away = mem::take(&mut world.ports.thrown_away);
        world.ports.made.clear();
        let new = world.take_reports();
        world.reports = self.owed.files_read(new, &thrown_away, &world);
        world.note(|| format!("=== synced {synced:?}"));
        let touched = world.take_touched();
        for path in self.engine.platform().statted.iter() {
            if !touched.contains(path)
                && let Ok(entry) = world.fs.dirent(&SimPath::in_root(path))
            {
                world.changed_mounts.remove(&entry.place());
            }
        }
        touched
    }

    fn has_dropped_hints(&self) -> bool {
        let lost = self.engine.lost_events();
        lost.is_some_and(|lost| lost.reason == LossReason::TooManyPaths)
    }

    fn check_dropped_hints(&self) -> Result<(), String> {
        let Observed { hinted, dirs_in_journal, .. } = self.engine.platform();
        // <llm-prose>
        // The engine also adds hints for directories from the journal, plus one for the
        // root after a failed sync.
        // </llm-prose>
        let most_hints = hinted.len() + dirs_in_journal + 1;
        match self.limits.pending_paths {
            Some(limit) if most_hints > limit => Ok(()),
            limit => Err(format!(
                "{most_hints} hints at most were dropped without a reason, with a limit of \
                 {limit:?}"
            )),
        }
    }

    // <llm-prose>
    /// `CrawlReason::RootChanged` returns `false` because a `RootChanged` sync doesn't
    /// make up for lost events.
    // </llm-prose>
    fn has_crawled(&self) -> bool {
        match self.engine.last_crawl() {
            Some(
                CrawlReason::FirstSync
                | CrawlReason::Requested
                | CrawlReason::EventsLost(_),
            ) => true,
            Some(CrawlReason::RootChanged) | None => false,
        }
    }

    fn check_loss(
        &mut self,
        synced: Result<(), RootUnavailable>,
        mode: SyncMode,
        before: Tick,
        had_loss: bool,
    ) -> Result<(), String> {
        let has_read_tree = synced.is_ok() && self.has_crawled();
        if !has_read_tree {
            self.engine.platform_mut().has_loss |= had_loss;
        }
        let reason_to_read = match mode {
            SyncMode::Crawl => Some("a crawl was requested"),
            SyncMode::Normal | SyncMode::Events | SyncMode::Check => {
                had_loss.then_some("events were lost")
            }
            SyncMode::EventsOnly => None,
        };
        if synced.is_ok()
            && !has_read_tree
            && let Some(reason) = reason_to_read
        {
            return Err(format!("{reason}, and the sync didn't read the tree"));
        }
        // <llm-prose>
        // We can't rely on `CrawlReason::FirstSync` here, because the first read may be a
        // crawl the test requested.
        // </llm-prose>
        let is_first = !self.has_read_tree;
        self.has_read_tree |= has_read_tree;
        if has_read_tree && (had_loss || is_first) && self.store.since(before).is_some() {
            return Err(format!("P3: {before:?} is from before a gap, and still works"));
        }
        Ok(())
    }

    // <llm-prose>
    /// This applies only to limits where both sides are the same file. For unnoticed
    /// mounts, see `is_unnoticed_mount`.
    // </llm-prose>
    fn is_known_limit(
        &self,
        path: &RelPath,
        expected: Option<&Seen>,
        actual: Option<&Seen>,
    ) -> bool {
        let [Some(expected), Some(actual)] = [expected, actual] else { return false };
        if self.windows.has_only_late_times(&self.world.borrow().fs, expected, actual) {
            return true;
        }
        expected.stat().map(|stat| stat.id) == actual.stat().map(|stat| stat.id)
            && self.is_excused(path, expected)
            && self.is_excused(path, actual)
    }

    fn is_excused(&self, path: &RelPath, seen: &Seen) -> bool {
        let Some(stat) = seen.stat() else { return false };
        let world = self.world.borrow();
        let is_unheard_copy = world.system.reports_every_link()
            && world.ports.is_unheard_copy(&world.fs, stat);
        let has_unknown_change = world.fs.object_of(stat).is_some_and(|file| {
            self.hidden_links.contains(&file) || self.held_writes.contains(&file)
        });
        // <llm-prose>
        // `has_unknown_change` applies only to covered files, because a check finds
        // changes without events in uncovered ones anyway.
        // </llm-prose>
        is_unheard_copy
            || (has_unknown_change && self.engine.uncovered().get(path).is_none())
    }

    fn check_promises(
        &mut self,
        synced: Result<(), RootUnavailable>,
        touched: &Touched,
        mode: SyncMode,
    ) -> Result<(), String> {
        if let Err(error) = synced {
            return self.check_failure(error, touched);
        }
        self.store.check_invariants();
        self.reveal_links(touched, mode);
        // <llm-prose>
        // A check lists every directory on ReFS, so the view must have the late times
        // afterward. A crawl reads the whole tree again, so we drop older excuses except
        // for `hidden_links` files that changed during it.
        // </llm-prose>
        match mode {
            SyncMode::Check | SyncMode::Crawl => self.windows.late_times.clear(),
            SyncMode::Normal | SyncMode::Events | SyncMode::EventsOnly => {}
        }
        if self.has_crawled() {
            self.windows.late_times.clear();
            self.held_writes.clear();
            self.hidden_links.retain(|file| touched.objects.contains(file));
        }
        self.fold(mode)?;
        self.check_owed(mode)?;
        self.check_links(touched)?;
        // <llm-prose>
        // Because a kqueue's notes are never late, names must still be right even when
        // events are late.
        // </llm-prose>
        if !self.unheard.is_empty() {
            self.check_names(touched, mode)?;
        }
        let real = {
            let world = self.world.borrow();
            match world.root_ino() {
                Ok(root) => Some(self.walk_visible(&world.fs, root)),
                Err(_) if !touched.is_empty() => None,
                Err(error) => {
                    return Err(format!("root is gone but sync passed: {error}"));
                }
            }
        };
        if let Some(real) = real {
            let seen = self.view();
            self.check_fresh(&real, &seen, touched, mode)?;
            self.read_reported_files(&real, &seen, touched, mode)?;
        }
        self.check_reasons_fit_system()?;
        if touched.is_empty() {
            self.check_leaks()?;
            self.check_reasons(mode)?;
            self.check_watches()?;
        }
        Ok(())
    }

    fn check_errors_are_visible(
        &self,
        touched: &Touched,
        mode: SyncMode,
    ) -> Result<(), String> {
        let world = self.world.borrow();
        let Ok(root) = world.root_ino() else { return Ok(()) };
        let real = self.walk_visible(&world.fs, root);
        let seen = self.view();
        // <llm-prose>
        // We check `unreadable_paths` instead of `seen`, because callers receive this
        // list with every result regardless of their query filters.
        // </llm-prose>
        let unreadable: BTreeMap<_, _> =
            self.store.unreadable_paths().into_iter().collect();
        let Observed { falsely_gone, failed_looks, .. } = self.engine.platform();
        let has_failed_look = |path: &RelPath| {
            let error = unreadable.get(path);
            error.is_some() && error == failed_looks.get(path)
        };
        for path in self.wrong_paths(&real, &seen, touched, mode) {
            let expected = real.get(&path);
            let actual = seen.get(&path);
            let mut above = iter::successors(Some(path.clone()), RelPath::parent);
            let is_excused = above.any(|above| {
                has_failed_look(&above)
                    || (actual.is_none() && falsely_gone.contains(&above))
            });
            if !is_excused {
                return Err(format!(
                    "P5: {path:?} is {expected:?}, but the view has {actual:?} and no \
                     error"
                ));
            }
        }
        Ok(())
    }

    fn check_failure(
        &self,
        error: RootUnavailable,
        touched: &Touched,
    ) -> Result<(), String> {
        // <llm-prose>
        // Operating systems differ in whether they can open an unreadable root, so a sync
        // doesn't have to fail on one.
        // </llm-prose>
        if !touched.contains(&RelPath::root())
            && self.world.borrow().has_readable_root()
            && !self.engine.platform().has_failed_at_root
        {
            return Err(format!("sync failed although the root is there: {error:?}"));
        }
        Ok(())
    }

    fn named_by_events(&self) -> BTreeSet<RelPath> {
        let observed = self.engine.platform();
        let named = observed.hints.iter().filter(|hint| {
            let is_unknown = observed.gone_short_names.contains(&hint.path)
                && !observed.hinted.contains(&hint.path)
                && !self.is_in_journal(&hint.path);
            hint.evidence == Evidence::Event && !is_unknown
        });
        named.map(|hint| hint.path.clone()).collect()
    }

    // <llm-prose>
    /// Returns whether a journal record that watchy read in this sync names the file. A record
    /// about a directory isn't enough, because watchy then only looks at its own state.
    ///
    /// The journal lacks changes from before watchy started to read it, and loses records if
    /// it is deleted and created again.
    // </llm-prose>
    fn is_in_journal(&self, path: &RelPath) -> bool {
        let stat = |path: &RelPath| self.store.get(path)?.stat().copied();
        let Some(dir) = path.parent().and_then(|dir| stat(&dir)) else { return false };
        let Some(file) = stat(path).filter(|stat| stat.kind != FileKind::Dir) else {
            return false;
        };
        self.engine.platform().changed_dirs.iter().any(|changed| match changed {
            ChangedDirs::Ids(dirs) => match dirs.get(&dir.id) {
                Some(ChangedFiles::Ids(files)) => files.contains(&ListedId::of(file.id)),
                Some(ChangedFiles::Many) => true,
                None => false,
            },
            ChangedDirs::All => false,
        })
    }

    fn fold(&mut self, mode: SyncMode) -> Result<(), String> {
        self.check_unreadable_paths()?;
        // <llm-prose>
        // `waiting_caller` requires this sync to report every path in `named`. We clear
        // `named` after a loss because the engine may have dropped their hints, and we
        // skip adding event paths when hints are pending because those hints arrived
        // during this sync.
        // </llm-prose>
        let mut named = mem::take(&mut self.named_in_failed_syncs);
        if self.engine.lost_events().is_some() {
            named.clear();
        } else if !self.engine.has_pending() {
            named.extend(self.named_by_events());
        }
        self.waiting_caller
            .fold(&self.store, mode, &named)
            .map_err(|error| format!("waiting caller: {error}"))?;
        let store = &self.store;
        self.syncs += 1;
        if self.syncs.is_multiple_of(3) {
            self.slow_caller
                .fold(store, Doubts::Include)
                .map_err(|error| format!("slow caller: {error}"))?;
        }
        let mut reported = mem::take(&mut self.unread);
        let news = self.caller.fold(store, Doubts::Include)?;
        match news {
            Folded::Delta(paths) => {
                self.owed.settle(&paths);
                reported.extend(paths);
            }
            Folded::Fresh => {
                self.owed.clear();
                reported.extend(self.caller.folded.keys().cloned());
                self.contents.clear();
            }
        }
        self.open_files(reported);
        Ok(())
    }

    fn open_files(&mut self, reported: BTreeSet<RelPath>) {
        let mut world = self.world.borrow_mut();
        for path in reported {
            let Some(State::Leaf { stat: reported, .. }) = self.store.get(&path) else {
                self.contents.remove(&path);
                continue;
            };
            match OpenedFile::open(&world.fs, &path) {
                Some(opened) if opened.stat == reported => {
                    self.contents.insert(path.clone(), opened.version);
                    let file = world.fs.object_of(&opened.stat);
                    let file = file.expect("the file was just opened");
                    if world.look_alikes.contains(&file) {
                        self.cached.remove(&path);
                    }
                    if opened.stat.nlink == 1 {
                        world.look_alikes.remove(&file);
                    }
                }
                Some(_) | None => {
                    self.contents.remove(&path);
                    self.unread.insert(path);
                }
            }
        }
    }

    // <llm-prose>
    /// This checks changes that finished before the sync, even if the same path changed
    /// again since.
    // </llm-prose>
    fn check_owed(&self, mode: SyncMode) -> Result<(), String> {
        let world = self.world.borrow();
        let looks_at_uncovered = match mode {
            SyncMode::Normal | SyncMode::Events | SyncMode::EventsOnly => false,
            SyncMode::Check | SyncMode::Crawl => true,
        };
        let overdue = self.owed.overdue(
            &self.store,
            &world.name_changes,
            self.windows.reads_journal(),
            looks_at_uncovered,
        );
        match overdue {
            Some(Report { path, sign }) => Err(format!(
                "P3: a change of {path:?} was over before the sync, and the caller never \
                 heard of it ({sign:?})"
            )),
            None => Ok(()),
        }
    }

    fn check_fresh(
        &mut self,
        real: &BTreeMap<RelPath, Seen>,
        seen: &BTreeMap<RelPath, Seen>,
        touched: &Touched,
        mode: SyncMode,
    ) -> Result<(), String> {
        let wrong = self.wrong_paths(real, seen, touched, mode);
        if wrong.is_empty() {
            let is_outdated = |path: &RelPath| {
                real.get(path) != seen.get(path) && self.unheard.contains(path)
            };
            self.outdated_syncs += usize::from(real.keys().any(is_outdated));
            return Ok(());
        }
        let [expected, actual] = [real, seen].map(|tree| {
            let mut tree = tree.clone();
            tree.retain(|path, _| wrong.contains(path));
            tree
        });
        Err(diff("P1: real tree and view", &expected, &actual))
    }

    // <llm-prose>
    /// If the system clock moves back during a sync, a new `A` can reuse the inode number
    /// and timestamps of a deleted `a`, so on a case-insensitive volume a stat of `a`
    /// shows no change.
    // </llm-prose>
    fn is_touched(&self, path: &RelPath, touched: &Touched) -> bool {
        touched.contains(path)
            || (self.has_setback
                && self.world.borrow().fs.ignores_case()
                && touched.contains_spelling(path))
    }

    fn wrong_paths(
        &self,
        real: &BTreeMap<RelPath, Seen>,
        seen: &BTreeMap<RelPath, Seen>,
        touched: &Touched,
        mode: SyncMode,
    ) -> BTreeSet<RelPath> {
        let paths: BTreeSet<&RelPath> = real.keys().chain(seen.keys()).collect();
        let mut wrong = BTreeSet::new();
        for path in paths {
            let expected = real.get(path);
            let actual = seen.get(path);
            if expected == actual
                || self.is_touched(path, touched)
                || self.unheard.contains(path)
            {
                continue;
            }
            if self.is_known_limit(path, expected, actual)
                || self.is_unnoticed_mount(path, expected, actual)
                || self.is_left_to_check(path, real, seen, mode)
            {
                let counts = match mode {
                    SyncMode::Normal | SyncMode::Check | SyncMode::Crawl => true,
                    SyncMode::Events | SyncMode::EventsOnly => false,
                };
                self.excused_paths.set(self.excused_paths.get() + usize::from(counts));
            } else {
                wrong.insert(path.clone());
            }
        }
        wrong
    }

    fn walk_visible(&self, fs: &SimFs, root: Ino) -> BTreeMap<RelPath, Seen> {
        let mut found = walk(fs, root);
        self.leave_out_hidden(&mut found);
        found
    }

    fn view(&self) -> BTreeMap<RelPath, Seen> {
        let mut found = visible(&self.store);
        self.leave_out_hidden(&mut found);
        found
    }

    // <llm-prose>
    /// illumos and macOS may report a mount on a directory only to a process watching it.
    // </llm-prose>
    fn is_unnoticed_mount(
        &self,
        path: &RelPath,
        expected: Option<&Seen>,
        actual: Option<&Seen>,
    ) -> bool {
        let world = self.world.borrow();
        let has_mount_table = match world.system {
            System::Linux => true,
            System::MacOs | System::Illumos | System::Windows => false,
        };
        let is_dir = |seen: Option<&Seen>| {
            seen.and_then(Seen::stat).is_some_and(|stat| stat.kind == FileKind::Dir)
        };
        let entry = world.fs.dirent(&SimPath::in_root(path));
        !has_mount_table
            && self.is_unopened(path)
            && is_dir(expected)
            && is_dir(actual)
            && entry.is_ok_and(|entry| world.changed_mounts.contains(&entry.place()))
    }

    fn is_unopened(&self, path: &RelPath) -> bool {
        self.hidden.as_ref().is_some_and(|hidden| {
            hidden.visibility.hides_contents() && *path == hidden.path
        })
    }

    // <llm-prose>
    /// For an unopened directory, only the ID and kind have to be right.
    // </llm-prose>
    fn leave_out_hidden(&self, tree: &mut BTreeMap<RelPath, Seen>) {
        let Some(hidden) = &self.hidden else { return };
        tree.retain(|path, _| hidden.is_reported(path));
        if hidden.visibility.hides_contents()
            && let Some(Seen::Known { stat, listing_error }) = tree.get_mut(&hidden.path)
            && stat.kind == FileKind::Dir
        {
            let time = Timestamp { secs: 0, nanos: 0 };
            *stat = Stat {
                size: 0,
                nlink: 0,
                permissions: Permissions::new(0),
                uid: Uid(0),
                gid: Gid(0),
                mtime: time,
                ctime: time,
                ..*stat
            };
            *listing_error = None;
        }
    }

    fn check_names(&self, touched: &Touched, mode: SyncMode) -> Result<(), String> {
        let world = self.world.borrow();
        let Ok(root) = world.root_ino() else { return Ok(()) };
        let real = self.walk_visible(&world.fs, root);
        let seen = self.view();
        #[derive(Debug, PartialEq, Eq)]
        enum NamedFile {
            Leaf { id: FileId, kind: FileKind, nlink: Option<u64> },
            Other(Seen),
        }
        let find = |tree: &BTreeMap<RelPath, Seen>, path: &RelPath| {
            tree.get(path).map(|seen| match seen {
                Seen::Known { stat, .. } if stat.kind != FileKind::Dir => {
                    let is_excused = self.is_hidden_link(&world.fs, stat)
                        || (self.unheard.contains(path)
                            && self.has_returned_link(&world.fs, stat));
                    let nlink = (!is_excused).then_some(stat.nlink);
                    NamedFile::Leaf { id: stat.id, kind: stat.kind, nlink }
                }
                Seen::Known { .. } | Seen::Failed(_) => NamedFile::Other(seen.clone()),
            })
        };
        let is_untouched = |path: &&RelPath| !self.is_touched(path, touched);
        for path in real.keys().chain(seen.keys()).filter(is_untouched) {
            let expected = find(&real, path);
            let actual = find(&seen, path);
            if expected != actual && !self.is_left_to_check(path, &real, &seen, mode) {
                return Err(format!(
                    "P1: the name {path:?} is {expected:?}, but the view has {actual:?}"
                ));
            }
        }
        Ok(())
    }

    fn check_unreadable_paths(&self) -> Result<(), String> {
        let listed: BTreeMap<_, _> = self.store.unreadable_paths().into_iter().collect();
        let unread: BTreeMap<_, _> = everything(&self.store)
            .into_iter()
            .filter_map(|(path, state)| Some((path, state.error()?)))
            .collect();
        let is_told = |path: &RelPath| match &self.hidden {
            Some(hidden) => {
                !hidden.visibility.hides_contents() || hidden.is_reported(path)
            }
            None => true,
        };
        let mut expected = unread.clone();
        expected.retain(|path, _| is_told(path));
        if listed != expected {
            return Err(format!(
                "unreadable paths: {listed:?}, but the view has {expected:?}"
            ));
        }
        let is_left = |path: &RelPath| {
            let reason = self.engine.uncovered().get(path);
            !reason.is_some_and(|reason| looks_at(SyncMode::Normal, reason))
        };
        if let Some(path) = unread.keys().find(|path| is_left(path)) {
            return Err(format!(
                "{path:?} can't be read, and no query looks at it again"
            ));
        }
        Ok(())
    }

    fn check_leaks(&self) -> Result<(), String> {
        let world = self.world.borrow();
        let all = everything(&self.store);
        let paths = all.len();
        let dirs = all.values().filter(|state| state.is_dir()).count();
        let watches = world.inotify.watch_count();
        let kqueue = world.kqueues.first();
        let registrations = kqueue.map_or(0, KqueueKernel::registration_count);
        let associations = world.ports.association_count();
        if watches > dirs || registrations > dirs || associations > paths {
            return Err(format!(
                "leaked: {watches} watches and {registrations} registrations for {dirs} \
                 directories, and {associations} associations for {paths} paths"
            ));
        }
        let platform = &self.engine.platform().platform;
        let known = all.keys().filter(|path| platform.reports_names(path)).count();
        if known != registrations {
            return Err(format!("{registrations} are registered, and not {known}"));
        }
        let mut uncovered = self.engine.uncovered().iter();
        if let Some((path, _)) =
            uncovered.find(|(path, _)| self.store.get(path).is_none())
        {
            return Err(format!("leaked: {path:?} is uncovered, but isn't in the view"));
        }
        let mut counts: BTreeMap<Uncovered, usize> = BTreeMap::new();
        for (_, reason) in self.engine.uncovered().iter() {
            *counts.entry(reason).or_default() += 1;
        }
        if counts != *self.engine.uncovered().counts() {
            return Err(format!("{counts:?} are uncovered, but not counted like that"));
        }
        Ok(())
    }

    // <llm-prose>
    /// Checks P3 for file contents and verifies that new contents get a new tick, even
    /// across a fresh result.
    // </llm-prose>
    fn read_reported_files(
        &mut self,
        real: &BTreeMap<RelPath, Seen>,
        seen: &BTreeMap<RelPath, Seen>,
        touched: &Touched,
        mode: SyncMode,
    ) -> Result<(), String> {
        let world = self.world.borrow();
        let mut cacheable = Vec::new();
        for (path, state) in seen {
            let opened = OpenedFile::open(&world.fs, path);
            let current = opened.map(|opened| opened.version);
            // <llm-prose>
            // A rollback can restore different contents with the same metadata.
            // </llm-prose>
            let looks_alike = opened.is_some_and(|opened| {
                state.stat() == Some(&opened.stat)
                    && world
                        .fs
                        .object_of(&opened.stat)
                        .is_some_and(|file| world.look_alikes.contains(&file))
            });
            let is_excused = || {
                looks_alike
                    || self.unread.contains(path)
                    || touched.contains(path)
                    || self.unheard.contains(path)
                    || self.is_excused(path, state)
                    || self.is_left_to_check(path, real, seen, mode)
            };
            if self.contents.get(path).copied() != current && !is_excused() {
                return Err(format!(
                    "P3: {path:?} has contents {current:?}, but the caller was last told to \
                     read it at {:?}",
                    self.contents.get(path),
                ));
            }
            let record = self.store.record(path).expect("the view has the path");
            let tick = record.changed().tick;
            let Some(opened) = opened.filter(|opened| state.stat() == Some(&opened.stat))
            else {
                continue;
            };
            let cached = self.cached.get(path);
            if cached
                .is_none_or(|(old, version)| *old != tick || *version == opened.version)
            {
                cacheable.push((path.clone(), (tick, opened.version)));
            } else if !is_excused() {
                return Err(format!(
                    "{path:?} has other contents, but it still has the tick {tick:?}"
                ));
            }
        }
        drop(world);
        self.cached.extend(cacheable);
        Ok(())
    }
}

#[derive(Debug)]
pub struct SavedRun<P> {
    world: World,
    checker: Checker<P>,
}

impl<P: Clone> SavedRun<P> {
    pub fn new(checker: Checker<P>) -> Self {
        let world = checker.world.borrow().clone();
        Self { world, checker }
    }

    pub fn resume<F, R>(&mut self, run: F) -> R
    where
        F: FnOnce(&mut Checker<P>) -> R,
    {
        // <llm-prose>
        // The checker's cloned handles and wakers go to the current world, so we restore
        // the world before cloning.
        // </llm-prose>
        self.checker.world.borrow_mut().restore(&self.world);
        run(&mut self.checker.clone())
    }
}

fn answers_a_query(mode: SyncMode) -> bool {
    match mode {
        SyncMode::Normal | SyncMode::Events | SyncMode::Check | SyncMode::Crawl => true,
        SyncMode::EventsOnly => false,
    }
}
