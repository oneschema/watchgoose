// SPDX-License-Identifier: MPL-2.0

use super::{
    EngineMistake,
    changed_dirs::{ChangedDirsInView, KeptChanges},
    spellings::{Spelled, SpellingIndex},
    unlisted::UnlistedNames,
    work::{Work, WorkList},
};
use crate::{
    clock::{ClockWatch, Moment, Setback},
    errno::{Errno, ErrnoKind},
    full_crawls::FullCrawls,
    path::{Name, RelPath},
    platform::{
        Barrier, Coverage, Hint, ListError, ListedId, Looked, LossReason, MountState,
        Platform, Scope,
    },
    stat::{FileId, FileKind, Stat},
    store::{
        DirsVersion, Evidence, Listing, NodeId, Removed, State, Store, Tick, UnixTime,
    },
    uncovered::{LookedAtBy, Uncovered, UncoveredPaths},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    mem,
    time::Duration,
};
use thiserror::Error;

// <llm-prose>
// Without a minimum, a small tree would soon prune tombstones and return fresh results
// instead of deltas.
// </llm-prose>
const MIN_TOMBSTONES: usize = 10_000;

const MIN_PENDING_PATHS: usize = 65_536;

// <llm-prose>
/// How much of the tree a sync examines, in addition to the root and any hinted paths.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncMode {
    // <llm-prose>
    /// The default mode for queries. It behaves like `Events`, and also looks at paths
    /// uncovered by the operating system's design (see [`Uncovered`]).
    // </llm-prose>
    #[default]
    Normal,
    // <llm-prose>
    /// Waits at the barrier and follows event hints, crawling if events may have been
    /// lost. Uncovered paths can still be out of date afterwards.
    // </llm-prose>
    Events,
    // <llm-prose>
    /// Collects only events that have already arrived. If events were lost, it leaves the
    /// crawl to a later sync.
    // </llm-prose>
    EventsOnly,
    // <llm-prose>
    /// A _background check_, which is like `Events` and also looks at every uncovered
    /// path.
    // </llm-prose>
    Check,
    // <llm-prose>
    /// Reads the whole tree, so it finds changes even if no event reports them. It
    /// doesn't wait at the barrier.
    // </llm-prose>
    Crawl,
}

// <llm-prose>
/// Why a sync crawled the tree.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CrawlReason {
    // <llm-prose>
    /// No sync had crawled the tree successfully yet. Every mode crawls then, including
    /// `SyncMode::EventsOnly`.
    // </llm-prose>
    FirstSync,
    Requested,
    // <llm-prose>
    /// Events may have been lost.
    // </llm-prose>
    EventsLost(LossReason),
    // <llm-prose>
    /// The root was replaced with another directory, or its owner, group, permissions, or
    /// ACL may have changed, which can change which files watchy can read below it.
    // </llm-prose>
    RootChanged,
}

// <llm-prose>
/// Returned when a sync can't open or read the root. Later syncs try again.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("the watched root directory can't be reached: {0}")]
pub struct RootUnavailable(pub Errno);

// <llm-prose>
/// Events were lost, or may have been, and no sync has crawled since.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LostEvents {
    pub reason: LossReason,
    // <llm-prose>
    /// The loss can hide only changes that finished after this tick's sync started. It's
    /// `Tick(0)` if the tree has never been crawled.
    // </llm-prose>
    pub since: Tick,
}

// <llm-prose>
/// How a path in the file system differs from the view. Tests pass it to
/// `Engine::will_find`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difference {
    // <llm-prose>
    /// The path refers to a different file or directory than in the view.
    // </llm-prose>
    Identity,
    Metadata,
    // <llm-prose>
    /// A directory's metadata matches the view, but a name in it was added or removed, or
    /// now refers to a different file.
    // </llm-prose>
    Names,
}

// <llm-prose>
/// Keeps one root's view up to date. The caller owns the `Store` and passes it into each
/// sync.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Engine<P> {
    pub(super) platform: P,
    pub(super) uncovered: UncoveredPaths,
    // <llm-prose>
    /// Files whose other hard links the current sync still needs to stat. Adding a hard
    /// link `c` to a file at `a` and `b` changes all three ctimes, while the event names
    /// only `c`.
    ///
    /// Each value is the path already statted in this sync, or `None` if a name was
    /// removed from the view or now refers to another file.
    // </llm-prose>
    relinked: BTreeMap<FileId, Option<RelPath>>,
    clock: ClockWatch,
    lost_events: Option<LossReason>,
    // <llm-prose>
    /// The tick of the last successful sync that waited at the barrier or crawled, or
    /// `None` before the first crawl succeeds.
    ///
    /// An `EventsOnly` sync usually does neither and doesn't count, because on macOS an
    /// event for an earlier change may not have arrived yet.
    // </llm-prose>
    complete_until: Option<Tick>,
    last_crawl: Option<CrawlReason>,
    made_up_for: Option<LossReason>,
    pub(super) pending: WorkList,
    suspects: Vec<RelPath>,
    pub(super) changed_dirs: ChangedDirsInView,
    work_since_events: usize,
    pub(super) limits: Limits,
    mistake: Option<EngineMistake>,
    pub(super) full_crawls: FullCrawls,
    refused_dir: Option<RelPath>,
}

impl<P: Platform> Engine<P> {
    pub fn new(platform: P) -> Self {
        Self {
            platform,
            uncovered: UncoveredPaths::default(),
            relinked: BTreeMap::new(),
            clock: ClockWatch::default(),
            lost_events: None,
            complete_until: None,
            last_crawl: None,
            changed_dirs: ChangedDirsInView::default(),
            made_up_for: None,
            pending: WorkList::default(),
            suspects: Vec::new(),
            work_since_events: 0,
            limits: Limits::default(),
            mistake: None,
            full_crawls: FullCrawls::Allow,
            refused_dir: None,
        }
    }

    // <llm-prose>
    /// Sets which directories the engine refuses. By default, it reads all of them.
    // </llm-prose>
    pub fn set_full_crawls(&mut self, full_crawls: FullCrawls) {
        self.full_crawls = full_crawls;
    }

    // <llm-prose>
    /// Returns the first directory that the engine refused because of
    /// [`set_full_crawls`](Self::set_full_crawls).
    ///
    /// The sync stops there, so its view is incomplete. The caller must discard the view
    /// and the engine, even if the sync succeeded.
    // </llm-prose>
    pub fn refused_dir(&self) -> Option<&RelPath> {
        self.refused_dir.as_ref()
    }

