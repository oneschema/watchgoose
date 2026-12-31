// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Single-file watching.
//!
//! `FileWatches` has no threads, timers, or channels of its own.
//!
//! - Reading the metadata of what the path leads to (its _target_) is a _look_. Its state
//!   never depends on events.
//! - An event saying the target was written is a _write event_.
//! - Any other event is a _hint_ that only causes a look.
// </llm-prose>

mod look;
mod settle;

pub use look::{FilePath, FileSys, LastLink, Look, LookPlan, Opened, Wanted, WantedName};

use crate::{
    errno::{Errno, ErrnoKind},
    path::Name,
    ports::usable_slots,
    stat::{FileId, FileKind, Stat, Timestamp},
    store::Tick,
};
use settle::{Due, Settle};
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    time::{Duration, Instant},
};

// <llm-prose>
/// Minimum delay between event-driven looks at the same file.
///
/// Without this limit, a process that keeps changing a file or its directory could
/// saturate a CPU core.
// </llm-prose>
pub const LOOK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    // <llm-prose>
    /// How often to run a check of the file while a caller waits.
    ///
    /// Only these checks of the file find some changes, such as an intermediate symlink
    /// now pointing elsewhere.
    // </llm-prose>
    pub check_interval: Duration,
    pub events: Option<EventRules>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRules {
    pub directory: DirectoryRule,
    // <llm-prose>
    /// Whether to watch a symlink at the end of the path. When false, its directory's
    /// events have to report when it is replaced.
    // </llm-prose>
    pub watches_link: bool,
    // <llm-prose>
    /// Whether the target's events report each write. When false, an existing target
    /// counts as uncovered.
    // </llm-prose>
    pub reports_writes: bool,
    pub fires_once: bool,
    // <llm-prose>
    /// Minimum pause after reading the queue, so a process that continuously creates
    /// files can't use much CPU.
    // </llm-prose>
    pub read_rest: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectoryRule {
    Always,
    WhileMissing,
}

pub trait FileQueue {
    type Object;
    type Watch: Copy + Ord;

    fn rules(&self) -> Rules;

    // <llm-prose>
    /// Registers a watch for `opened`.
    ///
    /// `current` is this file's earlier watch on an object with the same file ID, which
    /// the queue can return again. One watch can also serve several files.
    // </llm-prose>
    fn register(
        &mut self,
        opened: Opened<Self::Object>,
        current: Option<Self::Watch>,
    ) -> Result<Self::Watch, Errno>;

    // <llm-prose>
    /// Releases an unused watch. The operating system may have already ended it.
    // </llm-prose>
    fn release(&mut self, watch: Self::Watch);

    // <llm-prose>
    /// Watch count at which `register` can start failing silently, if the queue has one.
    // </llm-prose>
    fn capacity(&self) -> Option<usize> {
        None
    }

    // <llm-prose>
    /// Appends events already waiting in the queue without blocking for more.
    // </llm-prose>
    fn read(
        &mut self,
        events: &mut Vec<FileEvent<Self::Watch>>,
    ) -> Result<(), EventsLost>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEvent<W> {
    pub watch: W,
    pub kind: FileEventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileEventKind {
    // <llm-prose>
    /// The file was written, or a directory's entry names changed.
    // </llm-prose>
    Written,
    NameChanged(Name),
    EntryChanged(Name),
    Other,
}

// <llm-prose>
/// Events for any file may be missing.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventsLost;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileKey(u64);

// <llm-prose>
/// Identifier for one file watch.
///
/// The caller picks a random value so a clock from an earlier watch or process isn't
/// mistaken for this one.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileWatchId(pub u64);

// <llm-prose>
/// A point in a watched file's history for later queries and waits to compare against.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileClock {
    #[doc(hidden)]
    pub watch: FileWatchId,
    #[doc(hidden)]
    pub tick: Tick,
}

// <llm-prose>
/// State of a watched file's target, following symlinks.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetState {
    // <llm-prose>
    /// The target exists. It may be a directory or device, and you may lack permission to
    /// open it.
    // </llm-prose>
    Present { stat: Stat },
    // <llm-prose>
    /// No target exists, including for a dangling symlink.
    // </llm-prose>
    Missing,
    // <llm-prose>
    /// Watchy couldn't inspect the path, for example due to missing permissions. The file
    /// may exist.
    // </llm-prose>
    Unknown { error: Errno },
}

impl TargetState {
    pub fn new(stat: Result<Stat, Errno>) -> Self {
        match stat {
            Ok(stat) => Self::Present { stat },
            Err(error) => match error.kind() {
                ErrnoKind::Gone => Self::Missing,
                ErrnoKind::Denied | ErrnoKind::Busy | ErrnoKind::Other => {
                    Self::Unknown { error }
                }
            },
        }
    }

    pub fn stat(&self) -> Option<&Stat> {
        match self {
            Self::Present { stat } => Some(stat),
            Self::Missing | Self::Unknown { .. } => None,
        }
    }
}

// <llm-prose>
/// Whether the file changed since the caller's clock, or `Initial` without a clock.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Initial,
    Unchanged,
    // <llm-prose>
    /// The file was written, replaced, created, or deleted, or watchy can't rule that
    /// out. Its state and metadata can look exactly the same as before.
    // </llm-prose>
    Changed,
}

