// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The illumos platform, built on event ports.
//!
//! See [`crate::platform`] for _syncs_, _barriers_, _hints_, _covered_ paths, and
//! _checks_.
//!
//! An _event port_ is a kernel event queue. Calling `port_associate` on a file or
//! directory creates an _association_ that fires at most once, and the kernel queues its
//! event before the system call that caused it returns.
//!
//! A new association doesn't make its path covered immediately. Gander waits for `SETTLE`
//! and verifies that the kernel actually has it before the association is _settled_.
// </llm-prose>

use crate::{
    clock::{ClockWatch, Moment},
    dirs::{DirSys, EventSupport, Observation, OpenDirs, read_names},
    errno::Errno,
    full_crawls::FullCrawls,
    path::{Name, RelPath},
    platform::{
        Barrier, Coverage, Hint, ListError, Listed, Looked, LossReason, MountState,
        Platform, Scope, WatcherStats, push_name_hints,
    },
    stat::{FileKind, Stat, Timestamp},
    store::Evidence,
    uncovered::Uncovered,
};
use std::{collections::HashMap, time::Duration};

// <llm-prose>
/// Identifies one association. An ID is never reused.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssociationId(pub u64);

// <llm-prose>
/// What a port event reports.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortEventKind {
    // <llm-prose>
    /// The contents changed (for a directory, its entries changed).
    // </llm-prose>
    Modified,
    AttributesOnly,
    // <llm-prose>
    /// The path was deleted, renamed, or replaced.
    // </llm-prose>
    Detached,
    // <llm-prose>
    /// Something was mounted over the path, or its file system was unmounted. A failed
    /// unmount generates this too.
    // </llm-prose>
    MountChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortEvent {
    pub id: AssociationId,
    pub kind: PortEventKind,
}

// <llm-prose>
/// The file or directory for `PortSys::associate` to watch.
// </llm-prose>
#[derive(Debug)]
pub struct Target<'a, Dir> {
    // <llm-prose>
    /// The open parent directory of `name`, or the directory to watch when `name` is
    /// `None`.
    // </llm-prose>
    pub dir: &'a Dir,
    pub name: Option<&'a Name>,
    // <llm-prose>
    /// Gander passes this path to `port_associate` only if `/proc` is missing (see
    /// [`FoundBy`]).
    // </llm-prose>
    pub path: &'a RelPath,
}

impl<Dir> Clone for Target<'_, Dir> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Dir> Copy for Target<'_, Dir> {}

// <llm-prose>
/// How `PortSys::associate` found the file to watch.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundBy {
    // <llm-prose>
    /// Through `Target::dir`, where gander statted it.
    // </llm-prose>
    Directory,
    // <llm-prose>
    /// By its path from the root, because `/proc` is missing. Paths found this way never
    /// count as covered, since another process can swap an ancestor out and back during
    /// `port_associate`.
    // </llm-prose>
    Path,
}

// <llm-prose>
/// Count of kernel memory allocation failures for associations or events. This count is
/// shared across all programs' event ports.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailedAllocations(pub u64);

// <llm-prose>
/// The mtime of `/etc/mnttab` (the mount table). It can move backwards, so compare it
/// only for equality.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountTableTime(pub Timestamp);