    #[cfg(feature = "mistakes")]
    pub fn set_mistake(&mut self, mistake: Option<EngineMistake>) {
        self.mistake = mistake;
    }

    pub(super) fn makes(&self, mistake: EngineMistake) -> bool {
        cfg!(feature = "mistakes") && self.mistake == Some(mistake)
    }

    // <llm-prose>
    /// Sets [`Limits`]. Tests lower them so a small tree can reach them.
    // </llm-prose>
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    // <llm-prose>
    /// Returns true if hints are waiting for the next sync.
    ///
    /// Nothing wakes the caller for hints a sync leaves behind, so check this after each
    /// sync. Lost events aren't included because `SyncMode::EventsOnly` doesn't recover
    /// from them, which would make a caller using that mode sync repeatedly.
    // </llm-prose>
    pub fn has_pending(&self) -> bool {
        !self.pending.0.is_empty()
    }

    // <llm-prose>
    /// Returns `Some` while the view may be missing changes due to lost events. The next
    /// sync crawls unless its mode is `SyncMode::EventsOnly`.
    // </llm-prose>
    pub fn lost_events(&self) -> Option<LostEvents> {
        let since = self.complete_until.unwrap_or_default();
        self.lost_events.map(|reason| LostEvents { reason, since })
    }

    // <llm-prose>
    /// Returns the uncovered paths. Which ones can be out of date depends on the last
    /// sync's [`SyncMode`].
    // </llm-prose>
    pub fn uncovered(&self) -> &UncoveredPaths {
        &self.uncovered
    }

    // <llm-prose>
    /// Returns true if the next check is certain to find `difference` at `path` because
    /// either:
    ///
    /// - Lost events will make the check crawl.
    /// - A pending hint or uncovered path will make the check look there.
    ///
    /// Events the platform hasn't reported yet, such as a pending kqueue note, are
    /// ignored.
    // </llm-prose>
    pub fn will_find(&self, path: &RelPath, difference: Difference) -> bool {
        let has_scope = |path: &RelPath, scope| {
            self.pending.0.get(path).is_some_and(|work| work.scope >= scope)
                || self.uncovered.get(path).is_some_and(|reason| reason.scope() >= scope)
        };
        let is_near = match difference {
            Difference::Identity | Difference::Metadata => {
                has_scope(path, Scope::Stat)
                    || path.parent().is_some_and(|dir| has_scope(&dir, Scope::Shallow))
            }
            Difference::Names => has_scope(path, Scope::Shallow),
        };
        self.lost_events.is_some()
            || is_near
            || path.ancestors().any(|ancestor| has_scope(&ancestor, Scope::Subtree))
    }

    // <llm-prose>
    /// Returns whether `peek` would find an event (see `Platform::has_arrived`).
    ///
    /// Callers need to poll this only when `Platform::TICK` is `Some` (on Windows). When
    /// it is, they poll at that interval, or less often while a root is quiet (see
    /// `Platform::TICK`).
    // </llm-prose>
    pub fn has_arrived(&mut self) -> bool {
        self.platform.has_arrived()
    }

    // <llm-prose>
    /// Looks for changes without waiting for events and returns whether a sync is due
    /// (see `Platform::peek`).
    ///
    /// On Windows, the volume's change journal reports changes anywhere on the volume.
    /// Those make a sync due only if `store` has that directory or the set of directory
    /// IDs isn't current.
    // </llm-prose>
    pub fn peek(&mut self, store: &Store) -> bool {
        let has_events = self.platform.peek();
        if !self.platform.has_changed_dirs() {
            return has_events;
        }
        let has_ours = self.peek_changed_dirs(store);
        has_events || has_ours
    }

    // <llm-prose>
    /// This is for tests.
    // </llm-prose>
    pub fn platform(&self) -> &P {
        &self.platform
    }

    // <llm-prose>
    /// This is for tests.
    // </llm-prose>
    pub fn platform_mut(&mut self) -> &mut P {
        &mut self.platform
    }

    // <llm-prose>
    /// Returns why the last sync crawled, or `None` if it didn't. This doesn't change if
    /// a sync fails when first opening or reading the root.
    // </llm-prose>
    pub fn last_crawl(&self) -> Option<CrawlReason> {
        self.last_crawl
    }

    // <llm-prose>
    /// Returns why events couldn't be used, if the last sync succeeded and crawled to
    /// recover from that. The sync may have noticed the problem itself, and the first
    /// crawl doesn't count.
    // </llm-prose>
    pub fn made_up_for(&self) -> Option<LossReason> {
        self.made_up_for
    }

    // <llm-prose>
    /// Updates the view and records changes under a new tick.
    ///
    /// `mode` determines which changes that finished before the call appear in the view
    /// afterwards:
    ///
    /// - `Check` and `Crawl`: all of them.
    /// - `Normal`: all except changes to paths uncovered by a defect in the operating
    ///   system (see [`Uncovered`]).
    /// - `Events`: all except changes to uncovered paths.
    /// - `EventsOnly`: none are guaranteed.
    ///
    /// See "Known limits" in `docs/design.md` for exceptions. For example, on macOS,
    /// every mode except `Crawl` can miss a change while the system is far behind on
    /// delivering events.
    ///
    /// Fails only if the root can't be opened or read. Other paths that can't be read are
    /// recorded in the view as unreadable.
    // </llm-prose>
    pub fn sync(
        &mut self,
        mode: SyncMode,
        store: &mut Store,
    ) -> Result<(), RootUnavailable> {
        let prepared = self.prepare(mode, store)?;
        self.apply(prepared, store)
    }

    // <llm-prose>
    /// Runs the first half of a sync, collecting events (possibly waiting at the barrier)
    /// and opening the root.
    ///
    /// Pass the result to `apply`. What callers see in `store` stays the same unless this
    /// fails, which advances `store` to a new tick.
    // </llm-prose>
    pub fn prepare(
        &mut self,
        mode: SyncMode,
        store: &mut Store,
    ) -> Result<PreparedSync<P::Root>, RootUnavailable> {
        self.made_up_for = None;
        if let Some(setback) = self.check_clock().1 {
            store.distrust(setback);
        }
        // <llm-prose>
        // If `open_root` ran before the barrier, something mounted over the root in
        // between would be reported by the barrier only once, and we would read the old
        // directory.
        // </llm-prose>
        let mut hints = Vec::new();
        let barrier = match mode {
            SyncMode::Normal | SyncMode::Events | SyncMode::Check => {
                self.platform.barrier(&mut hints)
            }
            SyncMode::EventsOnly | SyncMode::Crawl => {
                self.platform.collect_hints(&mut hints)
            }
        };
        self.note_hints(barrier, hints, store);
        self.note_changed_dirs(store);
        let root = self.platform.open_root();
        self.note_own_hints(store);
        // <llm-prose>
        // A failed sync still advances the tick, so a caller with an earlier clock learns
        // what this sync found out, such as lost events.
        // </llm-prose>
        let root = root.map_err(|error| {
            self.suspects.clear();
            store.advance();
            RootUnavailable(error)
        })?;
        Ok(PreparedSync { mode, root })
    }

