// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The macOS platform, built on FSEvents. See [`crate::platform`] for syncs, barriers,
//! hints, uncovered paths, and background checks.
//!
//! FSEvents reports changes in an event stream some time after they happen. For a
//! barrier, gander creates an empty _cookie_ file in a directory the stream also watches
//! and waits for its event.
//!
//! While macOS is far behind, a cookie's event can arrive before an earlier change's
//! event, so a query can miss that change (see `docs/design.md`). Some changes never
//! generate an event, so gander also registers directories with a kqueue (see
//! [`crate::kqueue`]).
// </llm-prose>

use crate::{
    clock::Moment,
    directory_fds::DirectoryFds,
    dirs::{DirSys, EventSupport, Observation, OpenDirs},
    errno::Errno,
    full_crawls::FullCrawls,
    kqueue::{KqueueSys, Registrations},
    path::RelPath,
    platform::{
        Barrier, Coverage, Hint, ListError, Listed, Looked, LossReason, MountState,
        Platform, Scope, WatcherStats, push_name_hints,
    },
    stat::FileKind,
    store::Evidence,
    uncovered::Uncovered,
};

// <llm-prose>
/// Identifies one cookie file. Numbers aren't reused, so a late event for an earlier
/// cookie can't end the current wait.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cookie(pub u64);

// <llm-prose>
/// An FSEvents event, simplified to the cases gander distinguishes.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    // <llm-prose>
    /// The path may have been created, deleted, renamed, or cloned. Events can still
    /// carry flags from earlier changes, so a plain write can be reported this way too.
    // </llm-prose>
    NameChanged(RelPath),
    // <llm-prose>
    /// Something was mounted or unmounted at the path. For the root, this can also mean
    /// that the root path no longer resolves to the same directory.
    // </llm-prose>
    MountChanged(RelPath),
    // <llm-prose>
    /// The contents or attributes changed.
    // </llm-prose>
    Changed(RelPath),
    // <llm-prose>
    /// This path and everything below it must be reread, normally because events there
    /// were dropped.
    // </llm-prose>
    MustScan(RelPath),
    Cookie(Cookie),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Received,
    TimedOut,
}

// <llm-prose>
/// Abstracts an FSEvents stream and cookie files so tests can simulate them.
// </llm-prose>
pub trait StreamSys {
    // <llm-prose>
    /// Creates a cookie file that the stream will report an event for.
    // </llm-prose>
    fn create_cookie(&mut self) -> Result<Cookie, Errno>;
    fn remove_cookie(&mut self, cookie: Cookie);
    // <llm-prose>
    /// Waits for events and appends them to `events`.
    ///
    /// Returns `Wait::TimedOut` once the timeout from `create_cookie` expires. It may
    /// still append events then, and the cookie's event among them still counts.
    // </llm-prose>
    fn wait_events(&mut self, events: &mut Vec<StreamEvent>) -> Wait;
    // <llm-prose>
    /// Appends events that have already arrived to `events` without waiting.
    // </llm-prose>
    fn arrived_events(&mut self, events: &mut Vec<StreamEvent>);
}

// <llm-prose>
/// Past this many events without seeing the cookie's event, a crawl is cheaper than
/// buffering more, so the barrier fails.
// </llm-prose>
const MOST_EVENTS: usize = 262_144;

#[derive(Debug)]
pub struct Fsevents<D: DirSys, S, K> {
    dirs: D,
    sys: S,
    registrations: Registrations<K, D::Dir>,
    events: u64,
}

#[cfg(any(test, feature = "testing"))]
impl<D, S, K> Clone for Fsevents<D, S, K>
where
    D: DirSys<Dir: Clone> + Clone,
    S: Clone,
    K: KqueueSys<D::Dir> + Clone,
{
    fn clone(&self) -> Self {
        Self {
            dirs: self.dirs.clone(),
            sys: self.sys.clone(),
            registrations: self.registrations.clone(),
            events: self.events,
        }
    }
}