// <llm-prose>
/// Event port operations, defined as a trait so tests can use a simulated kernel.
// </llm-prose>
pub trait PortSys<Dir> {
    // <llm-prose>
    /// Watches a file or directory.
    ///
    /// The association fires immediately if the path's mtime or ctime differs from
    /// `expected`.
    ///
    /// `port_associate` can return success without watching anything (see
    /// `port-associate-silent-failure` in `docs/platform-defects.md`).
    // </llm-prose>
    fn associate(
        &mut self,
        id: AssociationId,
        target: Target<'_, Dir>,
        expected: &Stat,
    ) -> Result<FoundBy, Errno>;
    // <llm-prose>
    /// Removes an association and returns whether the kernel still had it.
    ///
    /// `false` means the kernel never created it, `read_events` already returned its
    /// event, or the kernel removed it (and its event may still be queued).
    ///
    /// `true` doesn't mean nothing happened, because an unread event is discarded.
    // </llm-prose>
    fn dissociate(&mut self, id: AssociationId) -> bool;
    // <llm-prose>
    /// Returns the port's limit on associations and unread events combined.
    // </llm-prose>
    fn capacity(&self) -> usize;
    // <llm-prose>
    /// Returns the failed-allocation count. The kernel increments it before the system
    /// call that dropped an association or event returns.
    // </llm-prose>
    fn failed_allocations(&mut self) -> Result<FailedAllocations, Errno>;
    // <llm-prose>
    /// Returns the time of the last mount or unmount. It updates before the mount or
    /// unmount system call returns.
    // </llm-prose>
    fn mount_table_time(&mut self) -> Result<MountTableTime, Errno>;
    // <llm-prose>
    /// Appends a batch of events to `events` without blocking and returns the count.
    ///
    /// Zero means no events for earlier changes remain, so don't return zero while the
    /// kernel is replacing an event. Deleting a file with an unread event can briefly
    /// make the port appear empty.
    // </llm-prose>
    fn read_events(&mut self, events: &mut Vec<PortEvent>) -> Result<usize, Errno>;
}

// <llm-prose>
/// How long gander waits after creating an association before the path can be covered.
///
/// A change already in progress when watching starts can finish without an event. A
/// system call running longer than this can still be missed.
// </llm-prose>
pub const SETTLE: Duration = Duration::from_secs(30);

// <llm-prose>
/// Each association uses a _slot_, and when none is free the kernel silently drops
/// associations and events. Because a slot can stay in use briefly after gander stops
/// counting it, we keep one in `SLOTS_FOR_EACH_SPARE` slots free (at least
/// `FEWEST_SPARE`).
// </llm-prose>
const SLOTS_FOR_EACH_SPARE: usize = 16;
const FEWEST_SPARE: usize = 64;

// <llm-prose>
/// Returns how many slots gander can use while keeping `1 / share_of_spare` of the spare
/// slots free.
// </llm-prose>
pub(crate) fn usable_slots(capacity: usize, share_of_spare: usize) -> usize {
    let spare = (capacity / SLOTS_FOR_EACH_SPARE).max(FEWEST_SPARE) / share_of_spare;
    capacity.saturating_sub(spare)
}

// <llm-prose>
/// Files with more hard links than this aren't associated, because each name would use a
/// slot and one write would generate that many events.
// </llm-prose>
const MOST_WATCHED_LINKS: u64 = 8;

const UNSETTLED: Coverage = Coverage::Uncovered(Uncovered::Unsettled);

// <llm-prose>
/// `port_associate` returns success when the port is full instead of its documented
/// `EAGAIN`, so gander counts slots itself and reports this error.
// </llm-prose>
const EAGAIN: Errno = Errno::from_unix(11);

#[derive(Clone, Debug)]
pub struct Ports<D, S> {
    dirs: D,
    sys: S,
    associations: HashMap<RelPath, Association>,
    paths: HashMap<AssociationId, RelPath>,
    // <llm-prose>
    /// Association IDs the kernel no longer had when gander dissociated them. Their
    /// events may still be queued, so they stay in `paths` and count toward used slots
    /// until the next drain.
    // </llm-prose>
    retired: Vec<AssociationId>,
    next_id: AssociationId,
    clock: ClockWatch,
    // <llm-prose>
    /// `None` until the first drain, which runs before gander creates any association.
    // </llm-prose>
    signs: Option<Result<Signs, Errno>>,
    events: u64,
}

impl<D, S> Ports<D, S> {
    pub fn new(dirs: D, sys: S) -> Self {
        Self {
            dirs,
            sys,
            associations: HashMap::new(),
            paths: HashMap::new(),
            retired: Vec::new(),
            next_id: AssociationId(1),
            clock: ClockWatch::default(),
            signs: None,
            events: 0,
        }
    }

    // <llm-prose>
    /// Returns `path`'s current association ID (used in tests).
    // </llm-prose>
    pub fn association_id(&self, path: &RelPath) -> Option<AssociationId> {
        self.associations.get(path).map(|association| association.id)
    }

    pub fn is_settled(&self, path: &RelPath) -> bool {
        self.associations.get(path).is_some_and(|association| association.settled)
    }