// <llm-prose>
/// Which changes normally wake a waiting caller.
///
/// Some changes are found only by a check of the file, which looks at the path again on a
/// timer (normally every ten seconds on Unix and every two seconds on Windows while a
/// caller is waiting). A change undone between two checks of the file can go unnoticed,
/// so query the file when you need its current state.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    // <llm-prose>
    /// Writes to the target and changes to the path's final component normally wake the
    /// caller.
    ///
    /// Changes to an earlier directory in the path can still take until the next check of
    /// the file, such as replacing the `current` symlink in `current/settings.json` to
    /// point elsewhere.
    // </llm-prose>
    EventDriven,
    // <llm-prose>
    /// Changes to the target itself may also wait until the next check of the file.
    // </llm-prose>
    AtNextCheck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub clock: FileClock,
    pub state: TargetState,
    pub change: FileChange,
    // <llm-prose>
    /// Notice mode as of this observation. A waiting caller sees it change only with the
    /// next file change.
    // </llm-prose>
    pub notice: Notice,
    pub may_have_missed: bool,
}

// <llm-prose>
/// A look ready to run. Execute `plan` on a thread that can block, and pass the result to
/// `FileWatches::finish_look`.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct StartedLook {
    pub key: FileKey,
    pub plan: LookPlan,
}