    fn check_clock(&mut self) -> (Moment, Option<Setback>) {
        let now = self.platform.moment();
        (now, self.clock.check(now))
    }

    fn looks_at(&self, mode: SyncMode, reason: Uncovered) -> bool {
        match mode {
            SyncMode::Normal if self.makes(EngineMistake::SkipsUncovered(reason)) => {
                false
            }
            SyncMode::Normal => match reason.looked_at_by() {
                LookedAtBy::QueriesAndChecks => true,
                LookedAtBy::OnlyChecks => false,
            },
            SyncMode::Check => true,
            SyncMode::Events | SyncMode::EventsOnly | SyncMode::Crawl => false,
        }
    }

    // <llm-prose>
    /// `apply` already handled the root, so we skip it here.
    // </llm-prose>
    fn add_uncovered(&self, mode: SyncMode, store: &Store, work: &mut WorkList) {
        // <llm-prose>
        // On macOS, there can be a hundred thousand paths for a reason that queries skip.
        // </llm-prose>
        if !self.uncovered.counts().keys().any(|reason| self.looks_at(mode, *reason)) {
            return;
        }
        for (path, reason) in self.uncovered.iter() {
            if self.looks_at(mode, reason) && !path.is_root() {
                let scope = Self::check_scope(path, reason, store);
                work.add(path.clone(), scope, Evidence::Look);
            }
        }
    }

    fn check_scope(path: &RelPath, reason: Uncovered, store: &Store) -> Scope {
        // <llm-prose>
        // For a racy directory, a later change to its names can leave its metadata
        // unchanged, so a stat isn't enough. `Scope::Listing` doesn't rely on metadata,
        // so it stays unchanged.
        // </llm-prose>
        let is_racy_dir = || match store.get(path) {
            Some(State::Dir { is_racy, .. }) => is_racy,
            Some(
                State::Leaf { .. } | State::UnreadableDir { .. } | State::StatFailed(_),
            )
            | None => false,
        };
        match reason.scope() {
            Scope::Stat if is_racy_dir() => Scope::Shallow,
            scope @ (Scope::Stat | Scope::Listing | Scope::Shallow | Scope::Subtree) => {
                scope
            }
        }
    }

    fn crawl_reason(&self, mode: SyncMode) -> Option<CrawlReason> {
        match mode {
            SyncMode::Crawl if self.makes(EngineMistake::SkipsRequestedCrawl) => None,
            SyncMode::Crawl => Some(CrawlReason::Requested),
            SyncMode::Normal
            | SyncMode::Events
            | SyncMode::EventsOnly
            | SyncMode::Check
                if self.complete_until.is_none() =>
            {
                Some(CrawlReason::FirstSync)
            }
            SyncMode::Normal | SyncMode::Events | SyncMode::Check => {
                self.lost_events.map(CrawlReason::EventsLost)
            }
            SyncMode::EventsOnly => None,
        }
    }

    // <llm-prose>
    /// Runs the second half of a sync, reading the file system and updating `store`.
    ///
    /// If reading the root fails at the start, the view stays unchanged. Marking the root
    /// unreadable would make everything below it unreachable, possibly only because the
    /// process briefly ran out of file descriptors.
    ///
    /// This can also fail later if re-listing the root fails. A file in the root whose
    /// stat returned `ENOENT` or `ENOTDIR` is then missing until a later sync, even if it
    /// exists.
    // </llm-prose>
    pub fn apply(
        &mut self,
        prepared: PreparedSync<P::Root>,
        store: &mut Store,
    ) -> Result<(), RootUnavailable> {
        let PreparedSync { mode, root: root_dir } = prepared;
        let crawl = self.crawl_reason(mode);
        store.advance();
        let mut pass = Pass::new(root_dir);
        let root = RelPath::root();
        // <llm-prose>
        // Examining the root and reading events during the sync can add new hints. If
        // this sync's hints and changes stayed in `self`, the total could exceed
        // `Limits::pending_paths` and `limit_hints` would drop work this sync still
        // needs.
        // </llm-prose>
        let mut hinted = mem::take(&mut self.pending);
        pass.changes = mem::take(&mut self.changed_dirs.kept);
        let suspects = mem::take(&mut self.suspects);
        let named_by_events: Vec<(RelPath, Scope)> = hinted
            .0
            .iter()
            .filter(|(_, work)| work.evidence == Evidence::Event)
            .map(|(path, work)| (path.clone(), work.scope))
            .collect();
        let Work { scope, evidence } = self.root_work(mode, crawl, store);
        hinted.add(root.clone(), scope, evidence);
        let root_work = hinted.0.remove(&root).expect("the root was just added");
        // <llm-prose>
        // Clearing `lost_events` before reading anything preserves any new loss noticed
        // during the crawl.
        // </llm-prose>
        let recovers_from = if crawl.is_some() { self.lost_events.take() } else { None };
        if let Err(error) = self.examine(&mut pass, store, root, root_work) {
            if !self.makes(EngineMistake::ForgetsFailedSync) {
                self.lost_events = self.lost_events.max(recovers_from);
                self.pending.append(hinted);
                self.changed_dirs.kept.append(pass.changes, self.limits.changed_ids);
            }
            return Err(error);
        }
        pass.work.append(hinted);
        let look = |path| Hint { path, scope: Scope::Stat, evidence: Evidence::Look };
        pass.work.add_hints(suspects.into_iter().map(look), store);
        // <llm-prose>
        // Doubted files' timestamps are usually old enough to trust by now, so
        // re-statting them keeps the next crawl from doubting them again.
        // </llm-prose>
        if mode == SyncMode::Check && crawl.is_none() {
            let doubted = store.doubted_nodes().into_iter().map(|id| store.path_of(id));
            pass.work.add_hints(doubted.map(look), store);
        }
        // <llm-prose>
        // A crawl reads every path anyway. It still needs the hints above, because a path
        // an event named counts as changed even if it looks unchanged.
        // </llm-prose>
        if crawl.is_none() {
            self.add_uncovered(mode, store, &mut pass.work);
        }

        let outcome = self.run(&mut pass, store);
        let root_changed = pass.reads_whole_tree.then_some(CrawlReason::RootChanged);
        self.last_crawl = crawl.or(root_changed);
        self.note_transients(store, &mut pass.spellings, named_by_events);
        let (now, setback) = self.check_clock();
        if let Some(setback) = setback {
            // <llm-prose>
            // This sync may have mistaken a write after the setback for the old state. If
            // no event reports the write, no later sync looks at the file, so we record
            // the doubt now.
            // </llm-prose>
            for node in store.distrust(setback) {
                store.doubt(node);
                self.note_work(store);
            }
        }
        if outcome.is_ok() && mode == SyncMode::Check {
            self.announce_doubts(store);
        }
        // <llm-prose>
        // A change made after a caller read the system clock must not get an earlier
        // timestamp than the caller saw. We read the system clock only after looking at
        // everything, and call `check_clock` so `ClockWatch::highest` accounts for a
        // setback.
        // </llm-prose>
        let time = UnixTime(self.clock.highest(now).secs);
        // <llm-prose>
        // Before the first complete sync, or between a loss and now, paths may have come
        // and gone unseen.
        // </llm-prose>
        let has_gap = self.complete_until.is_none()
            || recovers_from.is_some_and(LossReason::loses_events);
        if outcome.is_ok() && has_gap && !self.makes(EngineMistake::KeepsHistory) {
            store.forget_history(time);
        } else {
            store.record_time(time);
        }
        self.limit_tombstones(store);
        // <llm-prose>
        // Refreshing this set now keeps it current for polls until the next sync.
        // </llm-prose>
        if self.changed_dirs.dir_ids.is_some() && !self.makes(EngineMistake::KeepsDirIds)
        {
            self.changed_dirs.refresh(store);
        }
        match outcome {
            Ok(()) => {
                let is_first = crawl == Some(CrawlReason::FirstSync);
                self.made_up_for = recovers_from.filter(|_| !is_first);
                let is_complete = match mode {
                    SyncMode::Normal
                    | SyncMode::Events
                    | SyncMode::Check
                    | SyncMode::Crawl => true,
                    SyncMode::EventsOnly => crawl.is_some(),
                };
                if is_complete {
                    self.complete_until = Some(store.now());
                }
            }
            Err(_) => self.lost_events = self.lost_events.max(recovers_from),
        }
        outcome
    }