    // <llm-prose>
    /// Returns the path for `id`, or `None` if events with `id` are ignored (for tests).
    // </llm-prose>
    pub fn path_of(&self, id: AssociationId) -> Option<&RelPath> {
        self.paths.get(&id)
    }

    // <llm-prose>
    /// The kernel may have dropped associations without an event, and the mount table's
    /// mtime can be the only sign, for example after `zfs rollback`.
    // </llm-prose>
    fn push_mount_table_hints(&self, hints: &mut Vec<Hint>) {
        hints.extend(self.associations.keys().map(|path| Hint {
            path: path.clone(),
            scope: Scope::Stat,
            evidence: Evidence::Look,
        }));
    }
}

impl<D: DirSys, S: PortSys<D::Dir>> Ports<D, S> {
    // <llm-prose>
    // The read loop terminates even while files keep changing, because each association
    // fires at most once and `drain` creates no new ones.
    // </llm-prose>
    fn drain(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.check_clock(hints);
        let mut events = Vec::new();
        let drained = loop {
            match self.sys.read_events(&mut events) {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(error) => break Err(error),
            }
        };
        self.events += events.len() as u64;
        let has_mount_event = events.iter().any(|event| match event.kind {
            PortEventKind::MountChanged => true,
            PortEventKind::Modified
            | PortEventKind::AttributesOnly
            | PortEventKind::Detached => false,
        });
        // <llm-prose>
        // Events read before an error still count. We look up every path first because
        // `push_hints` can remove an ID, in case two events share one.
        // </llm-prose>
        let events: Vec<(PortEvent, RelPath)> = events
            .into_iter()
            .filter_map(|event| Some((event, self.paths.get(&event.id)?.clone())))
            .collect();
        for (event, path) in events {
            self.push_hints(event, path, hints);
        }
        // <llm-prose>
        // Even a failed unmount attempt removes every association on the file system. If
        // `settle` removes one at the same time, its path can count as settled with
        // nothing watching it, so every association must settle again.
        // </llm-prose>
        if has_mount_event {
            self.unsettle_all(hints);
        }
        if drained.is_ok() {
            for id in self.retired.drain(..) {
                self.paths.remove(&id);
            }
        }
        let signs = self.check_signs(hints);
        drained.map_err(LossReason::SystemCall)?;
        signs
    }

    // <llm-prose>
    /// The subtree hint lets the engine record the paths as uncovered. Without it, a
    /// check might never read them again.
    // </llm-prose>
    fn unsettle_all(&mut self, hints: &mut Vec<Hint>) {
        let now = ArmedAt::new(self.dirs.uptime());
        for association in self.associations.values_mut() {
            association.settled = false;
            association.armed_at = now;
        }
        hints.push(Hint {
            path: RelPath::root(),
            scope: Scope::Subtree,
            evidence: Evidence::Look,
        });
    }

    fn check_signs(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let read = |sys: &mut S| {
            Ok(Signs {
                failed_allocations: sys.failed_allocations()?,
                mount_table: sys.mount_table_time()?,
            })
        };
        let now = read(&mut self.sys);
        let before = self.signs.replace(now);
        match (before, now) {
            (_, Err(error)) => Err(LossReason::LossUnknown(error)),
            (None, Ok(_)) => Ok(()),
            // <llm-prose>
            // Without signs from the last drain, we can't tell whether anything was lost
            // since then.
            // </llm-prose>
            (Some(Err(error)), Ok(_)) => {
                self.unsettle_all(hints);
                Err(LossReason::SystemCall(error))
            }
            (Some(Ok(before)), Ok(now)) => {
                if before.failed_allocations != now.failed_allocations {
                    self.unsettle_all(hints);
                    return Err(LossReason::OutOfMemory);
                }
                if before.mount_table != now.mount_table {
                    self.push_mount_table_hints(hints);
                }
                Ok(())
            }
        }
    }

    // <llm-prose>
    /// After a system clock setback, creating a file may leave its directory's mtime
    /// unchanged and generate no event.
    // </llm-prose>
    fn check_clock(&mut self, hints: &mut Vec<Hint>) {
        let now = Moment::now(&mut self.dirs);
        if self.clock.check(now).is_some() {
            self.unsettle_all(hints);
        }
    }