#[derive(Clone, Debug)]
#[must_use]
pub struct Turn {
    pub looks: Vec<StartedLook>,
    pub wakeup: Option<Instant>,
    // <llm-prose>
    /// Whether to call `turn` again when the queue has events. When false, queued events
    /// can wait.
    // </llm-prose>
    pub listens: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Registered {
    // <llm-prose>
    /// Whether every watch requested by the look is now registered.
    // </llm-prose>
    pub is_watched: bool,
    // <llm-prose>
    /// Whether `turn` must be called because registering read events.
    // </llm-prose>
    pub turn_is_due: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer<T> {
    pub caller: T,
    pub observation: Observation,
}

// <llm-prose>
/// State for all single files watched by one owner, with `T` identifying a waiting
/// caller.
///
/// The owner must call `turn` after each `query`, `wait`, or `finish_look`.
// </llm-prose>
pub struct FileWatches<Q: FileQueue, T> {
    queue: Q,
    rules: Rules,
    files: BTreeMap<FileKey, WatchedFile<Q::Watch, T>>,
    // <llm-prose>
    /// Each `FileKey` appears once per use of a watch, so duplicates are intentional.
    // </llm-prose>
    users: BTreeMap<Q::Watch, Vec<FileKey>>,
    // <llm-prose>
    /// Paths of looks in progress. Entries stay here even after `unwatch`, because an
    /// in-flight look may never finish and watching the same path again must not start a
    /// second one.
    // </llm-prose>
    looking: BTreeMap<FileKey, FilePath>,
    next_key: u64,
    tick: Tick,
    last_check: Option<Instant>,
    // <llm-prose>
    /// Time of the last non-empty read (or `EventsLost`). Reading an empty queue is
    /// cheap, so it doesn't trigger `EventRules::read_rest`.
    // </llm-prose>
    last_events: Option<Instant>,
    mistake: Option<FileMistake>,
}

impl<Q: FileQueue, T> FileWatches<Q, T> {
    pub fn new(queue: Q) -> Self {
        Self {
            rules: queue.rules(),
            queue,
            files: BTreeMap::new(),
            users: BTreeMap::new(),
            looking: BTreeMap::new(),
            next_key: 0,
            tick: Tick(0),
            last_check: None,
            last_events: None,
            mistake: None,
        }
    }

    #[cfg(feature = "mistakes")]
    pub fn set_mistake(&mut self, mistake: Option<FileMistake>) {
        self.mistake = mistake;
    }

    pub fn watch(&mut self, path: FilePath, id: FileWatchId) -> FileKey {
        let key = FileKey(self.next_key);
        self.next_key += 1;
        self.files.insert(key, WatchedFile::new(path, id));
        key
    }

    pub fn unwatch(&mut self, key: FileKey) {
        let Some(file) = self.files.remove(&key) else { return };
        self.release(key, &file.uses);
        if let Some(running) = &file.running {
            self.release(key, &running.uses);
        }
    }

    // <llm-prose>
    /// Requests a look started after this call, comparing against `since` if given.
    // </llm-prose>
    pub fn query(&mut self, key: FileKey, since: Option<FileClock>, caller: T) {
        let file = self.files.get_mut(&key).expect("a caller only asks while it watches");
        file.queries.push(Query { since, caller });
    }

    pub fn wait(
        &mut self,
        key: FileKey,
        after: FileClock,
        settle: Duration,
        caller: T,
        now: Instant,
    ) {
        let file = self.files.get_mut(&key).expect("a caller only asks while it watches");
        file.waits.push(Wait { after, settle: Settle::new(settle), caller });
        self.last_check.get_or_insert(now);
        // <llm-prose>
        // This file may have missed recent checks of the file because nobody was waiting
        // on it.
        // </llm-prose>
        let looked = file.seen.as_ref().map(|seen| seen.started);
        file.is_check_due |=
            looked.is_none_or(|looked| looked + self.rules.check_interval <= now);
    }

    fn fires_once(&self) -> bool {
        self.rules.events.as_ref().is_some_and(|events| events.fires_once)
    }

    fn read_events(&mut self, now: Instant) -> bool {
        let mut events = Vec::new();
        let read = self.queue.read(&mut events);
        if events.is_empty() && read.is_ok() {
            return false;
        }
        self.last_events = Some(now);
        self.tick.0 += 1;
        let ignores_others = FileMistake::DropsUnawaitedEvents.is_planted(self.mistake);
        let fires_once = self.fires_once();
        for event in &events {
            for key in self.users.get(&event.watch).into_iter().flatten() {
                let file = self.files.get_mut(key).expect("a file with uses is watched");
                if ignores_others && file.waits.is_empty() && file.queries.is_empty() {
                    continue;
                }
                file.note(event, self.tick, now, fires_once);
            }
        }
        if read == Err(EventsLost) {
            for file in self.files.values_mut() {
                file.changed = self.tick;
                file.last_change = Some(now);
                file.hint.get_or_insert_default();
            }
        }
        true
    }

    // <llm-prose>
    /// Drops callers for which `is_there` returns false and starts up to `most_looks` due
    /// looks, starting with the longest-unseen files.
    // </llm-prose>
    pub fn turn<F>(&mut self, now: Instant, most_looks: usize, mut is_there: F) -> Turn
    where
        F: FnMut(&T) -> bool,
    {
        let interval = self.rules.check_interval;
        let is_check_due = self.last_check.is_some_and(|last| last + interval <= now);
        let mut is_awaited = false;
        let mut due = Vec::new();
        let mut wakeup = None;
        let earlier = |a: Option<Instant>, b| a.into_iter().chain(b).min();
        for (key, file) in &mut self.files {
            file.queries.retain(|query| is_there(&query.caller));
            file.waits.retain(|wait| is_there(&wait.caller));
            is_awaited |= !file.waits.is_empty();
            file.is_check_due |= is_check_due && !file.waits.is_empty();
            match file.look_due(now) {
                Some(at) if at <= now => due.push(*key),
                at => wakeup = earlier(wakeup, at),
            }
        }
        if is_awaited {
            if is_check_due {
                self.last_check = Some(now);
            }
            wakeup = earlier(wakeup, self.last_check.map(|last| last + interval));
        }
        due.sort_by_key(|key| self.files[key].seen.as_ref().map(|seen| seen.started));
        let mut busy: BTreeSet<_> = self.looking.values().collect();
        due.retain(|key| busy.insert(&self.files[key].path));
        due.truncate(most_looks);
        // <llm-prose>
        // If nobody is waiting, nothing needs queued events before the next look.
        // </llm-prose>
        let rest = self.rules.events.as_ref().filter(|_| is_awaited);
        let rest = rest.map(|events| events.read_rest);
        let read_from =
            |last: Option<Instant>| rest.map(|rest| last.map_or(now, |last| last + rest));
        let is_rested = read_from(self.last_events).is_some_and(|from| from <= now);
        // <llm-prose>
        // Events for changes before a query must count for it, so we read the queue
        // before starting looks. When a caller is waiting, we also read on other turns
        // once `read_rest` has elapsed, because an owner busy with messages may never
        // notice the queue has events.
        // </llm-prose>
        if (is_rested || !due.is_empty()) && self.read_events(now) {
            wakeup = Some(now);
        }
        let looks = due.into_iter().map(|key| self.start_look(key, now)).collect();
        let read_from = read_from(self.last_events);
        let listens = read_from.is_some_and(|from| from <= now);
        if !listens {
            wakeup = earlier(wakeup, read_from);
        }
        Turn { looks, wakeup, listens }
    }

    fn start_look(&mut self, key: FileKey, now: Instant) -> StartedLook {
        if FileMistake::ReleasesFirst.is_planted(self.mistake) {
            let file = self.files.get_mut(&key).expect("the file was due");
            let uses = mem::take(&mut file.uses);
            self.release(key, &uses);
        }
        self.tick.0 += 1;
        let file = self.files.get_mut(&key).expect("the file was due");
        file.start_look(self.tick, now);
        let plan = LookPlan {
            path: file.path.clone(),
            rules: self.rules.clone(),
            mistake: self.mistake,
        };
        self.looking.insert(key, plan.path.clone());
        StartedLook { key, plan }
    }

    // <llm-prose>
    /// Registers the watches requested by a running look.
    // </llm-prose>
    pub fn register(
        &mut self,
        key: FileKey,
        wanted: Wanted<Q::Object>,
        now: Instant,
    ) -> Registered {
        // <llm-prose>
        // Re-registering a fired one-shot watch can discard its event.
        // </llm-prose>
        let turn_is_due = self.fires_once() && self.read_events(now);
        let keeps_same_id = FileMistake::KeepsWatchOfSameId.is_planted(self.mistake);
        let Some(file) = self.files.get(&key) else {
            return Registered { is_watched: false, turn_is_due };
        };
        let Wanted { target, link, directory } = wanted;
        let current = &file.uses;
        let current_target = current.target.as_ref().map(|target| &target.watched);
        let current_directory = current.directory.as_ref().map(|dir| &dir.watched);
        let slots = self.queue.capacity().map_or(usize::MAX, |all| usable_slots(all, 1));
        let mut registering = Registering {
            queue: &mut self.queue,
            room: slots.saturating_sub(self.users.len()),
            is_complete: true,
            keeps_same_id,
        };

        let is_dir = |opened: &Opened<_>| opened.stat.kind == FileKind::Dir;
        let target = target.and_then(|target| {
            let is_directory = is_dir(&target);
            let watched = registering.watch(target, current_target)?;
            Some(TargetUse { watched, is_directory, written: Tick(0), fired: None })
        });
        let link = link.and_then(|link| registering.watch(link, current.link.as_ref()));
        let directory = directory.and_then(|WantedName { directory, name }| {
            let watched = registering.watch(directory, current_directory)?;
            Some(DirectoryUse { watched, name })
        });
        let is_watched = registering.is_complete;

        let uses = Uses { target, link, directory };
        if !FileMistake::IgnoresRunningUses.is_planted(self.mistake) {
            self.add_users(key, &uses);
        }
        let file = self.files.get_mut(&key).expect("the file was there above");
        let running = file.running.as_mut().expect("a look of this file is running");
        // <llm-prose>
        // A look can call `register` twice, so we record the new uses before releasing
        // the old ones to avoid ending a watch that appears in both.
        // </llm-prose>
        let replaced = mem::replace(&mut running.uses, uses);
        self.release(key, &replaced);
        Registered { is_watched, turn_is_due }
    }

    pub fn finish_look(
        &mut self,
        key: FileKey,
        look: Look,
        now: Instant,
    ) -> Vec<Answer<T>> {
        let reports_writes = self.rules.events.as_ref().is_some_and(|e| e.reports_writes);
        let mistake = self.mistake;
        self.looking.remove(&key);
        let Some(file) = self.files.get_mut(&key) else { return Vec::new() };
        let finished = file.finish_look(look, reports_writes, mistake, now);
        if FileMistake::IgnoresRunningUses.is_planted(mistake) {
            for watch in file.uses.watches() {
                self.users.entry(watch).or_default().push(key);
            }
        }
        for uses in &finished.replaced {
            self.release(key, uses);
        }
        finished.answers
    }

    fn add_users(&mut self, key: FileKey, uses: &Uses<Q::Watch>) {
        for watch in uses.watches() {
            self.users.entry(watch).or_default().push(key);
        }
    }

    fn release(&mut self, key: FileKey, uses: &Uses<Q::Watch>) {
        for watch in uses.watches() {
            let Some(users) = self.users.get_mut(&watch) else { continue };
            if let Some(index) = users.iter().position(|user| *user == key) {
                users.swap_remove(index);
            }
            if users.is_empty() {
                self.users.remove(&watch);
                self.queue.release(watch);
            }
        }
    }
}

struct Registering<'q, Q> {
    queue: &'q mut Q,
    room: usize,
    is_complete: bool,
    keeps_same_id: bool,
}

impl<Q: FileQueue> Registering<'_, Q> {
    fn watch(
        &mut self,
        opened: Opened<Q::Object>,
        current: Option<&Watched<Q::Watch>>,
    ) -> Option<Watched<Q::Watch>> {
        let id = opened.stat.id;
        let current = current.filter(|current| current.id == id);
        if self.keeps_same_id
            && let Some(current) = current
        {
            return Some(Watched { watch: current.watch, id });
        }
        let watch = match opened.stat.kind {
            FileKind::File | FileKind::Dir | FileKind::Symlink
                if opened.has_events && (current.is_some() || self.room > 0) =>
            {
                self.room -= usize::from(current.is_none());
                let current = current.map(|current| current.watch);
                self.queue.register(opened, current).ok()
            }
            FileKind::File
            | FileKind::Dir
            | FileKind::Symlink
            | FileKind::Fifo
            | FileKind::Socket
            | FileKind::CharDevice
            | FileKind::BlockDevice
            | FileKind::Unknown => None,
        };
        self.is_complete &= watch.is_some();
        watch.map(|watch| Watched { watch, id })
    }
}

