// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! In-memory snapshots of a watched root, returned by
//! [`LocalRoot::view`](crate::LocalRoot::view) for searches that [`Query`](crate::Query)
//! can't express.
// </llm-prose>

use crate::{
    clock::{Clock, WatchId},
    path_state::PathState,
    reasons::{CrawlReason, LossReason, Uncovered},
    runtime::now,
    schedule::{Requested, ViewFacts},
    stats::ViewSize,
    sync::UnreadablePath,
};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    time::{Duration, Instant},
};
pub use watchgoose_core::store::{Doubts, Forgotten, Past, Stamp, Tick, UnixTime, Which};
use watchgoose_core::{
    engine::{self, Engine, LostEvents, RootUnavailable, SyncMode},
    errno::Errno,
    path::{PathRef, RelPath},
    platform::{self, Platform, WatcherStats},
    stat::{FileKind, Stat},
    store::{Delta, HiddenPaths, Record, Records, Store},
    uncovered::UncoveredPaths,
};

// <llm-prose>
/// Gander's in-memory picture of a root and everything below it.
///
/// Syncs bring a view up to date, and anything a failed sync already found stays in the
/// view. Methods that return paths leave out paths hidden by
/// [`WatchOptions::ignore`](crate::WatchOptions::ignore), though
/// [`unreadable`](Self::unreadable) can still include some.
///
/// When gander can no longer read a directory `d`, `unreadable` lists `d` and the view
/// records `d/file` as deleted even though it may still exist. If `d/file` later turns
/// out to be gone, the view reports it again. In
/// [`WatchedRoot::query`](crate::WatchedRoot::query), the first removal has the reason
/// [`RemovalReason::Unreachable`](crate::RemovalReason::Unreachable) and the second has
/// [`RemovalReason::Gone`](crate::RemovalReason::Gone).
///
/// The view returned by `LocalRoot::view` is a _snapshot_ that later syncs don't change.
/// Cloning one is cheap, but holding onto a snapshot for a long time can take as much
/// memory as the view itself, so avoid collecting them.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct View {
    watch: WatchId,
    pub(crate) store: Store,
    last_news_at: Instant,
    basis: Basis,
    crawl: Option<engine::CrawlReason>,
    uncovered: UncoveredPaths,
    lost_events: Option<LostEvents>,
    last_loss: Option<Loss>,
    failing: Option<Failing>,
    watcher: WatcherStats,
}

impl View {
    pub(crate) fn new(hidden: Option<HiddenPaths>, now: Instant) -> Self {
        Self {
            watch: WatchId::random(),
            store: Store::with_hidden(hidden),
            last_news_at: now,
            basis: Basis::Unread,
            crawl: None,
            uncovered: UncoveredPaths::default(),
            lost_events: None,
            last_loss: None,
            failing: None,
            watcher: WatcherStats::default(),
        }
    }

    // <llm-prose>
    /// Returns the time spent reading the tree, excluding the wait for events. `started`
    /// is when the caller decided to sync.
    // </llm-prose>
    pub(crate) fn sync<P: Platform>(
        &mut self,
        mode: SyncMode,
        started: Instant,
        engine: &mut Engine<P>,
    ) -> Result<Duration, RootUnavailable> {
        let change_before = self.last_change();
        let was_synced = self.is_synced();
        let result = engine.prepare(mode, &mut self.store).and_then(|prepared| {
            let reading_since = Instant::now();
            let applied = engine.apply(prepared, &mut self.store);
            applied.map(|()| reading_since.elapsed())
        });
        self.basis = match result {
            Ok(_) => self.basis.after_success(mode, engine.last_crawl(), started),
            // <llm-prose>
            // Every change to the store that a caller can see advances `last_change`.
            // </llm-prose>
            Err(_) if self.last_change() == change_before => self.basis,
            Err(_) => self.basis.after_partial_change(),
        };
        self.uncovered = engine.uncovered().clone();
        self.note_losses(engine, !was_synced && self.is_synced());
        self.crawl = engine.last_crawl();
        self.failing = result.err().map(|RootUnavailable(error)| Failing {
            since: self.failing.map_or_else(now, |failing| failing.since),
            error,
        });
        self.watcher = engine.platform().watcher_stats();
        result
    }

    fn note_losses<P: Platform>(&mut self, engine: &Engine<P>, is_first_read: bool) {
        let lost_events = engine.lost_events();
        let lost = lost_events.map(|lost| lost.reason);
        let lost_before = self.lost_events.map(|lost| lost.reason);
        self.lost_events = lost_events;
        let made_up_for = engine.made_up_for();
        // <llm-prose>
        // A successful crawl makes up for earlier losses, so a loss now is a new one even
        // with the same reason. `made_up_for` doesn't include the first read.
        // </llm-prose>
        let has_another_loss = lost.is_some() && (made_up_for.is_some() || is_first_read);
        // <llm-prose>
        // Results report whether events were lost, so waiting callers need to hear about
        // it even if no file changed.
        // </llm-prose>
        if (lost != lost_before || has_another_loss)
            && !lost.is_some_and(|reason| self.is_known_uncertainty(reason))
        {
            self.store.note_news();
        }
        // <llm-prose>
        // One sync can both notice a loss and make up for it. Before the first successful
        // sync, nothing has been lost.
        // </llm-prose>
        if let Some(reason) = lost.or(made_up_for)
            && self.is_synced()
            && (lost_before != Some(reason) || has_another_loss)
            && !self.is_known_uncertainty(reason)
        {
            self.last_loss = Some(Loss { reason: reason.into(), noticed: self.clock() });
        }
    }