    fn root_work(
        &self,
        mode: SyncMode,
        crawl: Option<CrawlReason>,
        store: &Store,
    ) -> Work {
        // <llm-prose>
        // After some losses, everything counts as changed because a new file system can
        // look identical to the old one, and the daemon reuses a file's hash while its
        // tick is unchanged.
        // </llm-prose>
        let may_look_the_same = self.lost_events.is_some_and(|reason| {
            reason == LossReason::TooManyPaths
                || reason.loses_events() && self.platform.can_miss_new_root()
        }) && !self.makes(EngineMistake::KeepsTicksAfterLoss);
        let (scope, evidence) = match crawl {
            None => (Scope::Stat, Evidence::Look),
            Some(_) if may_look_the_same => (Scope::Subtree, Evidence::Event),
            Some(_) => (Scope::Subtree, Evidence::Look),
        };
        let root = RelPath::root();
        let uncovered_scope = match self.uncovered.get(&root) {
            Some(reason) if self.looks_at(mode, reason) => {
                Self::check_scope(&root, reason, store)
            }
            Some(_) | None => Scope::Stat,
        };
        Work { scope: scope.max(uncovered_scope), evidence }
    }

    // <llm-prose>
    /// Only checks announce doubts, so the scheduler must keep running checks while
    /// `Store::has_doubts` is true.
    // </llm-prose>
    fn announce_doubts(&mut self, store: &mut Store) {
        if self.makes(EngineMistake::KeepsDoubts) {
            return;
        }
        for node in store.doubted_nodes() {
            store.announce_doubt(node);
            self.note_work(store);
        }
    }

    // <llm-prose>
    // An event can name a path this sync didn't find. A caller may have seen what was
    // there, so we record a tombstone. If the path is or was a directory, deleted paths
    // below it may have come back for a while and disappeared again (for example, if
    // their directory was moved away and back), so we record their tombstones again as
    // new deletions.
    // </llm-prose>
    fn note_transients(
        &mut self,
        store: &mut Store,
        spellings: &mut SpellingIndex,
        named_by_events: Vec<(RelPath, Scope)>,
    ) {
        let mut tops = BTreeSet::new();
        for (path, scope) in named_by_events {
            self.note_work(store);
            if store.listed(&path).is_some() {
                if scope == Scope::Subtree {
                    tops.insert(path);
                }
                continue;
            }
            let Spelled { listed, in_known_dirs } = spellings.find(store, &path);
            tops.extend(listed);
            for gone in in_known_dirs.into_iter().chain([path]) {
                if tops.insert(gone.clone()) && store.listed(&gone).is_none() {
                    store.note_transient(&gone);
                }
            }
        }
        if self.makes(EngineMistake::KeepsOldTombstones) {
            return;
        }
        // <llm-prose>
        // `tops` is sorted in path order, so each directory immediately precedes its
        // descendants.
        // </llm-prose>
        let mut searched: Option<RelPath> = None;
        for top in tops {
            if searched.as_ref().is_some_and(|above| top.is_at_or_below(above)) {
                continue;
            }
            let mut pending = store.start_transients(&top);
            while store.note_next_transient(&mut pending) {
                self.note_work(store);
            }
            searched = Some(top);
        }
    }

    // <llm-prose>
    /// Drops tombstones whose deletion was detected at least `min_age` ago. A caller that
    /// asks for changes since before a dropped deletion gets a fresh result.
    ///
    /// Unless `min_age` is zero, a tombstone can stay up to two seconds longer, plus an
    /// eighth of the time between two syncs or as much as the system clock was set back.
    // </llm-prose>
    pub fn forget_deleted(&mut self, min_age: Duration, store: &mut Store) {
        if min_age.is_zero() {
            return store.prune_tombstones_until(UnixTime(i64::MAX));
        }
        // <llm-prose>
        // Both times are truncated to whole seconds, so we round `min_age` up and add
        // one. For example, 10.9 and 12.0 look 2 seconds apart after only 1.1.
        // </llm-prose>
        let secs = min_age.saturating_add(Duration::from_nanos(1_999_999_999)).as_secs();
        let min_age = i64::try_from(secs).unwrap_or(i64::MAX);
        let time = self.platform.moment().clock.secs.saturating_sub(min_age);
        store.prune_tombstones_until(UnixTime(time));
    }