impl<D, S, K> Fsevents<D, S, K>
where
    D: DirSys<Dir: Clone>,
    S: StreamSys,
    K: KqueueSys<D::Dir>,
{
    // <llm-prose>
    /// Creates an `Fsevents` platform. Without a `kqueue`, every directory counts as
    /// uncovered.
    // </llm-prose>
    pub fn new(dirs: D, sys: S, kqueue: Option<K>, fds: DirectoryFds) -> Self {
        Self { dirs, sys, registrations: Registrations::new(kqueue, fds), events: 0 }
    }

    // <llm-prose>
    /// Returns whether the directory at `path` is registered. This is for tests.
    // </llm-prose>
    pub fn reports_names(&self, path: &RelPath) -> bool {
        self.registrations.contains(path)
    }

    fn wait_for_cookie(&mut self, events: &mut Vec<StreamEvent>) -> Barrier {
        let mut cookie = self.sys.create_cookie();
        if cookie.is_err_and(is_out_of_descriptors) {
            self.make_room();
            cookie = self.sys.create_cookie();
        }
        match cookie {
            Ok(cookie) => {
                let barrier = self.wait_for(cookie, events);
                self.sys.remove_cookie(cookie);
                barrier
            }
            // <llm-prose>
            // We still drain already-arrived events because the unread event queue is
            // bounded.
            // </llm-prose>
            Err(error) => {
                self.sys.arrived_events(events);
                Err(LossReason::SystemCall(error))
            }
        }
    }

    fn wait_for(&mut self, cookie: Cookie, events: &mut Vec<StreamEvent>) -> Barrier {
        loop {
            let seen = events.len();
            let wait = self.sys.wait_events(events);
            let new = &events[seen..];
            if new.contains(&StreamEvent::Cookie(cookie)) {
                return Ok(());
            }
            if events.len() > MOST_EVENTS {
                return Err(LossReason::TooManyEvents);
            }
            // <llm-prose>
            // A `MustScan` for the root fails the barrier even if the cookie arrives, so
            // there's no point waiting longer.
            // </llm-prose>
            if new.contains(&StreamEvent::MustScan(RelPath::root())) {
                return Err(LossReason::EventsDropped);
            }
            match wait {
                Wait::Received => {}
                Wait::TimedOut => return Err(LossReason::TimedOut),
            }
        }
    }

    // <llm-prose>
    /// Appends hints for the events and then the kqueue's notes, even when returning an
    /// error.
    // </llm-prose>
    fn push_hints(
        &mut self,
        events: Vec<StreamEvent>,
        barrier: Barrier,
        hints: &mut Vec<Hint>,
    ) -> Barrier {
        self.events += events.len() as u64;
        // <llm-prose>
        // Only a `MustScan` for the root requires a crawl. Below the root, a hint is
        // enough.
        // </llm-prose>
        let mut has_dropped = false;
        for event in events {
            match event {
                StreamEvent::MustScan(path) if path.is_root() => has_dropped = true,
                StreamEvent::MountChanged(path) | StreamEvent::MustScan(path) => {
                    push_name_hints(hints, &path);
                }
                // <llm-prose>
                // We don't need a `Listing` hint for the parent. If `path` is new or
                // gone, the sync lists the parent anyway, and the parent's kqueue note or
                // a later check catches other names.
                // </llm-prose>
                StreamEvent::NameChanged(path) => hints.push(Hint {
                    path,
                    scope: Scope::Subtree,
                    evidence: Evidence::Event,
                }),
                StreamEvent::Changed(path) => hints.push(Hint {
                    path,
                    scope: Scope::Stat,
                    evidence: Evidence::Event,
                }),
                StreamEvent::Cookie(_) => {}
            }
        }
        // <llm-prose>
        // A change's kqueue note is posted before its event arrives, so draining notes
        // after collecting events lets this sync get both.
        // </llm-prose>
        let now = self.dirs.now();
        let notes = self.registrations.drain(now, hints);
        // <llm-prose>
        // A late cookie doesn't mean anything was lost, so we check `barrier` last.
        // </llm-prose>
        if has_dropped {
            return Err(LossReason::EventsDropped);
        }
        notes.map_err(LossReason::SystemCall)?;
        barrier
    }

    fn make_room(&mut self) {
        let now = self.dirs.now();
        self.registrations.make_room(now);
    }

    // <llm-prose>
    /// During a sync, `root` can hold the same file descriptors as the registrations, so
    /// we close its open directories first.
    // </llm-prose>
    fn make_room_during(&mut self, root: &mut OpenDirs<D::Dir>) {
        root.close_all();
        self.make_room();
    }

    // <llm-prose>
    // We register a directory before reading it so a name change during or after the read
    // posts a note. We read through that descriptor because resolving `path` again could
    // reach a different directory.
    // </llm-prose>
    fn try_to_list(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let opened = root.open(&mut self.dirs, path)?;
        let support = self.dirs.event_support(&opened)?;
        if support == EventSupport::Partial && full_crawls.refuses(path) {
            return Err(ListError::NeedsFullCrawls);
        }
        let (dir, coverage) = match support {
            EventSupport::LocalWithNotes => {
                let dir = self.register(path, opened);
                let coverage = if self.registrations.contains(path) {
                    Coverage::Events
                } else {
                    Coverage::Uncovered(Uncovered::Unregistered)
                };
                (dir, coverage)
            }
            EventSupport::Local => {
                self.registrations.give_up(path);
                (opened, Coverage::Uncovered(Uncovered::Unregistered))
            }
            EventSupport::Partial => {
                self.registrations.give_up(path);
                (opened, Coverage::Uncovered(Uncovered::NoEvents))
            }
        };
        let dir = root.insert(path.clone(), dir);
        let stat = self.dirs.stat_dir(dir)?.stat;
        let names = root.read_entries(&mut self.dirs, path)?;
        Ok(Listed {
            stat,
            names,
            ids: Default::default(),
            coverage,
            mount: MountState::Same,
        })
    }

    // <llm-prose>
    /// Reuses an existing registration for the same directory because ending a
    /// registration discards its unread notes.
    // </llm-prose>
    fn register(&mut self, path: &RelPath, opened: D::Dir) -> D::Dir {
        if let Some(registered) = self.registrations.dir_at(path).cloned() {
            // <llm-prose>
            // A new directory can reuse a deleted directory's ID, but macOS won't stat a
            // deleted directory through an `O_EVTONLY` descriptor, so `id` becomes
            // `None`.
            // </llm-prose>
            let mut id_of = |dir| self.dirs.stat_dir(dir).ok().map(|found| found.stat.id);
            let id = id_of(&registered);
            if id.is_some() && id == id_of(&opened) {
                return registered;
            }
            self.registrations.give_up(path);
        }
        self.registrations.add(path, opened.clone());
        opened
    }
}