struct WatchedFile<W, T> {
    path: FilePath,
    id: FileWatchId,
    uses: Uses<W>,
    seen: Option<Seen>,
    changed: Tick,
    last_change: Option<Instant>,
    // <llm-prose>
    /// Latest tick at or just after which a change could have been missed.
    // </llm-prose>
    uncovered: Option<Tick>,
    hint: Option<Hint>,
    is_check_due: bool,
    // <llm-prose>
    /// When to look again after a file disappears without event coverage, because some
    /// programs save by deleting the old file first.
    // </llm-prose>
    second_look: Option<Instant>,
    last_event_look: Option<Instant>,
    running: Option<Running<W, T>>,
    queries: Vec<Query<T>>,
    waits: Vec<Wait<T>>,
}

impl<W: Copy + Ord, T> WatchedFile<W, T> {
    fn new(path: FilePath, id: FileWatchId) -> Self {
        Self {
            path,
            id,
            uses: Uses::default(),
            seen: None,
            changed: Tick(0),
            last_change: None,
            uncovered: None,
            hint: None,
            is_check_due: false,
            second_look: None,
            last_event_look: None,
            running: None,
            queries: Vec::new(),
            waits: Vec::new(),
        }
    }

    fn note(&mut self, event: &FileEvent<W>, tick: Tick, now: Instant, fires_once: bool) {
        if fires_once {
            self.hint.get_or_insert_default();
        }
        let running = self.running.as_mut().map(|running| &mut running.uses);
        for uses in [Some(&mut self.uses), running].into_iter().flatten() {
            if let Some(target) = &mut uses.target
                && target.watched.watch == event.watch
            {
                if fires_once {
                    // <llm-prose>
                    // Writes go unreported until the next look renews this watch.
                    // </llm-prose>
                    target.fired = Some(tick);
                }
                match &event.kind {
                    FileEventKind::NameChanged(_) if !target.is_directory => {}
                    FileEventKind::Written | FileEventKind::NameChanged(_) => {
                        target.written = tick;
                        self.last_change = Some(now);
                    }
                    FileEventKind::EntryChanged(_) => {}
                    FileEventKind::Other => {
                        self.hint.get_or_insert_default();
                    }
                }
            }
            if uses.link.as_ref().is_some_and(|link| link.watch == event.watch) {
                self.hint.get_or_insert_default();
            }
            if let Some(directory) = &uses.directory
                && directory.watched.watch == event.watch
            {
                let is_wanted = match &event.kind {
                    FileEventKind::NameChanged(name)
                    | FileEventKind::EntryChanged(name) => {
                        name.spelling_key() == directory.name.spelling_key()
                    }
                    FileEventKind::Written | FileEventKind::Other => true,
                };
                if is_wanted {
                    self.hint.get_or_insert_default().is_about_names = true;
                }
            }
        }
    }