    // <llm-prose>
    // Errors don't stop the loop because this sync's hints are already in `pass.work`, so
    // returning early would lose them.
    // </llm-prose>
    fn run(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
    ) -> Result<(), RootUnavailable> {
        let mut outcome = Ok(());
        loop {
            while self.refused_dir.is_none()
                && let Some((path, work)) = pass.work.0.pop_first()
            {
                if let Err(error) = self.examine(pass, store, path, work) {
                    outcome = Err(error);
                }
                self.note_work(store);
            }
            if self.relinked.is_empty() || self.refused_dir.is_some() {
                return outcome;
            }
            self.revisit_aliases(pass, store);
        }
    }

    // <llm-prose>
    // Draining events during a long sync keeps the kernel's queue from overflowing. Any
    // hints or lost events stay queued for a later sync, even during a crawl, because
    // this sync may have already read the affected paths before they changed.
    // </llm-prose>
    fn collect_for_next_sync(&mut self, store: &Store) {
        self.work_since_events = 0;
        let mut hints = Vec::new();
        let barrier = self.platform.collect_hints(&mut hints);
        self.note_hints(barrier, hints, store);
        self.note_own_hints(store);
    }

    // <llm-prose>
    /// Run this right after a platform call, before handling its result, so the result
    /// can override `Uncovered::Unregistered`. Only paths in the view get marked, because
    /// the platform can give up a new directory before the view has it.
    // </llm-prose>
    pub(super) fn note_own_hints(&mut self, store: &Store) {
        let mut hints = Vec::new();
        self.platform.take_own_hints(&mut hints);
        for Hint { path, .. } in &hints {
            if store.get(path).is_some() {
                self.uncovered.insert_if_wider(path.clone(), Uncovered::Unregistered);
            }
        }
        self.note_hints(Ok(()), hints, store);
    }

    fn note_lost_events(&mut self, reason: LossReason) {
        self.lost_events = self.lost_events.max(Some(reason));
    }

    // <llm-prose>
    /// Tells the next sync to look at all of `paths`. Callers use this when somebody saw
    /// that those paths aren't as `store` says.
    ///
    /// Each path is looked at with `Evidence::Look`, so it counts as changed if its
    /// metadata changed, or if its recorded timestamps were still racy (even if it looks
    /// the same). If the next sync fails, the caller must pass the paths again.
    // </llm-prose>
    pub fn look_again(&mut self, paths: Vec<RelPath>) {
        self.suspects = paths;
    }

    fn note_hints(&mut self, barrier: Barrier, hints: Vec<Hint>, store: &Store) {
        if let Err(reason) = barrier {
            self.note_lost_events(reason);
        }
        self.pending.add_hints(hints, store);
        self.limit_hints(store);
    }

    pub(super) fn limit_hints(&mut self, store: &Store) {
        // <llm-prose>
        // Dropping hints forces every caller into a fresh result, so by default we do it
        // only once hints would take roughly as much memory as the view.
        // </llm-prose>
        let as_many_as_live = || store.live_len().max(MIN_PENDING_PATHS);
        let limit = self.limits.pending_paths.unwrap_or_else(as_many_as_live);
        let limit =
            if self.makes(EngineMistake::DropsHintsEarly) { limit / 2 } else { limit };
        if self.pending.0.len() > limit {
            self.pending.0.clear();
            // <llm-prose>
            // The crawl that is due now handles what `changed_dirs` kept. A running sync
            // keeps its own in `Pass::changes` because that crawl comes too late for it.
            // </llm-prose>
            self.changed_dirs.kept = KeptChanges::default();
            self.note_lost_events(LossReason::TooManyPaths);
        }
    }

    fn limit_tombstones(&mut self, store: &mut Store) {
        let as_many_as_live = || store.live_len().max(MIN_TOMBSTONES);
        let limit = self.limits.tombstones.unwrap_or_else(as_many_as_live);
        while store.tombstone_count() > limit {
            store.prune_oldest_tombstone();
            self.note_work(store);
        }
        store.compact();
    }

    fn examine(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        work: Work,
    ) -> Result<(), RootUnavailable> {
        let Some(node) = pass.find(store, &path) else {
            return self.examine_missing(pass, store, path, work);
        };

        let looked = self.platform.stat(&mut pass.root, &path);
        self.note_own_hints(store);
        let looked = match looked {
            Ok(looked) => looked,
            Err(error) => {
                return self.record_stat_failure(pass, store, path, node, work, error);
            }
        };
        let Looked { stat, coverage, mount, .. } = looked;
        let work = match mount {
            MountState::Same => work,
            MountState::Replaced => {
                Work { scope: Scope::Subtree, evidence: Evidence::Event }
            }
        };
        if stat.kind != FileKind::Dir {
            self.put_leaf(store, path, node, work, looked);
            return Ok(());
        }

        if store.hides_contents(node) {
            self.put_unopened_dir(pass, store, path, node, work, looked);
            return Ok(());
        }

        let old = store.state(node);
        let access = |stat: &Stat| (stat.id, stat.permissions, stat.uid, stat.gid);
        let (is_known, has_changed) = match old {
            Some(State::Dir { stat: old, .. }) => {
                (access(&old) == access(&stat), old != stat)
            }
            Some(
                State::Leaf { .. } | State::UnreadableDir { .. } | State::StatFailed(_),
            )
            | None => (false, true),
        };
        let scope = match (is_known, work.evidence) {
            // <llm-prose>
            // Permissions can change without altering owner, group, or mode (for example
            // through an ACL), so an event for the directory rereads the whole subtree.
            // </llm-prose>
            (false, _) | (true, Evidence::Event) => Scope::Subtree,
            (true, Evidence::Look | Evidence::Names) => match work.scope {
                // <llm-prose>
                // A name may have been added or removed without a hint yet. `Shallow`
                // also stats children because a listing doesn't show a file replaced by
                // another with the same name.
                // </llm-prose>
                Scope::Stat if has_changed => Scope::Shallow,
                scope @ (Scope::Stat
                | Scope::Listing
                | Scope::Shallow
                | Scope::Subtree) => scope,
            },
        };
        if scope == Scope::Stat {
            // <llm-prose>
            // Calling `put` with the unchanged state could clear `is_racy`, and then a
            // check wouldn't know it needs to list the directory.
            //
            // `Coverage::Events` from a stat doesn't clear `Uncovered`, because the
            // platform starts watching a directory only when it lists it.
            // </llm-prose>
            if let Coverage::Uncovered(reason) = coverage {
                self.uncovered.insert_if_wider(path, reason);
            } else if self.makes(EngineMistake::CoversUnlistedDirs) {
                self.uncovered.remove(&path);
            }
            return Ok(());
        }
        let work = Work { scope, ..work };
        self.examine_dir(pass, store, path, node, work, looked)
    }