    fn push_hints(&mut self, event: PortEvent, path: RelPath, hints: &mut Vec<Hint>) {
        let association = self.associations.get(&path);
        let is_dir = association.is_some_and(|on| on.stat.kind == FileKind::Dir);
        // <llm-prose>
        // The association is gone, so `self.sys.dissociate` only frees memory in
        // `self.sys`. We avoid `self.dissociate_id` because it would put the ID in
        // `self.retired` (for events that may still be unread).
        // </llm-prose>
        if association.is_some_and(|on| on.id == event.id) {
            self.associations.remove(&path);
            self.paths.remove(&event.id);
            self.sys.dissociate(event.id);
        }
        let (scope, evidence) = match event.kind {
            PortEventKind::Detached | PortEventKind::MountChanged => {
                return push_name_hints(hints, &path);
            }
            // <llm-prose>
            // This event doesn't name the changed entry, and one file can replace another
            // under the same name, so we stat existing entries too. The file's own
            // association can miss that because ZFS can generate a delete event before
            // finishing the deletion.
            // </llm-prose>
            PortEventKind::Modified if is_dir => (Scope::Shallow, Evidence::Names),
            PortEventKind::Modified | PortEventKind::AttributesOnly => {
                (Scope::Stat, Evidence::Event)
            }
        };
        hints.push(Hint { path, scope, evidence });
    }

    fn stat_and_arm(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
    ) -> Result<Looked, Errno> {
        let looked = |observation: Observation, coverage| Looked {
            observed: observation.observed,
            stat: observation.found.stat,
            coverage,
            mount: MountState::Same,
        };
        let first = root.stat(&mut self.dirs, path)?;
        let stat = first.found.stat;
        let above = path.split_last();
        let target = match &above {
            Some((parent, name)) => {
                Target { dir: root.dir(parent), name: Some(name), path }
            }
            None => Target { dir: root.dir(path), name: None, path },
        };
        let was_settled = self.is_settled(path);
        let coverage = self.existing_coverage(target, stat);
        match (coverage, stat.kind) {
            // <llm-prose>
            // Settling replaced the association, which discards any unread event.
            // </llm-prose>
            (Some(Coverage::Events), _) if !was_settled => {
                let again = root.stat(&mut self.dirs, path)?;
                let is_same = again.found.stat == stat;
                let coverage = if is_same { Coverage::Events } else { UNSETTLED };
                Ok(looked(again, coverage))
            }
            (Some(coverage), _) => Ok(looked(first, coverage)),
            // <llm-prose>
            // `list` associates directories instead, since that must happen before
            // reading their entries.
            // </llm-prose>
            (None, FileKind::Dir) => Ok(looked(first, UNSETTLED)),
            (
                None,
                FileKind::File
                | FileKind::Symlink
                | FileKind::Fifo
                | FileKind::Socket
                | FileKind::CharDevice
                | FileKind::BlockDevice
                | FileKind::Door
                | FileKind::Unknown,
            ) => {
                if stat.nlink > MOST_WATCHED_LINKS {
                    // <llm-prose>
                    // The file may have had fewer links before.
                    // </llm-prose>
                    self.dissociate(path);
                    let coverage = Coverage::Uncovered(Uncovered::SeveralLinks);
                    return Ok(looked(first, coverage));
                }
                let coverage = self.associate(target, stat);
                // <llm-prose>
                // A change between the first stat and `associate` may generate no event
                // and can leave the coarse timestamps unchanged.
                // </llm-prose>
                Ok(looked(root.stat(&mut self.dirs, path)?, coverage))
            }
        }
    }