    fn last_changed(&self) -> Tick {
        let written = self.uses.target.as_ref().map(|target| target.written);
        written.unwrap_or_default().max(self.changed)
    }

    fn look_due(&self, now: Instant) -> Option<Instant> {
        if self.running.is_some() {
            return None;
        }
        if !self.queries.is_empty() {
            return Some(now);
        }
        if self.waits.is_empty() {
            return None;
        }
        if self.is_check_due {
            return Some(now);
        }
        let after_rest = self.last_event_look.map_or(now, |last| last + LOOK_INTERVAL);
        let hint = self.hint.map(|_| after_rest);
        let last_changed = self.last_changed();
        let settled = self.waits.iter().filter_map(|wait| {
            if !self.is_after(wait.after, last_changed, None) {
                return None;
            }
            match wait.settle.due(self.last_change) {
                Due::Now => Some(after_rest),
                Due::At(end) => Some(end.max(after_rest)),
                Due::Never => None,
            }
        });
        settled.chain(hint).chain(self.second_look).min()
    }

    fn start_look(&mut self, tick: Tick, now: Instant) {
        if self.queries.is_empty() && !self.is_check_due {
            self.last_event_look = Some(now);
        }
        self.is_check_due = false;
        // <llm-prose>
        // An earlier look for a query or check of the file shouldn't cancel a pending
        // `second_look`.
        // </llm-prose>
        self.second_look = self.second_look.filter(|at| *at > now);
        self.running = Some(Running {
            tick,
            started: now,
            uses: Uses::default(),
            last_changed: self.last_changed(),
            hint: self.hint.take(),
            queries: mem::take(&mut self.queries),
        });
    }