impl<D, S, K> Platform for Fsevents<D, S, K>
where
    D: DirSys<Dir: Clone>,
    S: StreamSys,
    K: KqueueSys<D::Dir>,
{
    type Root = OpenDirs<D::Dir>;

    fn moment(&mut self) -> Moment {
        Moment::now(&mut self.dirs)
    }

    fn open_root(&mut self) -> Result<OpenDirs<D::Dir>, Errno> {
        let root = OpenDirs::open_root(&mut self.dirs);
        match root {
            Err(error) if is_out_of_descriptors(error) => {
                self.make_room();
                OpenDirs::open_root(&mut self.dirs)
            }
            Ok(_) | Err(_) => root,
        }
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let mut events = Vec::new();
        let barrier = self.wait_for_cookie(&mut events);
        self.push_hints(events, barrier, hints)
    }

    fn collect_hints(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let mut events = Vec::new();
        self.sys.arrived_events(&mut events);
        self.push_hints(events, Ok(()), hints)
    }

    fn stat(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
    ) -> Result<Looked, Errno> {
        let mut looked = root.stat(&mut self.dirs, path);
        if looked.is_err_and(is_out_of_descriptors) {
            self.make_room_during(root);
            looked = root.stat(&mut self.dirs, path);
        }
        let Observation { observed, found } = looked?;
        if found.stat.kind != FileKind::Dir {
            self.registrations.forget(path);
        }
        Ok(Looked {
            observed,
            stat: found.stat,
            coverage: Coverage::Events,
            mount: MountState::Same,
        })
    }

    fn list(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let mut listed = self.try_to_list(root, path, full_crawls);
        if let Err(ListError::Failed(error)) = listed
            && is_out_of_descriptors(error)
        {
            self.registrations.give_up(path);
            self.make_room_during(root);
            listed = self.try_to_list(root, path, full_crawls);
        }
        if listed.is_err() {
            self.registrations.give_up(path);
        }
        listed
    }

    fn take_own_hints(&mut self, hints: &mut Vec<Hint>) {
        self.registrations.take_own_hints(hints);
    }

    fn forget(&mut self, path: &RelPath) {
        self.registrations.forget(path);
    }

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats {
            watches: self.registrations.len(),
            events: self.events + self.registrations.notes,
            ..WatcherStats::default()
        }
    }
}

fn is_out_of_descriptors(error: Errno) -> bool {
    const ENFILE: Errno = Errno::from_unix(23);
    const EMFILE: Errno = Errno::from_unix(24);
    error == ENFILE || error == EMFILE
}