    fn examine_missing(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        work: Work,
    ) -> Result<(), RootUnavailable> {
        // <llm-prose>
        // The view may hold the file under another spelling (FSEvents can report `readme`
        // for `README`), or the file may be new. We list the parent instead of statting
        // `path` because on a case-insensitive volume, statting `readme` also finds
        // `README`.
        // </llm-prose>
        for spelling in pass.spellings.find(store, &path).listed {
            pass.work.add(spelling, work.scope, work.evidence);
        }
        let parent = path.parent().expect("the root is always listed");
        let has_aliases = self.platform.has_unlisted_names()
            && store.unopened_above(&path).is_none()
            && !self.makes(EngineMistake::IgnoresUnlistedNames);
        if has_aliases {
            return self.examine_unlisted(pass, store, path, work);
        }
        if !pass.listed.contains(&parent) {
            pass.work.add(parent, Scope::Listing, Evidence::Look);
        }
        Ok(())
    }

    fn examine_dir(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        node: NodeId,
        work: Work,
        looked: Looked,
    ) -> Result<(), RootUnavailable> {
        let Looked { observed, stat, .. } = looked;
        let Work { scope, evidence } = work;
        let listed = self.platform.list(&mut pass.root, &path, self.full_crawls);
        self.note_own_hints(store);
        let listed = match listed {
            Ok(listed) => listed,
            Err(ListError::NeedsFullCrawls) => {
                self.refused_dir = Some(path);
                return Ok(());
            }
            Err(ListError::Failed(error)) if error.kind() == ErrnoKind::Gone => {
                return self.record_stat_failure(pass, store, path, node, work, error);
            }
            Err(ListError::Failed(error)) if path.is_root() => {
                return Err(self.retry_root(work, error));
            }
            Err(ListError::Failed(error)) => {
                self.remove_children(store, node);
                self.uncovered.insert(path.clone(), Uncovered::Unreadable);
                let state = State::unreadable_dir(stat, observed, error);
                self.put(store, node, state, evidence);
                return Ok(());
            }
        };
        // <llm-prose>
        // Removing names below can read events, which may force the platform to stop
        // watching this directory, so we record `listed.coverage` first.
        // </llm-prose>
        let may_hide_changes = match self.uncovered.get(&path) {
            Some(
                Uncovered::Refused(_)
                | Uncovered::NoEvents
                | Uncovered::Unreadable
                | Uncovered::SeveralLinks
                | Uncovered::MountPoint
                | Uncovered::Unsettled
                | Uncovered::Unregistered
                | Uncovered::KeepsChanging,
            ) => true,
            // <llm-prose>
            // Only deletions go unreported here, and listing the directory finds them.
            // </llm-prose>
            Some(Uncovered::UnreportedDeletes) | None => false,
        };
        self.set_coverage(&path, listed.coverage);
        // <llm-prose>
        // Another process can replace the directory or mount something on it between the
        // stat and the listing.
        // </llm-prose>
        let (scope, evidence) = match listed.mount {
            MountState::Replaced => (Scope::Subtree, Evidence::Event),
            MountState::Same if listed.stat.id != stat.id => (Scope::Subtree, evidence),
            // <llm-prose>
            // Changes while the directory was uncovered may have had no event, even if it
            // is covered now.
            // </llm-prose>
            MountState::Same if may_hide_changes => (scope.max(Scope::Shallow), evidence),
            MountState::Same => (scope, evidence),
        };
        let state = State::dir(listed.stat, observed);
        self.put(store, node, state, evidence);
        // <llm-prose>
        // `store.list` updates the view, so we must find replaced names first.
        // </llm-prose>
        let replaced = self.replaced_names(store, node, &listed.ids);
        let Listing { added, gone } = store.list(node, &listed.names);
        for name in gone {
            self.remove(store, name);
        }
        for name in replaced {
            pass.work.add(path.join(&name), Scope::Subtree, Evidence::Event);
        }
        let scope = self.add_changed_files(pass, store, &path, node, &listed, scope);
        if !added.is_empty() {
            pass.spellings.forget(&path);
        }
        match scope {
            Scope::Subtree => {
                pass.reads_whole_tree |= path.is_root();
                // <llm-prose>
                // Another directory may have been here for a while, and a caller may have
                // read its files.
                // </llm-prose>
                let evidence = match evidence {
                    Evidence::Event if self.makes(EngineMistake::ReportsOnlyTheTop) => {
                        Evidence::Look
                    }
                    Evidence::Event => Evidence::Event,
                    Evidence::Names | Evidence::Look => Evidence::Look,
                };
                for name in &listed.names {
                    pass.work.add(path.join(name), Scope::Subtree, evidence);
                }
            }
            Scope::Shallow => {
                for name in &listed.names {
                    pass.work.add(path.join(name), Scope::Stat, Evidence::Look);
                }
                for name in added {
                    pass.work.add(path.join(name), Scope::Subtree, Evidence::Look);
                }
            }
            Scope::Stat | Scope::Listing => {
                for name in added {
                    pass.work.add(path.join(name), Scope::Subtree, Evidence::Look);
                }
            }
        }
        pass.listed.insert(path);
        Ok(())
    }

    // <llm-prose>
    /// A platform includes IDs in a listing only if they match what stat returns. A
    /// mismatch means another file was there, even if a stat right after sees the old
    /// file again, because a program can swap a file in and back out while we look.
    // </llm-prose>
    fn replaced_names(
        &self,
        store: &Store,
        dir: NodeId,
        ids: &BTreeMap<Name, ListedId>,
    ) -> Vec<Name> {
        if self.makes(EngineMistake::IgnoresListedIds) {
            return Vec::new();
        }
        let is_same = |listed: ListedId, known: FileId| {
            if self.makes(EngineMistake::ComparesHalfIds) {
                listed.ino == known.ino
            } else {
                listed == ListedId::of(known)
            }
        };
        let known = |name: &Name| {
            let child = store.listed_in(dir, name)?;
            Some(store.state(child)?.stat()?.id)
        };
        ids.iter()
            .filter_map(|(name, listed)| {
                let known = known(name)?;
                (!is_same(*listed, known)).then(|| name.clone())
            })
            .collect()
    }