    fn finish_look(
        &mut self,
        look: Look,
        reports_writes: bool,
        mistake: Option<FileMistake>,
        now: Instant,
    ) -> Finished<W, T> {
        let running = self.running.take().expect("the look was running");
        let Running { tick, started, mut uses, mut last_changed, .. } = running;
        let Look { state, observed, is_covered } = look;
        let mut replaced = Vec::new();

        let id = state.stat().map(|stat| stat.id);
        if uses.target.as_ref().is_some_and(|target| Some(target.watched.id) != id) {
            let target = uses.target.take();
            replaced.push(Uses { target, ..Uses::default() });
        }
        if let Some(old) = &self.uses.target
            && (Some(old.watched.id) == id
                || FileMistake::CountsOldTarget.is_planted(mistake))
        {
            self.changed = self.changed.max(old.written);
            self.uncovered = self.uncovered.max(old.fired);
        }
        if let Some(new) = &uses.target {
            self.uncovered = self.uncovered.max(new.fired);
        }
        // <llm-prose>
        // A replacement file can reuse the old file's inode number and timestamps, but
        // its watch will differ.
        // </llm-prose>
        let is_other_file = match (&self.uses.target, &uses.target) {
            (Some(old), Some(new)) => old.watched.watch != new.watched.watch,
            (None, _) | (_, None) => false,
        };
        let is_covered = is_covered && (reports_writes || state.stat().is_none());

        if let Some(seen) = &self.seen {
            let has_changed = seen.state != state || is_other_file;
            let is_doubtful = self.uncovered.is_some_and(|last| last >= seen.tick)
                && state
                    .stat()
                    .is_some_and(|stat| stat.is_racy_when_observed_at(seen.observed));
            if has_changed || is_doubtful {
                last_changed = tick;
            }
            // <llm-prose>
            // A write event that triggered this look already set `last_change`.
            // </llm-prose>
            let is_known = running.hint.is_none() && running.last_changed > seen.tick;
            if (has_changed && !is_known)
                || FileMistake::SettlesAfterEachLook.is_planted(mistake)
            {
                self.last_change = Some(now);
            }
            if state != TargetState::Missing || is_covered {
                self.second_look = None;
            } else if seen.state.stat().is_some() {
                self.second_look = Some(now + LOOK_INTERVAL);
            }
            let is_about_names = running.hint.is_some_and(|hint| hint.is_about_names);
            let came_and_went = is_about_names
                && seen.state == TargetState::Missing
                && state == TargetState::Missing;
            if came_and_went {
                // <llm-prose>
                // Using `tick - 1` warns earlier clocks via `may_have_missed` without
                // warning the clock returned by this look.
                // </llm-prose>
                self.uncovered = self.uncovered.max(Some(Tick(tick.0 - 1)));
            }
        }
        self.changed = self.changed.max(last_changed);
        if !is_covered {
            self.uncovered = self.uncovered.max(Some(tick));
            if FileMistake::LooksAgain.is_planted(mistake) {
                self.hint.get_or_insert_default();
            }
        }
        self.seen = Some(Seen { tick, started, observed, state });
        replaced.push(mem::replace(&mut self.uses, uses));

        let observe = |file: &Self, since: Option<FileClock>| Observation {
            clock: FileClock { watch: file.id, tick },
            state,
            change: match since {
                None => FileChange::Initial,
                Some(clock) if file.is_after(clock, last_changed, mistake) => {
                    FileChange::Changed
                }
                Some(_) => FileChange::Unchanged,
            },
            notice: if is_covered { Notice::EventDriven } else { Notice::AtNextCheck },
            may_have_missed: since.is_some_and(|clock| {
                file.is_foreign(clock) || file.uncovered >= Some(clock.tick)
            }),
        };
        let mut answers = Vec::new();
        for Query { since, caller } in running.queries {
            answers.push(Answer { caller, observation: observe(self, since) });
        }
        for wait in mem::take(&mut self.waits) {
            let is_settled = wait.settle.is_over(self.last_change, started);
            let observation = observe(self, Some(wait.after));
            if is_settled && observation.change == FileChange::Changed {
                answers.push(Answer { caller: wait.caller, observation });
            } else {
                self.waits.push(wait);
            }
        }
        Finished { answers, replaced }
    }