    // <llm-prose>
    /// We count an uncertain loss only once, because otherwise every sync in an illumos
    /// chroot would record a new one. Once gander can tell again, the platform reports
    /// another loss, so the next failure counts.
    // </llm-prose>
    fn is_known_uncertainty(&self, reason: platform::LossReason) -> bool {
        let last = self.last_loss.as_ref().map(|loss| &loss.reason);
        reason.is_uncertain() && last == Some(&reason.into())
    }

    // <llm-prose>
    /// `now` must be the time right before publishing the view, so `Wait::settle` is
    /// measured from when callers can see the change.
    // </llm-prose>
    pub(crate) fn note_news_since(&mut self, before: &Self, now: Instant) {
        if self.last_news() != before.last_news() {
            self.last_news_at = now;
        }
    }

    // <llm-prose>
    /// Returns when syncs started failing and the error from the latest failure, or
    /// `None` if the last sync succeeded.
    ///
    /// After a failed sync, the view still holds what earlier syncs found, and possibly
    /// part of what is new.
    // </llm-prose>
    pub fn failing(&self) -> Option<Failing> {
        self.failing
    }

    // <llm-prose>
    /// Returns `true` once a sync of this root has succeeded.
    ///
    /// Before that, the view may be missing some or all paths. Afterwards, paths can
    /// still be missing if a later sync fails halfway.
    // </llm-prose>
    pub fn is_synced(&self) -> bool {
        match self.basis {
            Basis::Unread => false,
            Basis::Torn | Basis::Whole { .. } => true,
        }
    }

    // <llm-prose>
    /// Returns `true` if the last sync that found anything failed halfway.
    ///
    /// While torn, the view can be missing existing files until a sync succeeds again.
    // </llm-prose>
    pub fn is_torn(&self) -> bool {
        match self.basis {
            Basis::Torn => true,
            Basis::Unread | Basis::Whole { .. } => false,
        }
    }

    pub(crate) fn has_recent_sync(
        &self,
        requested: Requested,
        now: Instant,
        age: Duration,
    ) -> bool {
        let Basis::Whole { events, normal, crawl } = self.basis else { return false };
        let started = match requested {
            Requested::Events => Some(events),
            Requested::Normal => normal,
            Requested::Crawl => crawl,
        };
        started.is_some_and(|started| now.saturating_duration_since(started) <= age)
    }

    pub(crate) fn facts(&self) -> ViewFacts {
        ViewFacts {
            is_failing: self.failing.is_some(),
            has_lost_events: self.lost_events.is_some(),
            // <llm-prose>
            // Doubts can outlive uncovered paths, and only a background check announces
            // them to waiting callers (see `File::has_doubt`).
            // </llm-prose>
            needs_check: !self.uncovered.is_empty() || self.store.has_doubts(),
            caught_up_at: match self.basis {
                Basis::Whole { events, .. } => Some(events),
                Basis::Unread | Basis::Torn => None,
            },
        }
    }

    pub fn clock(&self) -> Clock {
        self.clock_at(self.store.now())
    }

    pub(crate) fn clock_at(&self, tick: Tick) -> Clock {
        Clock { watch: self.watch, tick }
    }

    pub(crate) fn tick_of(&self, clock: Clock) -> Option<Tick> {
        (clock.watch == self.watch).then_some(clock.tick)
    }

    // <llm-prose>
    /// Returns the tick of the latest change visible to callers.
    ///
    /// Not every change ends a wait immediately (see
    /// [`last_news_at`](Self::last_news_at)). Changes that advance this tick are:
    ///
    /// - A change to an unhidden path, or to what [`unreadable`](Self::unreadable)
    ///   returns.
    /// - A change to the root's own metadata or names, even if the root is hidden.
    /// - Gander noticing that events were lost, or crawling after a loss.
    // </llm-prose>
    pub fn last_change(&self) -> Tick {
        self.store.last_change()
    }

    // <llm-prose>
    /// Returns `false` only when [`changed_after_tick`](Self::changed_after_tick) returns
    /// nothing for `tick`. This check is fast.
    // </llm-prose>
    pub fn has_changes_since(&self, tick: Tick) -> bool {
        self.last_change() > tick || self.has_doubts()
    }

    pub(crate) fn last_news(&self) -> Tick {
        self.store.last_news()
    }