    fn put_unopened_dir(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        node: NodeId,
        work: Work,
        looked: Looked,
    ) {
        let Looked { observed, stat, .. } = looked;
        // <llm-prose>
        // We leave this directory unopened so the platform doesn't watch trees like
        // `.git/objects`, which alone can hold hundreds of thousands of files. The path
        // may have been watched before as something else.
        // </llm-prose>
        self.platform.stop_watching(&path);
        self.uncovered.remove(&path);
        let is_root = path.is_root();
        pass.listed.insert(path);
        let state = State::dir(stat, observed);
        let old = store.state(node);
        if is_root {
            // <llm-prose>
            // Every sync stats the root, so a plain look that finds nothing new doesn't
            // count as a change while its timestamps are still racy. Once they are older,
            // we record it again and it counts once more, because a name may have changed
            // without altering them.
            // </llm-prose>
            let is_unchanged = old.is_some_and(|old| old.looks_like(&state));
            let is_only_a_look =
                work.scope == Scope::Stat && work.evidence == Evidence::Look;
            if !(is_unchanged && is_only_a_look && state.is_racy()) {
                self.put(store, node, state, work.evidence);
            }
            return;
        }
        let is_inside = old.is_some_and(|old| {
            old.differs_only_by_contents(&state)
                || (self.makes(EngineMistake::IgnoresUnopenedDirs) && old.is_dir())
        });
        // <llm-prose>
        // A new size, link count, mtime, or ctime usually means only that something
        // inside changed, which we don't report for an unopened directory. However, it
        // can also be a different directory with the same file ID:
        //
        // - If the parent changed in this sync, a new directory could have reused the old
        //   inode number.
        // - If something is mounted here, it can be the root of another volume. A
        //   volume's root has a fixed inode number, and the volume can get the old device
        //   number.
        // </llm-prose>
        let may_be_another = store.parent_has_changed_now(node)
            || store.parent_device(node) != Some(stat.id.dev);
        match work.evidence {
            Evidence::Look | Evidence::Names if is_inside && !may_be_another => {
                store.refresh_dir(node, stat, state.is_racy());
            }
            Evidence::Look | Evidence::Names | Evidence::Event => {
                self.put(store, node, state, work.evidence);
            }
        }
    }

    fn put_leaf(
        &mut self,
        store: &mut Store,
        path: RelPath,
        node: NodeId,
        work: Work,
        looked: Looked,
    ) {
        let Looked { observed, stat, coverage, mount: _ } = looked;
        self.remove_children(store, node);
        let old_state = store.state(node);
        // <llm-prose>
        // Directories intentionally yield `None`. A new file can reuse a deleted
        // directory's inode number and link count, which would otherwise make it look
        // unchanged.
        // </llm-prose>
        let old_links = match old_state {
            Some(State::Leaf { stat, .. }) => Some((stat.id, stat.nlink)),
            Some(
                State::Dir { .. } | State::UnreadableDir { .. } | State::StatFailed(_),
            )
            | None => None,
        };
        // <llm-prose>
        // Finding the other names (see `relinked`) scans the whole view, so we don't do
        // it after every write.
        // </llm-prose>
        let was_name_changed =
            work.evidence == Evidence::Event && work.scope >= Scope::Subtree;
        let links_may_differ =
            was_name_changed || old_links != Some((stat.id, stat.nlink));
        if stat.nlink > 1 && links_may_differ {
            self.relinked.insert(stat.id, Some(path.clone()));
        }
        // <llm-prose>
        // A program can still hold the file open through a deleted link, and writes to it
        // generate events under that old name, so the file stays uncovered even when only
        // one name remains.
        // </llm-prose>
        let is_same_file = old_links.is_some_and(|(old, _)| old == stat.id);
        let had_several_links =
            is_same_file && self.uncovered.get(&path) == Some(Uncovered::SeveralLinks);
        // <llm-prose>
        // Setting coverage and then changing it would copy a path group shared with a
        // snapshot, so we set it in one step.
        // </llm-prose>
        let coverage = match coverage {
            Coverage::Uncovered(Uncovered::Refused(_)) => coverage,
            Coverage::Events | Coverage::Uncovered(_)
                if stat.nlink > 1 || had_several_links =>
            {
                Coverage::Uncovered(Uncovered::SeveralLinks)
            }
            Coverage::Events | Coverage::Uncovered(_) => coverage,
        };
        self.set_coverage(&path, coverage);
        self.put(store, node, State::leaf(stat, observed), work.evidence);
    }

    fn record_stat_failure(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        node: NodeId,
        work: Work,
        error: Errno,
    ) -> Result<(), RootUnavailable> {
        if path.is_root() {
            return Err(self.retry_root(work, error));
        }
        let listed_by = match error.kind() {
            ErrnoKind::Gone if !pass.vanished.contains(&path) => path.parent(),
            ErrnoKind::Gone | ErrnoKind::Denied | ErrnoKind::Busy | ErrnoKind::Other => {
                None
            }
        };
        if let Some(parent) = listed_by {
            pass.vanished.insert(path);
            self.remove(store, node);
            // <llm-prose>
            // Usually the name was deleted before the stat, but a listing can also keep
            // returning it. Re-listing the parent tells those apart, and a second failure
            // marks the name unreadable.
            //
            // We do this only once per parent per sync, so a program that keeps creating
            // temporary files can't keep the sync from finishing.
            // </llm-prose>
            if pass.listed_again.insert(parent.clone()) {
                pass.work.add(parent, Scope::Listing, Evidence::Look);
            } else {
                self.uncovered.insert_if_wider(parent, Uncovered::KeepsChanging);
            }
            return Ok(());
        }
        if self.makes(EngineMistake::BlamesDirectory)
            && let Some(parent) = path.parent().filter(|parent| !parent.is_root())
            && let Some(node) = pass.find(store, &parent)
        {
            return self.record_stat_failure(pass, store, parent, node, work, error);
        }
        self.remove_children(store, node);
        self.platform.forget(&path);
        self.uncovered.insert(path, Uncovered::Unreadable);
        self.put(store, node, State::StatFailed(error), work.evidence);
        if self.makes(EngineMistake::FailsForAnyPath) {
            return Err(RootUnavailable(error));
        }
        Ok(())
    }

    // <llm-prose>
    /// The platform may have stopped watching the root, so the next sync rereads the
    /// whole tree. We also preserve `work`'s scope and evidence because the platform
    /// reports a new file system only once.
    // </llm-prose>
    fn retry_root(&mut self, work: Work, error: Errno) -> RootUnavailable {
        self.pending.add(RelPath::root(), Scope::Subtree, work.evidence);
        RootUnavailable(error)
    }