    fn is_after(
        &self,
        clock: FileClock,
        last_changed: Tick,
        mistake: Option<FileMistake>,
    ) -> bool {
        let accepts = FileMistake::AcceptsForeignClocks.is_planted(mistake);
        (self.is_foreign(clock) && !accepts) || last_changed > clock.tick
    }

    // <llm-prose>
    /// Because this watch hands out clocks only for finished looks, a clock with a later
    /// tick can't be ours even if its ID matches.
    // </llm-prose>
    fn is_foreign(&self, clock: FileClock) -> bool {
        let last_look = self.seen.as_ref().map(|seen| seen.tick);
        clock.watch != self.id || Some(clock.tick) > last_look
    }
}

struct Finished<W, T> {
    answers: Vec<Answer<T>>,
    replaced: Vec<Uses<W>>,
}

struct Uses<W> {
    target: Option<TargetUse<W>>,
    link: Option<Watched<W>>,
    directory: Option<DirectoryUse<W>>,
}

impl<W: Copy> Uses<W> {
    fn watches(&self) -> impl Iterator<Item = W> {
        let target = self.target.as_ref().map(|target| target.watched.watch);
        let link = self.link.as_ref().map(|link| link.watch);
        let directory = self.directory.as_ref().map(|dir| dir.watched.watch);
        [target, link, directory].into_iter().flatten()
    }
}