    // <llm-prose>
    /// Returns when gander last found a change that ends waits, or when the view was
    /// created if it hasn't found one yet.
    ///
    /// [`Wait::settle`](crate::Wait::settle) is measured from this time. A query can list
    /// a file that doesn't end a wait yet, such as an _uncovered_ file (see
    /// [`Uncovered`]) with very recent timestamps even when nothing shows a change. Such
    /// a file ends a wait only after the next background check (see
    /// [`File::is_news_since`]).
    // </llm-prose>
    pub fn last_news_at(&self) -> Instant {
        self.last_news_at
    }

    pub(crate) fn has_doubts(&self) -> bool {
        self.store.has_doubts()
    }

    pub fn crawl(&self) -> Option<CrawlReason> {
        self.crawl.map(Into::into)
    }

    // <llm-prose>
    /// Counts _uncovered_ paths by reason.
    ///
    /// A path is uncovered when operating system events may not report every change to
    /// it, as on a network file system. See [`Uncovered`] for which reasons can make the
    /// view miss a change until the next background check.
    // </llm-prose>
    pub fn uncovered(&self) -> BTreeMap<Uncovered, usize> {
        let counts = self.uncovered.counts().iter();
        counts.map(|(reason, count)| ((*reason).into(), *count)).collect()
    }

    // <llm-prose>
    /// Returns every uncovered path and its reason, in no particular order, including
    /// hidden paths.
    // </llm-prose>
    pub fn uncovered_paths(&self) -> impl Iterator<Item = (&RelPath, Uncovered)> {
        self.uncovered.iter().map(|(path, reason)| (path, reason.into()))
    }

    // <llm-prose>
    /// Returns why `path` itself is uncovered.
    ///
    /// `None` doesn't mean events report every change to `path`. For example, an NFS file
    /// isn't listed, but its directory is.
    // </llm-prose>
    pub fn why_uncovered(&self, path: &RelPath) -> Option<Uncovered> {
        self.uncovered.get(path).map(Into::into)
    }

    // <llm-prose>
    /// Returns statistics about the watch as of the sync that produced this view.
    ///
    /// On Windows, these report whether gander is reading the volume's change journal.
    /// When it isn't, the view can miss changes (see
    /// [`JournalUse::Unusable`](crate::stats::JournalUse::Unusable)).
    // </llm-prose>
    pub fn watcher(&self) -> &WatcherStats {
        &self.watcher
    }

    // <llm-prose>
    /// Returns a clock if events were lost, or may have been lost, and no sync has
    /// crawled since.
    ///
    /// The loss can hide only changes that finished after the sync for that clock
    /// started. (On macOS, events can arrive late, so an older change can be hidden too.)
    // </llm-prose>
    pub fn events_lost_since(&self) -> Option<Clock> {
        self.lost_events.map(|lost| self.clock_at(lost.since))
    }

    // <llm-prose>
    /// Returns `true` if events were lost and no sync has crawled since.
    ///
    /// Unlike [`events_lost_since`](Self::events_lost_since), this stays `false` when
    /// loss is uncertain, because on some systems gander can never tell whether events
    /// were lost (see [`last_loss`](Self::last_loss)).
    // </llm-prose>
    pub fn lacks_changes(&self) -> bool {
        self.lost_events.is_some_and(|lost| !lost.reason.is_uncertain())
    }

    pub(crate) fn has_new_loss_since(&self, tick: Tick) -> bool {
        self.lost_events.is_some()
            && self.last_loss.as_ref().is_some_and(|loss| loss.noticed.tick() > tick)
    }

    // <llm-prose>
    /// Returns the latest loss that gander noticed, including times it couldn't use
    /// events for another reason.
    ///
    /// Unlike [`events_lost_since`](Self::events_lost_since), this stays set even after a
    /// sync makes up for the loss. When gander can never tell whether events were lost,
    /// as in an illumos chroot, it records that loss only once.
    // </llm-prose>
    pub fn last_loss(&self) -> Option<Loss> {
        self.last_loss.clone()
    }

    // <llm-prose>
    /// Returns the paths that gander couldn't read, in path order.
    ///
    /// Gander doesn't know what is below them.
    /// [`Visibility::Hidden`](crate::Visibility::Hidden) paths are included because paths
    /// below them may not be hidden, while
    /// [`Visibility::HiddenWithContents`](crate::Visibility::HiddenWithContents) paths
    /// aren't.
    // </llm-prose>
    pub fn unreadable(&self) -> Vec<UnreadablePath> {
        let paths = self.store.unreadable_paths().into_iter();
        paths.map(|(path, error)| UnreadablePath { path, error }).collect()
    }

    // <llm-prose>
    /// Returns how far back the view still remembers all deletions.
    ///
    /// Changes since a tick before [`Forgotten::through`] can be missing deleted paths,
    /// either because the view forgot them to save memory or because events were lost.
    // </llm-prose>
    pub fn forgotten(&self) -> Forgotten {
        self.store.forgotten()
    }

    // <llm-prose>
    /// Converts `time` into a tick so you can ask what changed since then. Every change
    /// gander found at `time` or later has a higher tick.
    // </llm-prose>
    pub fn last_tick_before(&self, time: UnixTime) -> Tick {
        self.store.last_tick_before(time)
    }