    // <llm-prose>
    /// We can't stop searching after finding as many names as the file has links, because
    /// some of them may be out of date.
    ///
    /// Searching once per file per sync is enough. The sync stats every name it finds or
    /// later adds, and any link created or deleted meanwhile generates its own event.
    // </llm-prose>
    fn revisit_aliases(&mut self, pass: &mut Pass<P::Root>, store: &Store) {
        let mut relinked = mem::take(&mut self.relinked);
        relinked.retain(|id, _| pass.searched.insert(*id));
        if relinked.is_empty() {
            return;
        }
        let mut by_id: HashMap<FileId, Vec<RelPath>> = HashMap::new();
        for (id, path) in store.leaves_with_ids(|id| relinked.contains_key(&id)) {
            by_id.entry(id).or_default().push(path);
        }
        for (id, paths) in by_id {
            if let [path] = &paths[..]
                && relinked[&id].as_ref() == Some(path)
            {
                continue;
            }
            for path in paths {
                // <llm-prose>
                // A program may still have the file open through a link that was already
                // created and deleted.
                // </llm-prose>
                self.uncovered.note_several_links(path.clone());
                if pass.revisited.insert(path.clone()) {
                    pass.work.add(path, Scope::Stat, Evidence::Look);
                }
            }
        }
    }

    fn set_coverage(&mut self, path: &RelPath, coverage: Coverage) {
        match coverage {
            Coverage::Events => self.uncovered.remove(path),
            Coverage::Uncovered(reason) => self.uncovered.insert(path.clone(), reason),
        }
    }

    fn put(&mut self, store: &mut Store, node: NodeId, state: State, evidence: Evidence) {
        let old = store.put(node, state, evidence);
        if old.map(|old| old.id) != state.stat().map(|stat| stat.id) {
            self.note_lost_link(old);
        }
    }

    fn remove_children(&mut self, store: &mut Store, dir: NodeId) {
        for name in store.children(dir) {
            self.remove(store, name);
        }
    }

    fn remove(&mut self, store: &mut Store, node: NodeId) {
        let mut removal = store.start_removal(node);
        while let Some(Removed { path, stat }) = store.remove_next(&mut removal) {
            self.note_lost_link(stat);
            self.uncovered.remove(&path);
            self.platform.forget(&path);
            self.note_work(store);
        }
    }

    // <llm-prose>
    /// Every loop in a sync over a possibly long list of paths must call this, or the
    /// kernel's event queue can overflow. On Linux, removing an inotify watch queues an
    /// event too.
    // </llm-prose>
    fn note_work(&mut self, store: &Store) {
        self.work_since_events += 1;
        if self.work_since_events >= self.limits.paths_between_events {
            self.collect_for_next_sync(store);
        }
    }

    fn note_lost_link(&mut self, last_known: Option<Stat>) {
        if let Some(stat) = last_known
            && stat.kind != FileKind::Dir
            && stat.nlink > 1
        {
            self.relinked.insert(stat.id, None);
        }
    }
}

// <llm-prose>
/// A sync that `Engine::prepare` has started and `Engine::apply` finishes.
// </llm-prose>
#[derive(Debug)]
pub struct PreparedSync<R> {
    mode: SyncMode,
    root: R,
}

// <llm-prose>
/// Limits on the engine's memory use and on how long a sync runs without reading events.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    // <llm-prose>
    /// Each time a sync has examined this many more paths, it reads the events that have
    /// arrived by then, so the operating system's event queue doesn't overflow.
    // </llm-prose>
    pub paths_between_events: usize,
    // <llm-prose>
    /// If more paths than this have pending hints, the engine drops all hints and treats
    /// that as lost events, triggering a crawl. `None` uses the count of existing
    /// non-hidden paths, with a minimum of `MIN_PENDING_PATHS`.
    // </llm-prose>
    pub pending_paths: Option<usize>,
    // <llm-prose>
    /// Maximum number of tombstones kept after a sync. `None` uses the count of existing
    /// non-hidden paths, with a minimum of `MIN_TOMBSTONES`.
    // </llm-prose>
    pub tombstones: Option<usize>,
    // <llm-prose>
    /// Maximum number of IDs of changed files kept between syncs (see
    /// `KeptChanges::add`).
    // </llm-prose>
    pub changed_ids: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // <llm-prose>
        // Examining 1,024 paths takes a few milliseconds. By default, Linux's inotify
        // queue has room for 16,384 events before it overflows
        // (`fs.inotify.max_queued_events`), and generating that many takes much longer.
        // </llm-prose>
        Self {
            paths_between_events: 1_024,
            pending_paths: None,
            tombstones: None,
            changed_ids: 65_536,
        }
    }
}

// <llm-prose>
/// `work` runs in path order, so a queued directory is examined before anything queued
/// below it.
// </llm-prose>
#[derive(Debug)]
pub(super) struct Pass<R> {
    pub(super) root: R,
    pub(super) work: WorkList,
    pub(super) listed: BTreeSet<RelPath>,
    vanished: BTreeSet<RelPath>,
    listed_again: BTreeSet<RelPath>,
    revisited: BTreeSet<RelPath>,
    searched: BTreeSet<FileId>,
    pub(super) spellings: SpellingIndex,
    pub(super) unlisted: UnlistedNames,
    reads_whole_tree: bool,
    pub(super) changes: KeptChanges,
    pub(super) used_changes: BTreeSet<RelPath>,
    last_parent: Option<(DirsVersion, RelPath, NodeId)>,
}

impl<R> Pass<R> {
    fn new(root: R) -> Self {
        Self {
            root,
            work: WorkList::default(),
            listed: BTreeSet::new(),
            vanished: BTreeSet::new(),
            listed_again: BTreeSet::new(),
            revisited: BTreeSet::new(),
            searched: BTreeSet::new(),
            spellings: SpellingIndex::default(),
            unlisted: UnlistedNames::default(),
            reads_whole_tree: false,
            changes: KeptChanges::default(),
            used_changes: BTreeSet::new(),
            last_parent: None,
        }
    }

    pub(super) fn find(&mut self, store: &Store, path: &RelPath) -> Option<NodeId> {
        let Some((parent, name)) = path.split_last() else { return Some(NodeId::ROOT) };
        let version = store.dirs_version();
        if let Some((known, dir, node)) = &self.last_parent
            && (*known, dir) == (version, &parent)
        {
            return store.listed_in(*node, &name);
        }
        let dir = store.listed(&parent)?;
        let node = store.listed_in(dir, &name)?;
        self.last_parent = Some((version, parent, dir));
        Some(node)
    }
}