    // <llm-prose>
    /// We associate the directory before reading its entries so that a change the read
    /// misses still generates an event.
    // </llm-prose>
    fn list_and_arm(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let dir = root.open(&mut self.dirs, path)?;
        let dir = root.insert(path.clone(), dir);
        let support = self.dirs.event_support(dir)?;
        if support == EventSupport::Partial && full_crawls.refuses(path) {
            return Err(ListError::NeedsFullCrawls);
        }
        let stat = self.dirs.stat_dir(dir)?.stat;
        let target = Target { dir, name: None, path };
        let armed = self
            .existing_coverage(target, stat)
            .unwrap_or_else(|| self.associate(target, stat));
        let coverage = match support {
            EventSupport::Local | EventSupport::LocalWithNotes => armed,
            EventSupport::Partial => Coverage::Uncovered(Uncovered::NoEvents),
        };
        let stat = self.dirs.stat_dir(dir)?.stat;
        let names = read_names(&mut self.dirs, dir)?;
        Ok(Listed {
            stat,
            names,
            ids: Default::default(),
            coverage,
            mount: MountState::Same,
        })
    }

    fn associate(&mut self, target: Target<'_, D::Dir>, stat: Stat) -> Coverage {
        let path = target.path;
        self.dissociate(path);
        let outcome = if self.has_room(1) {
            self.new_association(target, stat)
        } else {
            Err(EAGAIN)
        };
        match outcome {
            Ok(association) => {
                self.keep(path, association);
                UNSETTLED
            }
            Err(error) => Coverage::Uncovered(Uncovered::Refused(error)),
        }
    }

    fn has_room(&self, share_of_spare: usize) -> bool {
        self.associations.len() + self.retired.len()
            < usable_slots(self.sys.capacity(), share_of_spare)
    }

    fn new_association(
        &mut self,
        target: Target<'_, D::Dir>,
        stat: Stat,
    ) -> Result<Association, Errno> {
        let id = self.next_id;
        self.next_id = AssociationId(id.0 + 1);
        match self.sys.associate(id, target, &stat) {
            Ok(found_by) => {
                let armed_at = ArmedAt::new(self.dirs.uptime());
                Ok(Association { id, stat, found_by, armed_at, settled: false })
            }
            Err(error) => {
                // <llm-prose>
                // `self.sys.associate` may have allocated state for `id` before failing.
                // </llm-prose>
                self.sys.dissociate(id);
                Err(error)
            }
        }
    }

    fn keep(&mut self, path: &RelPath, association: Association) {
        self.paths.insert(association.id, path.clone());
        self.associations.insert(path.clone(), association);
    }

    fn existing_coverage(
        &mut self,
        target: Target<'_, D::Dir>,
        stat: Stat,
    ) -> Option<Coverage> {
        let now = Moment::now(&mut self.dirs);
        self.clock.rely_on(now);
        let association = self.associations.get_mut(target.path)?;
        if association.stat != stat {
            return None;
        }
        // <llm-prose>
        // A directory with a recent or future mtime can't settle, because creating a file
        // might leave its mtime unchanged and generate no event.
        // </llm-prose>
        let hides_new_files =
            stat.kind == FileKind::Dir && stat.mtime.is_racy_when_observed_at(now.clock);
        let can_settle = association.armed_at.elapsed_at(now.uptime_before) > SETTLE
            && association.found_by == FoundBy::Directory
            && self.signs.is_some_and(|signs| signs.is_ok())
            && !hides_new_files;
        association.settled &= can_settle;
        if !can_settle {
            return Some(UNSETTLED);
        }
        if association.settled {
            return Some(Coverage::Events);
        }
        Some(if self.settle(target, stat) { Coverage::Events } else { UNSETTLED })
    }