    // <llm-prose>
    /// Returns `true` if the root's own metadata or names may have changed after `tick`.
    ///
    /// A name directly in the root may then have come and gone without gander knowing
    /// which one, so a caller that reads files itself must list the root even when
    /// [`changed_after_tick`](Self::changed_after_tick) is empty.
    ///
    /// When the root isn't hidden, `changed_after_tick` includes it in this case. This
    /// method is for watches that hide the root.
    // </llm-prose>
    pub fn has_unnamed_root_changes_since(&self, tick: Tick) -> bool {
        self.store.root_changed_since(tick)
    }

    pub(crate) fn root_is_news_since(&self, tick: Tick) -> bool {
        self.store.root_is_news_since(tick)
    }

    // <llm-prose>
    /// Returns the count of existing unhidden paths, including directories and the root.
    // </llm-prose>
    pub fn path_count(&self) -> usize {
        self.store.live_len()
    }

    pub(crate) fn size(&self) -> ViewSize {
        let directories = self.store.live_dirs_len();
        ViewSize {
            files: self.store.live_len() - directories,
            directories,
            deleted: self.store.tombstone_count(),
        }
    }

    // <llm-prose>
    /// Returns `true` if the watch hides `path` (see [`HiddenPaths`]). Hidden paths
    /// aren't in the view even if they exist.
    // </llm-prose>
    pub fn is_hidden(&self, path: &RelPath) -> bool {
        self.store.is_hidden(path)
    }

    pub fn file(&self, path: &RelPath) -> Option<File<'_>> {
        self.store.record(path).map(File)
    }

    // <llm-prose>
    /// Walks `top` and everything below it in path order.
    // </llm-prose>
    pub fn files(&self, top: &RelPath, which: Which) -> Files<'_> {
        Files(self.store.records(top, which))
    }

    // <llm-prose>
    /// Returns the paths that changed after `clock`, newest first.
    ///
    /// This includes deleted paths, as well as paths created and deleted again after
    /// `clock` if an event named them.
    ///
    /// Returns `None` if the view doesn't know every change since `clock`. In that case,
    /// walk [`files`](Self::files) and forget any paths you know from earlier results
    /// that the walk doesn't return as existing. This happens when:
    ///
    /// - `clock` is from another watch.
    /// - `clock` is newer than this snapshot.
    /// - The view may have forgotten a path deleted after `clock` (see
    ///   [`forgotten`](Self::forgotten)).
    ///
    /// With [`Doubts::Include`], files where [`File::has_doubt`] is `true` are included
    /// even if they changed before `clock`, because a subscription may have left them out
    /// while still having a newer clock.
    // </llm-prose>
    pub fn changed_since(
        &self,
        clock: Clock,
        doubts: Doubts,
    ) -> Option<impl ExactSizeIterator<Item = (RelPath, File<'_>)>> {
        let tick = self.tick_of(clock)?;
        self.store
            .knows_changes_since(tick)
            .then(|| self.changed_after_tick(tick, doubts))
    }

    // <llm-prose>
    /// Like [`changed_since`](Self::changed_since), but takes a raw tick such as one from
    /// [`last_tick_before`](Self::last_tick_before).
    ///
    /// This doesn't warn if deleted paths are missing or if `tick` came from another
    /// watch, so compare `tick` against [`forgotten`](Self::forgotten) yourself.
    // </llm-prose>
    pub fn changed_after_tick(
        &self,
        tick: Tick,
        doubts: Doubts,
    ) -> impl ExactSizeIterator<Item = (RelPath, File<'_>)> {
        let records = self.store.records_since(tick, doubts).into_iter();
        records.map(|(path, record)| (path, File(record)))
    }

    // <llm-prose>
    /// Returns up to `count` of the most recently changed paths after `tick`, in no
    /// particular order.
    ///
    /// Like [`changed_after_tick`](Self::changed_after_tick) with [`Doubts::Include`],
    /// this can include files where [`File::has_doubt`] is `true` even if `tick` is
    /// newer. It is much faster than `changed_after_tick` when far more than `count`
    /// paths have changed.
    // </llm-prose>
    pub fn latest_changes(&self, tick: Tick, count: usize) -> Vec<(RelPath, File<'_>)> {
        let mut records: Vec<_> =
            self.store.unsorted_records_since(tick, Doubts::Include).collect();
        if records.len() > count {
            records.select_nth_unstable_by_key(count, |record| {
                Reverse(record.changed().tick)
            });
            records.truncate(count);
        }
        records.into_iter().map(|record| (record.path(), File(record))).collect()
    }
}

// <llm-prose>
/// Details of ongoing sync failures, returned by [`View::failing`].
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failing {
    pub since: Instant,
    pub error: Errno,
}

#[derive(Clone, Copy, Debug)]
enum Basis {
    Unread,
    Torn,
    // <llm-prose>
    /// These record when each sync started rather than ended, because a sync can miss
    /// changes made while it runs.
    // </llm-prose>
    Whole {
        events: Instant,
        normal: Option<Instant>,
        crawl: Option<Instant>,
    },
}