impl<W> Default for Uses<W> {
    fn default() -> Self {
        Self { target: None, link: None, directory: None }
    }
}

struct Watched<W> {
    watch: W,
    id: FileId,
}

struct TargetUse<W> {
    watched: Watched<W>,
    is_directory: bool,
    // <llm-prose>
    /// Tracked per target because a write to an old target isn't a change to a new one.
    // </llm-prose>
    written: Tick,
    fired: Option<Tick>,
}

struct DirectoryUse<W> {
    watched: Watched<W>,
    name: Name,
}

struct Seen {
    tick: Tick,
    started: Instant,
    observed: Timestamp,
    state: TargetState,
}

#[derive(Clone, Copy, Default)]
struct Hint {
    is_about_names: bool,
}

struct Running<W, T> {
    tick: Tick,
    started: Instant,
    uses: Uses<W>,
    last_changed: Tick,
    hint: Option<Hint>,
    queries: Vec<Query<T>>,
}

struct Query<T> {
    since: Option<FileClock>,
    caller: T,
}

struct Wait<T> {
    after: FileClock,
    settle: Settle,
    caller: T,
}

// <llm-prose>
/// A bug planted via `FileWatches::set_mistake` to verify that the simulator's tests
/// catch it.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMistake {
    StatsBeforeWatching,
    ReleasesFirst,
    SkipsMissingName,
    DropsUnawaitedEvents,
    IgnoresRunningUses,
    CountsOldTarget,
    SettlesAfterEachLook,
    LooksAgain,
    AcceptsForeignClocks,
    KeepsWatchOfSameId,
    DoubtsMissingFiles,
}

impl FileMistake {
    fn is_planted(self, planted: Option<Self>) -> bool {
        cfg!(feature = "mistakes") && planted == Some(self)
    }
}