    // <llm-prose>
    /// Verifies that the kernel actually has the association, marking it settled and
    /// returning `true` if so.
    ///
    /// Because `port_associate` can succeed without creating an association and the only
    /// way to check is to remove it, we create a second association before removing the
    /// first.
    ///
    /// We can't check the second association the same way. It exists if nothing happens
    /// to the file, because `has_room` rules out a full port, the directory comparison
    /// below detects removed search permission, and `check_signs` detects allocation
    /// failures.
    ///
    /// Removing the first association can discard an unread event, but we still detect
    /// the change:
    ///
    /// - The second association reports it, because `stat` is more than `SETTLE` old, so
    ///   the change has advanced the ctime.
    /// - After a delete or rename, the parent directory gets an event.
    /// - After an unmount attempt, the file system's other associations fire, though this
    ///   has a gap (see "Known limits" in `docs/design.md`).
    // </llm-prose>
    fn settle(&mut self, target: Target<'_, D::Dir>, stat: Stat) -> bool {
        let path = target.path;
        // <llm-prose>
        // Settling may use half the spare slots so associations can still settle when all
        // other slots are taken.
        // </llm-prose>
        if !self.has_room(2) {
            return false;
        }
        let dir_before = self.dirs.stat_dir(target.dir);
        let Ok(second) = self.new_association(target, stat) else { return false };
        // <llm-prose>
        // Temporarily removing search permission during `port_associate` makes it succeed
        // without watching anything, and that permission change alters the directory's
        // metadata.
        // </llm-prose>
        if self.dirs.stat_dir(target.dir) != dir_before || dir_before.is_err() {
            self.dissociate_id(second.id);
            return false;
        }
        let first = self.associations.remove(path).expect("the caller has found one");
        // <llm-prose>
        // If removing the first association succeeds, the file was watched all along, so
        // the second is settled immediately.
        // </llm-prose>
        let was_there = self.dissociate_id(first.id);
        let association = if was_there {
            self.paths.remove(&first.id);
            Association { armed_at: first.armed_at, settled: true, ..second }
        } else {
            second
        };
        self.keep(path, association);
        was_there
    }

    fn dissociate(&mut self, path: &RelPath) {
        // <llm-prose>
        // If the kernel no longer has the association, its event may still be queued and
        // will need its entry in `paths`.
        // </llm-prose>
        if let Some(association) = self.associations.remove(path)
            && self.dissociate_id(association.id)
        {
            self.paths.remove(&association.id);
        }
    }

    fn dissociate_id(&mut self, id: AssociationId) -> bool {
        let was_there = self.sys.dissociate(id);
        if !was_there {
            self.retired.push(id);
        }
        was_there
    }
}

impl<D: DirSys, S: PortSys<D::Dir>> Platform for Ports<D, S> {
    type Root = OpenDirs<D::Dir>;

    fn moment(&mut self) -> Moment {
        Moment::now(&mut self.dirs)
    }

    fn open_root(&mut self) -> Result<OpenDirs<D::Dir>, Errno> {
        OpenDirs::open_root(&mut self.dirs)
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.drain(hints)
    }

    fn stat(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
    ) -> Result<Looked, Errno> {
        let looked = self.stat_and_arm(root, path);
        if looked.is_err() {
            self.dissociate(path);
        }
        looked
    }

    fn list(
        &mut self,
        root: &mut OpenDirs<D::Dir>,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let listed = self.list_and_arm(root, path, full_crawls);
        if listed.is_err() {
            self.dissociate(path);
        }
        listed
    }

    fn forget(&mut self, path: &RelPath) {
        self.dissociate(path);
    }

    fn watcher_stats(&self) -> WatcherStats {
        WatcherStats {
            watches: self.associations.len(),
            capacity: Some(self.sys.capacity()),
            events: self.events,
            ..WatcherStats::default()
        }
    }
}

// <llm-prose>
/// Gander's record of an association. The kernel may not actually have it.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
struct Association {
    id: AssociationId,
    stat: Stat,
    found_by: FoundBy,
    armed_at: ArmedAt,
    // <llm-prose>
    /// A path with a settled association can still be uncovered.
    // </llm-prose>
    settled: bool,
}

// <llm-prose>
/// Uptime in nanoseconds when an association was armed. We use `u64` because `Duration`
/// would make `Association` 8 bytes larger.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
struct ArmedAt(u64);

impl ArmedAt {
    fn new(uptime: Duration) -> Self {
        Self(u64::try_from(uptime.as_nanos()).unwrap_or(u64::MAX))
    }

    fn elapsed_at(self, uptime: Duration) -> Duration {
        uptime.saturating_sub(Duration::from_nanos(self.0))
    }
}

// <llm-prose>
/// A change in either value between two drains warns that the kernel may have silently
/// dropped an event or association.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
struct Signs {
    failed_allocations: FailedAllocations,
    mount_table: MountTableTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associations_are_small() {
        let expected = if cfg!(windows) { 120 } else { 112 };
        assert_eq!(size_of::<Association>(), expected);
    }
}