impl Basis {
    fn after_success(
        self,
        mode: SyncMode,
        crawl: Option<engine::CrawlReason>,
        started: Instant,
    ) -> Self {
        let (normal, last_crawl) = match self {
            Self::Whole { normal, crawl, .. } => (normal, crawl),
            Self::Unread | Self::Torn => (None, None),
        };
        let events = started;
        let started = Some(started);
        match mode {
            SyncMode::Crawl => Self::Whole { events, normal: started, crawl: started },
            SyncMode::Normal | SyncMode::Check => {
                Self::Whole { events, normal: started, crawl: last_crawl }
            }
            SyncMode::Events => Self::Whole { events, normal, crawl: last_crawl },
            // <llm-prose>
            // Queries can't reuse an `EventsOnly` sync because it neither waits for
            // events on macOS nor crawls after lost events. The first sync is the
            // exception because it crawls.
            // </llm-prose>
            SyncMode::EventsOnly if crawl == Some(engine::CrawlReason::FirstSync) => {
                Self::Whole { events, normal: started, crawl: last_crawl }
            }
            SyncMode::EventsOnly => self,
        }
    }

    fn after_partial_change(self) -> Self {
        match self {
            Self::Unread => Self::Unread,
            Self::Torn | Self::Whole { .. } => Self::Torn,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loss {
    pub reason: LossReason,
    // <llm-prose>
    /// The clock of the sync that noticed the loss.
    // </llm-prose>
    pub noticed: Clock,
}

// <llm-prose>
/// Walks part of a view one path at a time.
///
/// Each path is valid only until the next call to [`next`](Self::next), so this isn't an
/// [`Iterator`].
// </llm-prose>
#[derive(Debug)]
pub struct Files<'a>(Records<'a>);

impl<'a> Files<'a> {
    #[expect(clippy::should_implement_trait, reason = "the paths are borrowed")]
    pub fn next(&mut self) -> Option<(PathRef<'_>, File<'a>)> {
        self.0.next().map(|(path, record)| (path, File(record)))
    }

    // <llm-prose>
    /// Skips all paths below the one most recently returned by [`next`](Self::next).
    // </llm-prose>
    pub fn skip_contents(&mut self) {
        self.0.skip_contents();
    }
}

// <llm-prose>
/// A view's record for a single path, which may be deleted and needn't be a regular file.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct File<'a>(Record<'a>);

impl File<'_> {
    pub fn exists(self) -> bool {
        self.0.exists()
    }

    pub fn state(self) -> Latest {
        match self.0.latest() {
            Delta::Present(state) => Latest::Present(PathState::new(state)),
            Delta::Deleted { last_known } => Latest::Deleted { last_known },
        }
    }

    // <llm-prose>
    /// Returns the path's metadata, or its last known metadata if it was deleted.
    ///
    /// Returns `None` if gander couldn't read the metadata or if the path disappeared
    /// before gander ever read it.
    // </llm-prose>
    pub fn stat(self) -> Option<Stat> {
        self.0.stat()
    }

    pub fn kind(self) -> Option<FileKind> {
        self.0.kind()
    }

    // <llm-prose>
    /// Returns the stamp from when gander first saw the path.
    ///
    /// For a transient path that appeared and disappeared between syncs, this equals
    /// [`changed`](Self::changed). The stamp resets when:
    ///
    /// - The path reappears after the view recorded it as deleted.
    /// - The path changes to a different file kind, such as a directory.
    ///
    /// If another file of the same kind replaces the path without a sync seeing it
    /// missing, the stamp stays unchanged.
    // </llm-prose>
    pub fn created(self) -> Stamp {
        self.0.created()
    }

    pub fn changed(self) -> Stamp {
        self.0.changed()
    }

    // <llm-prose>
    /// Returns `true` if a subscription that reported everything up to `tick` should
    /// report this path now.
    ///
    /// This is `false` for a file listed only because its timestamps are very recent with
    /// nothing showing a change (see [`has_doubt`](Self::has_doubt)). Such a file becomes
    /// news after the next background check.
    // </llm-prose>
    pub fn is_news_since(self, tick: Tick) -> bool {
        self.0.is_news_since(tick)
    }

    // <llm-prose>
    /// Returns `true` if this file is listed as changed only because its timestamps are
    /// very recent and no background check has looked at it since.
    ///
    /// This is a _doubt_. It doesn't end a wait, but the next check records the change
    /// again, which does.
    // </llm-prose>
    pub fn has_doubt(self) -> bool {
        self.0.has_doubt()
    }

    // <llm-prose>
    /// Returns what is still known about the path as of `tick`, which must be before its
    /// latest change.
    ///
    /// Because the view doesn't keep old metadata, this reports only whether the path may
    /// have existed then and sometimes its file kind. Nothing is known when `tick` is
    /// older than [`View::forgotten`].
    // </llm-prose>
    pub fn at(self, tick: Tick) -> Past {
        self.0.at(tick)
    }

    // <llm-prose>
    /// Returns `true` if the path may have changed after `since`, up to and including
    /// `through`.
    ///
    /// The view remembers only the ticks of a path's last two changes, so this returns
    /// `true` when both are after `through` (an earlier change may have happened). It
    /// also returns `true` if `since` is older than [`View::forgotten`], because changes
    /// from then can be unknown.
    // </llm-prose>
    pub fn may_have_changed_between(self, since: Tick, through: Tick) -> bool {
        self.0.may_have_changed_between(since, through)
    }
}

// <llm-prose>
/// Whether a path currently exists and what is known about it, returned by
/// [`File::state`].
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Latest {
    Present(PathState),
    Deleted { last_known: Option<Stat> },
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use watchgoose_core::{engine::Limits, inotify::Inotify, ports::Ports};
    use watchgoose_sim::{
        dirs::SimDirs,
        fs::{CaseRule, EIO, EMFILE, Op},
        inotify::SimInotify,
        ports::SimPorts,
        world::{Scheduled, SharedWorld, World},
    };

    const LONG_ENOUGH_TO_SETTLE: Duration = Duration::from_secs(10);

    struct Simulation<P> {
        world: SharedWorld,
        engine: Engine<P>,
        view: View,
    }

    impl Simulation<Inotify<SimDirs, SimInotify>> {
        fn new(setup: &[Op]) -> Self {
            let simulation = Self::on(|world| {
                Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world))
            });
            simulation.apply(setup);
            simulation.apply(&[Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)]);
            simulation
        }
    }

    impl<P: Platform> Simulation<P> {
        fn on<F: FnOnce(SharedWorld) -> P>(platform: F) -> Self {
            let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
            let engine = Engine::new(platform(world.clone()));
            Self { world, engine, view: View::new(None, Instant::now()) }
        }

        fn apply(&self, ops: &[Op]) {
            self.world.borrow_mut().apply_all(ops);
        }

        fn sync(&mut self, mode: SyncMode) -> Result<(), RootUnavailable> {
            self.view.sync(mode, Instant::now(), &mut self.engine).map(drop)
        }
    }

    fn ports(world: SharedWorld) -> Ports<SimDirs, SimPorts> {
        Ports::new(SimDirs::new(world.clone()), SimPorts::new(world))
    }

    #[test]
    fn a_view_isnt_synced_until_a_sync_has_worked() {
        let mut has_seen_part_of_a_tree = false;
        for removed_after in 0..16 {
            for failing_call in 1..32 {
                let mut root = Simulation::new(&[
                    Op::Create("root/temporary".into()),
                    Op::Create("root/a".into()),
                ]);
                let remove = Op::Remove("root/temporary".into());
                let changes = vec![
                    Scheduled::new(removed_after, remove),
                    Scheduled::new(0, Op::Create("root/b".into())),
                ];
                root.world.borrow_mut().schedule(changes);
                root.world.borrow_mut().fail_call(failing_call, EIO);
                let is_synced = root.sync(SyncMode::Events).is_ok();
                assert_eq!(root.view.is_synced(), is_synced);
                has_seen_part_of_a_tree |= !is_synced && root.view.path_count() > 0;

                root.world.borrow_mut().clear_faults();
                root.world.borrow_mut().run_scheduled();
                root.sync(SyncMode::Events).expect("the root is there");
                let view = &root.view;
                assert!(view.is_synced());
                assert_eq!(view.path_count(), 3, "the root and two files");
                if !is_synced {
                    assert_eq!(view.crawl(), Some(CrawlReason::FirstSync));
                }
            }
        }
        assert!(has_seen_part_of_a_tree, "a sync failed after it had found something");
    }

    #[test]
    fn the_latest_changes_are_picked() {
        let mut root = Simulation::new(&[]);
        root.sync(SyncMode::Events).expect("the root is there");
        let start = root.view.clock().tick();
        for name in ["a", "b", "c", "d", "e"] {
            root.apply(&[
                Op::Create(format!("root/{name}").into()),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            root.sync(SyncMode::Events).expect("the root is there");
        }
        let latest_first = [".", "e", "d", "c", "b", "a"];
        for count in [0, 2, 5, 6, 7] {
            let picked = root.view.latest_changes(start, count).into_iter();
            let mut picked: Vec<_> = picked.map(|(path, _)| path.to_string()).collect();
            picked.sort();
            let mut expected = latest_first[..count.min(6)].to_vec();
            expected.sort();
            assert_eq!(picked, expected, "{count}");
        }
    }

    #[test]
    fn a_sync_covers_what_is_less_thorough() {
        let start = Instant::now();
        let requests = [Requested::Events, Requested::Normal, Requested::Crawl];
        for (mode, crawl, covered) in [
            (SyncMode::EventsOnly, None, 0),
            (SyncMode::EventsOnly, Some(engine::CrawlReason::RootChanged), 0),
            (SyncMode::EventsOnly, Some(engine::CrawlReason::FirstSync), 2),
            (SyncMode::Events, None, 1),
            (SyncMode::Normal, None, 2),
            (SyncMode::Check, None, 2),
            (SyncMode::Crawl, Some(engine::CrawlReason::Requested), 3),
        ] {
            let mut view = View::new(None, start);
            view.basis = Basis::Unread.after_success(mode, crawl, start);
            for (index, request) in requests.into_iter().enumerate() {
                let now = start + Duration::from_secs(100);
                let covers =
                    |secs| view.has_recent_sync(request, now, Duration::from_secs(secs));
                assert_eq!(covers(100), index < covered, "{mode:?}, {request:?}");
                assert!(!covers(99), "the sync is too old");
            }
        }
    }

    #[test]
    fn a_file_that_a_query_covers_still_needs_a_check() {
        const ADD_WATCH: u64 = 6;
        let mut root = Simulation::new(&[]);
        root.apply(&[Op::Create("root/a".into())]);
        root.world.borrow_mut().fail_call(ADD_WATCH, EIO);
        root.sync(SyncMode::EventsOnly).expect("the root is there");
        assert!(!root.view.uncovered().is_empty(), "the root isn't watched");
        let before = root.view.last_news();
        root.sync(SyncMode::Normal).expect("the root is there");
        assert_eq!(root.view.uncovered(), BTreeMap::new());
        assert_eq!(root.view.last_news(), before);
        assert!(root.view.facts().needs_check, "the query has listed `a` again");
        root.sync(SyncMode::Check).expect("the root is there");
        assert!(root.view.last_news() > before);
        assert!(!root.view.facts().needs_check);
    }

    #[test]
    fn a_doubt_during_every_read_of_the_tree_counts_once() {
        let mut root = Simulation::on(ports);
        root.world.borrow_mut().ports.has_counter = false;
        root.apply(&[Op::Create("root/a".into())]);
        root.engine.set_limits(Limits { paths_between_events: 1, ..Limits::default() });
        let mut losses = BTreeSet::new();
        for _ in 0..5 {
            root.sync(SyncMode::Events).expect("the root is there");
            assert!(root.view.events_lost_since().is_some(), "the read leaves a doubt");
            losses.insert(
                root.view.last_loss().expect("the doubt was noticed").noticed.tick(),
            );
        }
        assert_eq!(losses.len(), 1, "{losses:?}");
    }

    #[test]
    fn a_system_that_always_may_have_lost_events_doesnt_wake_readers() {
        let mut root = Simulation::on(ports);
        root.world.borrow_mut().ports.has_counter = false;
        let mut sync = |mode| {
            let before = root.view.last_news();
            root.sync(mode).expect("the root is there");
            let is_news = root.view.last_news() > before;
            (root.view.events_lost_since().is_some(), is_news, root.view.last_loss())
        };
        sync(SyncMode::EventsOnly);
        let (is_lossy, is_news, loss) = sync(SyncMode::EventsOnly);
        assert!(is_lossy && is_news, "the first time is news");
        assert!(loss.is_some());
        for _ in 0..3 {
            let crawled = sync(SyncMode::Events);
            assert_eq!(crawled, (false, true, loss.clone()), "older clocks are useless");
            for _ in 0..3 {
                assert_eq!(sync(SyncMode::EventsOnly), (true, false, loss.clone()));
            }
        }
        for _ in 0..2 {
            assert_eq!(sync(SyncMode::Crawl), (false, true, loss.clone()));
            assert_eq!(sync(SyncMode::EventsOnly), (true, false, loss.clone()));
        }
    }

    #[test]
    fn each_loss_is_noticed_once() {
        const COUNT_EVENTS: u64 = 2;
        const OPEN_ROOT: u64 = 3;
        let mut root = Simulation::new(&[Op::Create("root/a".into())]);
        root.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
        root.world.borrow_mut().fail_call(OPEN_ROOT, EMFILE);
        root.sync(SyncMode::Events).expect_err("the root can't be opened");
        root.sync(SyncMode::Events).expect("the root is there");
        assert_eq!(root.view.last_loss(), None);
        let mut latest = None;
        for mode in [SyncMode::Events, SyncMode::Crawl] {
            root.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
            root.sync(mode).expect("the root is there");
            assert_eq!(root.view.events_lost_since(), None, "{mode:?}");
            let loss = root.view.last_loss();
            assert!(loss.is_some() && loss != latest, "{mode:?}");
            latest = loss;
            root.world.borrow_mut().fail_call(OPEN_ROOT, EMFILE);
            root.sync(SyncMode::Events).expect_err("the root can't be opened");
            root.sync(SyncMode::Events).expect("the root is there");
            assert_eq!(root.view.last_loss(), latest, "{mode:?}");
        }
    }

    #[test]
    fn a_loss_during_the_first_read_counts_after_a_failed_sync() {
        const COUNT_EVENTS: u64 = 2;
        const OPEN_ROOT: u64 = 3;
        let mut has_lost_events = false;
        for failing_call in 1..32 {
            let mut root = Simulation::new(&[
                Op::Create("root/a".into()),
                Op::Create("root/b".into()),
            ]);
            root.engine
                .set_limits(Limits { paths_between_events: 1, ..Limits::default() });
            root.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
            root.world.borrow_mut().fail_call(OPEN_ROOT, EMFILE);
            root.sync(SyncMode::Events).expect_err("the root can't be opened");
            assert_eq!(root.view.last_loss(), None);
            root.world.borrow_mut().fail_call(failing_call, EIO);
            if root.sync(SyncMode::Events).is_ok()
                && root.view.events_lost_since().is_some()
            {
                has_lost_events = true;
                let noticed = root.view.last_loss().map(|loss| loss.noticed);
                assert_eq!(noticed, Some(root.view.clock()), "call {failing_call}");
            }
        }
        assert!(has_lost_events);
    }

    #[test]
    fn a_failure_that_has_ended_wakes_readers() {
        let mut root = Simulation::on(ports);
        root.apply(&[Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)]);
        for has_counter in [true, false] {
            root.world.borrow_mut().ports.has_counter = has_counter;
            root.sync(SyncMode::Events).expect("the root is there");
        }
        assert_eq!(root.view.events_lost_since(), None);
        for has_counter in [true, false] {
            let before = root.view.last_change();
            root.world.borrow_mut().ports.has_counter = has_counter;
            root.sync(SyncMode::EventsOnly).expect("the root is there");
            assert!(root.view.events_lost_since().is_some());
            assert!(root.view.last_change() > before, "{has_counter}");
            root.world.borrow_mut().ports.has_counter = true;
            for _ in 0..2 {
                root.sync(SyncMode::Events).expect("the root is there");
            }
            assert_eq!(root.view.events_lost_since(), None);
        }
    }

    #[test]
    fn a_certain_loss_after_a_doubt_wakes_readers() {
        let mut root = Simulation::on(ports);
        root.world.borrow_mut().ports.has_counter = false;
        root.apply(&[Op::Create("root/a".into())]);
        root.engine.set_limits(Limits { pending_paths: Some(0), ..Limits::default() });
        for mode in [SyncMode::Events, SyncMode::Events, SyncMode::EventsOnly] {
            root.sync(mode).expect("the root is there");
        }
        assert!(root.view.events_lost_since().is_some());
        for is_news in [true, false] {
            let before = root.view.last_news();
            if is_news {
                root.apply(&[Op::Write("root/a".into())]);
            }
            root.sync(SyncMode::EventsOnly).expect("the root is there");
            assert_eq!(root.view.last_news() > before, is_news);
        }
        let reason = root.engine.lost_events().map(|lost| lost.reason);
        assert_eq!(
            reason,
            Some(platform::LossReason::TooManyPaths),
            "the doubt says less"
        );
    }

    #[test]
    fn readers_hear_that_events_were_lost() {
        #[derive(Clone, Copy, Debug)]
        enum Sync {
            CantOpenRoot,
            CantListRoot,
            InBackground,
            WithTooManyHints,
        }
        const READ_EVENTS: u64 = 3;
        const OPEN_ROOT: u64 = 4;
        const OPEN_TO_LIST: u64 = 6;
        for sync in [
            Sync::CantOpenRoot,
            Sync::CantListRoot,
            Sync::InBackground,
            Sync::WithTooManyHints,
        ] {
            let mut root = Simulation::new(&[
                Op::Mkdir("root/a".into()),
                Op::Create("root/a/b".into()),
            ]);
            for _ in 0..2 {
                root.sync(SyncMode::Events).expect("the root is there");
            }
            assert_eq!(root.view.events_lost_since(), None);
            let complete_until = root.view.clock();
            let before = root.view.last_change();
            root.apply(&[Op::Write("root/a/b".into()), Op::Create("root/a/c".into())]);
            let fail = |call, error| root.world.borrow_mut().fail_call(call, error);
            let mode = match sync {
                Sync::CantOpenRoot => {
                    fail(READ_EVENTS, EIO);
                    fail(OPEN_ROOT, EMFILE);
                    SyncMode::Events
                }
                Sync::CantListRoot => {
                    fail(READ_EVENTS, EIO);
                    fail(OPEN_TO_LIST, EMFILE);
                    SyncMode::Events
                }
                Sync::InBackground => {
                    fail(READ_EVENTS, EIO);
                    SyncMode::EventsOnly
                }
                Sync::WithTooManyHints => {
                    root.engine.set_limits(Limits {
                        pending_paths: Some(0),
                        ..Limits::default()
                    });
                    SyncMode::EventsOnly
                }
            };
            let expected = match sync {
                Sync::CantOpenRoot | Sync::CantListRoot => Err(RootUnavailable(EMFILE)),
                Sync::InBackground | Sync::WithTooManyHints => Ok(()),
            };
            assert_eq!(root.sync(mode), expected, "{sync:?}");
            let c = RelPath::new(b"a/c").expect("path is valid");
            assert!(root.view.file(&c).is_none(), "{sync:?} finds nothing");
            assert_eq!(root.view.events_lost_since(), Some(complete_until), "{sync:?}");
            let during = root.view.last_change();
            assert!(during > before, "{sync:?}");

            root.sync(SyncMode::Events).expect("the root is there");
            assert!(root.view.file(&c).is_some());
            assert_eq!(root.view.events_lost_since(), None, "{sync:?}");
            assert!(root.view.last_change() > during, "{sync:?}");
        }
    }
}
