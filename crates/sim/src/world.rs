// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The simulated machine that gander runs on in tests.
//!
//! Each scheduled change goes through three stages:
//!
//! - After a given number of gander's system calls, it is _due_.
//! - Once applied to the file system, it is _visible_.
//! - Once the simulated kernels queue its events, it is _reported_.
// </llm-prose>

use crate::{
    client::Client,
    dirs::{ListedMetadata, ListingRule},
    fs::{
        Body, CaseRule, Dirent, EBUSY, EMFILE, Effect, Object, Op, Place, PortFailure,
        SimFs, TOP, Version,
    },
    fsevents::{EventNumber, FseventsKernel, Spelling},
    inotify::InotifyKernel,
    kqueue::{KqueueKernel, QueueId},
    owed::{Report, Sign},
    path::SimPath,
    ports::{PortKernel, SentEvent},
    windows::WindowsKernel,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, mem,
    rc::Rc,
    time::Duration,
};
use watchgoose_core::{
    dirs::MountId,
    errno::Errno,
    kqueue::RegistrationId,
    path::RelPath,
    stat::{Ino, Stat, Timestamp},
};

pub type SharedWorld = Rc<RefCell<World>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheduled {
    // <llm-prose>
    /// This change becomes due after this many system calls, starting once the previous
    /// scheduled change has been reported.
    // </llm-prose>
    pub after_calls: u32,
    pub op: Op,
    // <llm-prose>
    /// Models ZFS reporting a file's removal before removing its name. When set to
    /// `Some(n)`, the name is removed `n` system calls after those events.
    // </llm-prose>
    pub announced_early: Option<u32>,
    // <llm-prose>
    /// Models an illumos change already in progress when gander starts watching a file,
    /// which may not generate an event.
    ///
    /// With `Some(n)`, the change becomes visible `n` system calls after it is due, and
    /// is reported only for files watched when it became due.
    // </llm-prose>
    pub entered_early: Option<u32>,
    // <llm-prose>
    /// Delays reporting the change after it becomes visible.
    ///
    /// With `Some(n)`, `n + 1` system calls run before the report (except `Some(0)`,
    /// which adds no delay), and later changes wait until then. The event port model
    /// doesn't delay a removed file's own events unless `removal_stalls` is set without
    /// `announced_early`.
    // </llm-prose>
    pub reported_late: Option<u32>,
    // <llm-prose>
    /// Splits removing an association into two steps, only in the event port model.
    ///
    /// With `Some(n)`, at least `n + 1` system calls pass between removing the
    /// association from the file and delivering its event. Both steps still happen
    /// immediately for `announced_early` events and for an unmount attempt when the port
    /// holds only one association.
    // </llm-prose>
    pub removal_stalls: Option<u32>,
}

impl Scheduled {
    pub fn new(after_calls: u32, op: Op) -> Self {
        Self {
            after_calls,
            op,
            announced_early: None,
            entered_early: None,
            reported_late: None,
            removal_stalls: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Linux,
    MacOs,
    Illumos,
    Windows,
}

impl System {
    pub const ALL: [Self; 4] = [Self::Linux, Self::MacOs, Self::Illumos, Self::Windows];

    fn reports_writes_at_close(self) -> bool {
        match self {
            Self::MacOs | Self::Windows => true,
            Self::Linux | Self::Illumos => false,
        }
    }

    // <llm-prose>
    /// On illumos, gander watches the files themselves, and events have no names.
    // </llm-prose>
    pub(crate) fn reports_every_link(self) -> bool {
        match self {
            Self::Illumos => true,
            Self::Linux | Self::MacOs | Self::Windows => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct World {
    pub fs: SimFs,
    pub inotify: InotifyKernel,
    pub ports: PortKernel,
    pub fsevents: FseventsKernel,
    pub windows: WindowsKernel,
    pub kqueues: Vec<KqueueKernel>,
    // <llm-prose>
    /// Withholds macOS kqueue notes from the parent directory on mount.
    ///
    /// Every mount method we tried on macOS did post a note, but we haven't tried them
    /// all.
    // </llm-prose>
    pub hides_mounts_from_parent: bool,
    pub most_registrations: usize,
    // <llm-prose>
    /// Limits open file descriptors. This applies only on macOS, because gander keeps
    /// many directories open only there.
    // </llm-prose>
    pub descriptor_limit: usize,
    open_descriptors: OpenDescriptors,
    // <llm-prose>
    /// Omits metadata from directory listings, matching macOS when `getattrlistbulk`
    /// fails.
    // </llm-prose>
    pub lists_names_only: bool,
    // <llm-prose>
    /// Fails a future attempt to take a descriptor (`take_descriptor`) with `EMFILE`: `1`
    /// fails the next attempt, `2` fails the one after it, and `0` fails none.
    // </llm-prose>
    pub failing_descriptor: Cell<u64>,
    pub(crate) refused_descriptors: Cell<usize>,
    pub(crate) overflows_read: usize,
    pub listing: ListingRule,
    pub listed_metadata: ListedMetadata,
    // <llm-prose>
    /// Hides mounts, matching Linux before version 5.8.
    // </llm-prose>
    pub hides_mounts: bool,
    pub(crate) changed_mounts: BTreeSet<Place>,
    pub(crate) ever_mounted: BTreeSet<Place>,
    pub(crate) ever_mounted_paths: BTreeSet<RelPath>,
    pub(crate) new_mount_changes: BTreeSet<RelPath>,
    pub system: System,
    scheduled: VecDeque<Scheduled>,
    removal_announced: bool,
    unreported: Option<Unreported>,
    faults: BTreeMap<u64, Errno>,
    pub injected: Vec<Errno>,
    calls: u64,
    pub looks: Looks,
    pub(crate) clients: Vec<Client>,
    // <llm-prose>
    /// Used by tests to verify that changes actually happened while clients were looking.
    // </llm-prose>
    pub missed_looks: usize,
    touched: Touched,
    // <llm-prose>
    /// Files whose writes gander may miss, so tests accept stale results for them.
    ///
    /// On Linux and macOS, an event names only the path a program used, so gander can
    /// miss writes through an unknown hard link or a deleted name. On macOS, closing a
    /// file that has had several hard links can generate an event with any of those
    /// names, or no event at all. `check::Checker` clears this set before each sync.
    // </llm-prose>
    pub(crate) linked: BTreeSet<Object>,
    pub(crate) ever_linked: BTreeSet<Object>,
    // <llm-prose>
    /// Files whose contents may have changed without changing their `stat` metadata,
    /// which gander can't detect after a `zfs rollback` or a gap in the Windows change
    /// journal. A file with one hard link is removed once a caller reads it.
    // </llm-prose>
    pub(crate) look_alikes: BTreeSet<Object>,
    // <llm-prose>
    /// Directories whose timestamps ReFS updated when a deleted file's last file handle
    /// closed, which generates no event for gander.
    // </llm-prose>
    pub(crate) late_times: BTreeMap<Object, Timestamp>,
    // <llm-prose>
    /// Paths changed by `Op::RollBack`: they can match what gander last read even if a
    /// client saw something else there in between.
    // </llm-prose>
    pub(crate) rolled_back: BTreeSet<RelPath>,
    pub(crate) failed_removals: BTreeSet<RelPath>,
    pub changes: usize,
    pub(crate) setbacks: usize,
    pub(crate) root_changes: usize,
    pub(crate) name_changes: Vec<NameChange>,
    pub(crate) reports: Vec<Report>,
    // <llm-prose>
    /// macOS changes whose events gander hasn't read yet, or will never receive.
    // </llm-prose>
    pub(crate) unheard: Vec<Unheard>,
    // <llm-prose>
    /// Counts changes that failed or had no effect.
    ///
    /// Exhaustive tests treat a run as redundant only if
    /// `failed_changes > refused_changes`, because they already test the same run without
    /// that change. If all failures are refusals (`refused_changes`, a subset of this
    /// count), they still try other timings, because the change can succeed then.
    // </llm-prose>
    pub failed_changes: usize,
    // <llm-prose>
    /// Subset of `failed_changes` that failed only because gander still held a file
    /// handle on the deleted root. They can succeed at another time.
    // </llm-prose>
    pub refused_changes: usize,
    log: Vec<String>,
    // <llm-prose>
    /// Enables recording the run log. Exhaustive tests disable this because formatting
    /// log lines dominates runtime, then turn it back on to rerun failures.
    // </llm-prose>
    pub logging: bool,
}

impl World {
    // <llm-prose>
    /// Creates a new world with the root directory and an unwatched `out` directory for
    /// moving files into and out of the root.
    // </llm-prose>
    pub fn new(case: CaseRule, granularity: Duration) -> SharedWorld {
        let mut fs = SimFs::new(case, granularity);
        for dir in [SimPath::root(), SimPath::from("out")] {
            fs.apply(&Op::Mkdir(dir)).expect("the initial directories are created");
        }
        Rc::new(RefCell::new(Self {
            fs,
            inotify: InotifyKernel::default(),
            ports: PortKernel::default(),
            fsevents: FseventsKernel::default(),
            windows: WindowsKernel::default(),
            kqueues: Vec::new(),
            hides_mounts_from_parent: false,
            most_registrations: 0,
            descriptor_limit: usize::MAX,
            open_descriptors: OpenDescriptors::default(),
            lists_names_only: false,
            failing_descriptor: Cell::new(0),
            refused_descriptors: Cell::new(0),
            overflows_read: 0,
            listing: ListingRule::Live,
            listed_metadata: ListedMetadata::None,
            hides_mounts: false,
            changed_mounts: BTreeSet::new(),
            ever_mounted: BTreeSet::new(),
            ever_mounted_paths: BTreeSet::new(),
            new_mount_changes: BTreeSet::new(),
            system: System::Linux,
            scheduled: VecDeque::new(),
            removal_announced: false,
            unreported: None,
            faults: BTreeMap::new(),
            injected: Vec::new(),
            calls: 0,
            looks: Looks::default(),
            clients: Vec::new(),
            missed_looks: 0,
            touched: Touched::default(),
            linked: BTreeSet::new(),
            ever_linked: BTreeSet::new(),
            look_alikes: BTreeSet::new(),
            late_times: BTreeMap::new(),
            rolled_back: BTreeSet::new(),
            failed_removals: BTreeSet::new(),
            changes: 0,
            setbacks: 0,
            root_changes: 0,
            name_changes: Vec::new(),
            reports: Vec::new(),
            unheard: Vec::new(),
            failed_changes: 0,
            refused_changes: 0,
            log: Vec::new(),
            logging: true,
        }))
    }

    // <llm-prose>
    /// Replaces the whole world with `saved`, an earlier clone.
    ///
    /// This clears the open descriptors first because cloning gander's side of the saved
    /// run reopens each handle's descriptor, and the saved originals must not count.
    // </llm-prose>
    pub(crate) fn restore(&mut self, saved: &Self) {
        self.windows.close_handle();
        self.open_descriptors.0.borrow_mut().clear();
        *self = saved.clone();
    }

    pub fn note<F: FnOnce() -> String>(&mut self, line: F) {
        if self.logging {
            self.log.push(line());
        }
    }

    pub fn log(&self) -> String {
        self.log.join("\n")
    }

    // <llm-prose>
    /// A change with `announced_early` or `entered_early` stays in `scheduled` until it
    /// is visible.
    // </llm-prose>
    pub(crate) fn pending_changes(&self) -> usize {
        let has_first_step =
            self.removal_announced || self.ports.hooked_on_entry.is_some();
        let is_next_started = self.unreported.is_none() && has_first_step;
        self.scheduled.len() - usize::from(is_next_started)
    }

    pub(crate) fn root_ino(&self) -> Result<Ino, Errno> {
        self.fs.resolve(&SimPath::root())
    }

    pub(crate) fn has_readable_root(&self) -> bool {
        let is_dir = |ino| self.fs.entries(ino).is_ok();
        self.root_ino().is_ok_and(|ino| is_dir(ino) && self.fs.is_readable(ino))
    }

    pub(crate) fn mounts_in_root(&self) -> BTreeSet<RelPath> {
        self.fs
            .mount_points()
            .iter()
            .filter_map(SimPath::relative_to_root)
            .filter(|path| !path.is_root())
            .collect()
    }

    pub fn schedule(&mut self, ops: Vec<Scheduled>) {
        self.scheduled.extend(ops);
    }

    // <llm-prose>
    /// Fails a future system call with `error`, where `1` means the next call.
    // </llm-prose>
    pub fn fail_call(&mut self, calls_from_now: u64, error: Errno) {
        self.faults.insert(self.calls + calls_from_now, error);
    }

    pub fn has_faults(&self) -> bool {
        !self.faults.is_empty()
    }

    // <llm-prose>
    /// In the simulator, gander's cookie files are on `TOP`'s volume, and on macOS gander
    /// relies on events only from the volume that has them.
    // </llm-prose>
    pub(crate) fn has_no_cookies(&self, volume: MountId) -> bool {
        let top = self.fs.inode(TOP).expect("the top directory is never removed");
        self.system == System::MacOs && volume != top.mount.id
    }

    pub fn clear_faults(&mut self) {
        self.faults.clear();
    }

    pub(crate) fn take_touched(&mut self) -> Touched {
        mem::take(&mut self.touched)
    }

    pub fn take_descriptor(&self) -> Result<OpenDescriptor, Errno> {
        let open = self.open_descriptors.0.borrow().len();
        let failing = self.failing_descriptor.get();
        self.failing_descriptor.set(failing.saturating_sub(1));
        if failing == 1 || self.system == System::MacOs && open >= self.descriptor_limit {
            self.refused_descriptors.set(self.refused_descriptors.get() + 1);
            return Err(EMFILE);
        }
        Ok(self.open_descriptors.open())
    }

    pub fn add_kqueue(&mut self) -> QueueId {
        self.kqueues.push(KqueueKernel::default());
        QueueId(self.kqueues.len() - 1)
    }

    pub fn kqueue(&mut self, QueueId(queue): QueueId) -> &mut KqueueKernel {
        &mut self.kqueues[queue]
    }

    pub fn register(&mut self, queue: QueueId, id: RegistrationId, ino: Ino) {
        self.kqueue(queue).register(id, ino);
        let count = self.kqueues.iter().map(KqueueKernel::registration_count).sum();
        self.most_registrations = self.most_registrations.max(count);
    }

    // <llm-prose>
    /// Because macOS and Windows report a write only when the file closes, gander may not
    /// have the latest contents for these files yet.
    // </llm-prose>
    pub(crate) fn unreported_writes(&self) -> BTreeSet<Object> {
        if self.system.reports_writes_at_close() {
            self.fs.written_open_files()
        } else {
            BTreeSet::new()
        }
    }

    pub fn calls(&self) -> u64 {
        self.calls
    }

    pub fn run_scheduled(&mut self) {
        self.finish_change();
        while let Some(next) = self.scheduled.pop_front() {
            self.apply(&next.op);
        }
    }

    // <llm-prose>
    /// Counts as one system call for the schedule, without counting in `calls` or
    /// triggering `fail_call`.
    ///
    /// Depending on the schedule, this may only shorten a delay, or it may run several
    /// changes that are due.
    // </llm-prose>
    pub fn wait(&mut self) {
        self.note(|| "  waiting".to_owned());
        self.run_due();
    }

    fn step_clients(&mut self) -> bool {
        let mut clients = mem::take(&mut self.clients);
        let mut has_run = false;
        for client in &mut clients {
            has_run |= client.step(self);
        }
        self.clients = clients;
        has_run
    }

    pub fn is_seen_by_a_client(&mut self, path: &RelPath) -> bool {
        self.clients
            .iter_mut()
            .flat_map(Client::states)
            .any(|state| state.seen.contains_key(path))
    }

    pub(crate) fn run_clients(&mut self) {
        while self.clients.iter().any(Client::is_busy) {
            self.run_due();
            if !self.step_clients() {
                return;
            }
        }
    }

    pub(crate) fn enter_call(&mut self, call: fmt::Arguments<'_>) -> Result<(), Errno> {
        self.run_due();
        self.step_clients();
        self.calls += 1;
        self.note(|| format!("  {call}"));
        match self.faults.remove(&self.calls) {
            Some(error) => {
                self.note(|| format!("  ! {error:?}"));
                self.injected.push(error);
                Err(error)
            }
            None => Ok(()),
        }
    }

    fn run_due(&mut self) {
        if let Some(unreported) = &mut self.unreported {
            if unreported.after_calls > 0 {
                unreported.after_calls -= 1;
                return;
            }
            self.report();
            if self.unreported.is_some() {
                return;
            }
        }
        while let Some(next) = self.scheduled.front_mut() {
            if next.after_calls > 0 {
                next.after_calls -= 1;
                break;
            }
            if let Some(delay) = next.announced_early.take() {
                next.after_calls = delay;
                let op = next.op.clone();
                self.announce_removal(&op);
                self.removal_announced = true;
                continue;
            }
            if let Some(delay) = next.entered_early.take() {
                next.after_calls = delay;
                self.ports.hooked_on_entry = Some(self.ports.hooked_inodes());
                continue;
            }
            let next = self.scheduled.pop_front().expect("there is a next change");
            self.ports.stalls_removals = next.removal_stalls.is_some();
            let effects = self.make_visible(&next.op);
            let after_calls = next.reported_late.unwrap_or(0);
            let removal_stalls = next.removal_stalls;
            self.unreported = Some(Unreported { effects, after_calls, removal_stalls });
            if after_calls > 0 {
                break;
            }
            self.report();
            if self.unreported.is_some() {
                break;
            }
        }
    }

    // <llm-prose>
    /// Must run for every removal, whether `announced_early` is set or not, because
    /// `PortKernel::deliver` handles only the directory's event.
    // </llm-prose>
    fn announce_removal(&mut self, op: &Op) {
        if let Op::Remove(path) = op
            && let Ok(entry) = self.fs.dirent(path)
        {
            self.note(|| format!("announced {op:?}"));
            self.touched.add_entry(&self.fs, &entry);
            self.touched.add_aliases(&self.fs, entry.ino);
            self.ports.detach(&entry);
            self.note_port_reports();
        }
    }

    pub fn apply(&mut self, op: &Op) {
        self.finish_change();
        let effects = self.make_visible(op);
        self.unreported =
            Some(Unreported { effects, after_calls: 0, removal_stalls: None });
        self.finish_change();
    }

    pub fn apply_all(&mut self, ops: &[Op]) {
        for op in ops {
            self.apply(op);
        }
    }

    pub(crate) fn finish_change(&mut self) {
        while self.unreported.is_some() {
            self.report();
        }
    }

    // <llm-prose>
    /// Paths that had an event yet can still look unchanged:
    ///
    /// - A `zfs rollback` restores the old timestamps, which is a known limit.
    /// - ZFS reports a removal first, and the removal can then fail.
    // </llm-prose>
    pub(crate) fn as_before(&self) -> BTreeSet<RelPath> {
        self.rolled_back.union(&self.failed_removals).cloned().collect()
    }

    fn make_visible(&mut self, op: &Op) -> Vec<Effect> {
        if !mem::replace(&mut self.removal_announced, false) {
            self.announce_removal(op);
        }
        if let Op::FailInPorts(failure, count) = op {
            match failure {
                PortFailure::Allocation => self.ports.failing_allocations = *count,
                PortFailure::Comparison => self.ports.failing_comparisons = *count,
            }
        }
        let before_rollback = (*op == Op::RollBack).then(|| contents(&self.fs));
        let root = |fs: &SimFs| fs.object(fs.resolve(&SimPath::root()).ok()?);
        let root_before = root(&self.fs);
        let is_refused = self.windows.has_pending_delete(&self.fs) && puts_at_root(op)
            || self.system == System::Windows
                && self.windows.refuses_rename(&self.fs, op);
        let effects = if is_refused { Err(EBUSY) } else { self.fs.apply(op) };
        self.refused_changes += usize::from(is_refused);
        self.root_changes += usize::from(root(&self.fs) != root_before);
        if let Some(before) = before_rollback {
            self.note_rollback(&before);
        }
        self.changes += 1;
        if let Op::TurnBackClock(_) = op {
            self.setbacks += 1;
        }
        if let Op::Remove(path) = op
            && effects.is_err()
            && self.fs.dirent(path).is_ok()
        {
            self.failed_removals.extend(path.relative_to_root());
        }
        self.note(|| format!("{op:?} -> {effects:?}"));
        let has_done_nothing = match &effects {
            Ok(effects) => effects.is_empty() && !op.is_silent(),
            Err(_) => true,
        };
        if has_done_nothing {
            self.failed_changes += 1;
        }
        let effects = effects.unwrap_or_default();
        self.ever_mounted_paths.extend(self.mounts_in_root());
        for effect in &effects {
            self.touch(effect);
            self.note_known_limits(effect);
        }
        effects
    }

    fn note_rollback(&mut self, before: &BTreeMap<SimPath, (Stat, Version)>) {
        let after = contents(&self.fs);
        let changed =
            before.keys().chain(after.keys()).filter(|p| before.get(p) != after.get(p));
        self.rolled_back.extend(changed.filter_map(SimPath::relative_to_root));
        let is_look_alike = |(stat, version): &&(Stat, Version)| {
            after.values().any(|(s, v)| s == stat && v != version)
        };
        let look_alikes = before.values().filter(is_look_alike);
        self.look_alikes
            .extend(look_alikes.filter_map(|(stat, _)| self.fs.object_of(stat)));
    }

    // <llm-prose>
    /// On ReFS, closing a deleted file also updates its directory's timestamps, so this
    /// mutates `self.fs` in addition to recording known limits.
    // </llm-prose>
    fn note_known_limits(&mut self, effect: &Effect) {
        match effect {
            Effect::Linked(entry) => {
                let file = self.fs.object(entry.ino);
                self.linked.extend(file);
                self.ever_linked.extend(file);
            }
            Effect::WrittenWhileOpen(Dirent { ino, .. })
            | Effect::WrittenWithoutName(ino)
                if self.fs.is_open_without_name(*ino) =>
            {
                self.linked.extend(self.fs.object(*ino));
            }
            Effect::ClosedAfterWrite(ino)
                if self.system.reports_writes_at_close()
                    && self.fsevents.was_linked(*ino) =>
            {
                self.linked.extend(self.fs.object(*ino));
            }
            Effect::ClosedAfterDelete(dir)
                if self.system == System::Windows && self.windows.closes_move_times =>
            {
                self.fs.move_times(*dir);
                self.touched.add_aliases(&self.fs, *dir);
                let written = self.fs.stat_inode(*dir).mtime;
                let dir = self.fs.object(*dir);
                self.late_times.extend(dir.map(|dir| (dir, written)));
            }
            Effect::Created(_)
            | Effect::Removed { .. }
            | Effect::Renamed { .. }
            | Effect::Exchanged { .. }
            | Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => {}
        }
    }

    // <llm-prose>
    /// An empty `effects` list in `self.unreported` means only stalled event port
    /// removals remain, and each later call advances them by one step.
    // </llm-prose>
    fn report(&mut self) {
        let Some(Unreported { effects, removal_stalls, .. }) = self.unreported.take()
        else {
            return;
        };
        let is_stalled = effects.is_empty();
        for effect in effects {
            let first_new = self.name_changes.len();
            // <llm-prose>
            // We check whether gander gets an event here rather than in `make_visible`,
            // because a change counts from when its system call returns.
            // </llm-prose>
            self.note_name_changes(&effect);
            self.inotify.deliver(&self.fs, &effect);
            self.ports.deliver(&self.fs, &effect);
            self.fsevents.deliver(&self.fs, &effect);
            let has_had_links = if let Effect::ClosedAfterWrite(ino) = &effect {
                self.fsevents.was_linked(*ino)
            } else {
                false
            };
            self.windows.deliver(&self.fs, &effect, has_had_links);
            for kqueue in &mut self.kqueues {
                kqueue.deliver(&self.fs, &effect, self.hides_mounts_from_parent);
            }
            self.note_reports(&effect, first_new);
        }
        self.ports.hooked_on_entry = None;
        if is_stalled {
            self.ports.finish_removal();
        }
        self.note_port_reports();
        self.unreported = self.ports.has_removals().then(|| Unreported {
            effects: Vec::new(),
            after_calls: removal_stalls.unwrap_or(0),
            removal_stalls,
        });
        if self.unreported.is_none() {
            self.ports.stalls_removals = false;
        }
    }

    fn note_reports(&mut self, effect: &Effect, first_new: usize) {
        let mut reports = match self.system {
            System::Linux => self.inotify.reports(&self.fs, effect),
            System::MacOs => {
                self.note_unheard(effect);
                self.fsevents.reports()
            }
            System::Illumos => Vec::new(),
            System::Windows => {
                self.windows.reports(&self.fs, effect, self.root_ino().ok())
            }
        };
        for change in &self.name_changes[first_new..] {
            let (has_name, event) = match self.system {
                System::Linux | System::Windows => (change.has_event, None),
                System::MacOs => {
                    let event = self.fsevents.event_about(&change.path_in_event);
                    (event.is_some(), event)
                }
                System::Illumos => (false, None),
            };
            if !has_name {
                continue;
            }
            if self.system != System::MacOs {
                let path = change.path_in_event.clone();
                reports.push(Report { path, sign: Sign::Named });
            }
            // <llm-prose>
            // Gander looks up remembered descendants under the event's path, so a
            // different spelling from the listed name misses them, which is a known
            // limit.
            // </llm-prose>
            if self.fsevents.spelling == Spelling::AsListed {
                reports.extend(
                    change.contents.iter().map(|path| Report {
                        path: path.clone(),
                        sign: Sign::Below(event),
                    }),
                );
            }
        }
        self.reports.extend(reports);
    }

    fn note_unheard(&mut self, effect: &Effect) {
        let events = self.fsevents.sent_events();
        if events.is_empty() {
            return;
        }
        let mut touched = Touched::default();
        touched.add(&self.fs, effect);
        // <llm-prose>
        // `Touched::add` skips `ClosedAfterWrite`, and on macOS gander hears about those
        // writes only on close.
        // </llm-prose>
        if let Effect::ClosedAfterWrite(ino) = effect {
            touched.add_aliases(&self.fs, *ino);
        }
        self.unheard.push(Unheard { events, touched });
    }

    pub(crate) fn take_reports(&mut self) -> Vec<Report> {
        self.note_port_reports();
        mem::take(&mut self.reports)
    }

    // <llm-prose>
    /// Removes changes from `unheard` once gander has read all their events from
    /// FSEvents, and returns the paths touched by the remaining unheard changes.
    // </llm-prose>
    pub(crate) fn take_heard(&mut self) -> Touched {
        let unread: BTreeSet<EventNumber> = self.fsevents.unread().collect();
        let is_heard = |event: &Option<EventNumber>| {
            event.is_some_and(|event| !unread.contains(&event))
        };
        self.unheard.retain(|change| !change.events.iter().all(is_heard));
        let mut paths = Touched::default();
        for change in &self.unheard {
            paths.extend(&change.touched);
        }
        paths
    }

    fn note_port_reports(&mut self) {
        // <llm-prose>
        // An event's file may no longer be at `event.path`, for example because something
        // was mounted over it.
        // </llm-prose>
        let fs = &self.fs;
        let is_there = |event: &SentEvent| {
            event
                .changed
                .is_none_or(|ino| fs.resolve(&SimPath::in_root(&event.path)) == Ok(ino))
        };
        let sent = mem::take(&mut self.ports.sent).into_iter().filter(is_there);
        self.reports.extend(
            sent.map(|event| Report {
                path: event.path,
                sign: Sign::Association(event.id),
            }),
        );
    }

    // <llm-prose>
    // Mounts and rollbacks are omitted on purpose, so tests don't check which paths
    // appeared or disappeared because of them.
    // </llm-prose>
    fn note_name_changes(&mut self, effect: &Effect) {
        let (entries, moved) = match effect {
            Effect::Created(entry)
            | Effect::Linked(entry)
            | Effect::Removed { entry, .. } => (vec![entry], vec![]),
            Effect::Renamed { from, to, .. } => (vec![from, to], vec![to.ino]),
            Effect::Exchanged { a, b } => (vec![a, b], vec![a.ino, b.ino]),
            Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => return,
        };
        let contents: BTreeSet<RelPath> = moved
            .into_iter()
            .filter(|ino| self.fs.entries(*ino).is_ok())
            .flat_map(|ino| self.fs.paths_below(ino))
            .collect();
        let root = self.root_ino().ok();
        for entry in entries {
            for path in self.fs.paths_in_root(&entry.place()) {
                let has_event = !self.fs.is_remote(entry.dir)
                    && match self.system {
                        System::Linux => self.inotify.names_change(entry, &path),
                        System::MacOs => self.fsevents.names_change(effect),
                        System::Illumos => self.ports.reports_move(effect),
                        System::Windows => self
                            .windows
                            .names_change(&self.fs, root, effect, entry, &path),
                    };
                self.name_changes.push(NameChange {
                    contents: contents
                        .iter()
                        .map(|below| path.join_path(below))
                        .collect(),
                    path_in_event: self.fsevents.spelled(effect, entry, &path),
                    path,
                    has_event,
                });
            }
        }
        if self.system == System::Windows
            && let Effect::Renamed { to, replaced: Some(replaced), .. } = effect
            && replaced.entry.name != to.name
        {
            for path in self.fs.paths_in_root(&replaced.entry.place()) {
                self.name_changes.push(NameChange {
                    contents: Vec::new(),
                    path_in_event: path.clone(),
                    path,
                    has_event: false,
                });
            }
        }
    }

    fn touch(&mut self, effect: &Effect) {
        if let Effect::MountChanged(entry) = effect {
            self.changed_mounts.insert(entry.place());
            self.ever_mounted.insert(entry.place());
            self.new_mount_changes.extend(self.fs.paths_in_root(&entry.place()));
        }
        self.touched.add(&self.fs, effect);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NameChange {
    pub(crate) path: RelPath,
    pub(crate) path_in_event: RelPath,
    // <llm-prose>
    /// For a moved directory, the paths below `path` right before or right after the
    /// change.
    // </llm-prose>
    pub(crate) contents: Vec<RelPath>,
    // <llm-prose>
    /// True if an event tells gander about `path`, or on illumos (where events carry no
    /// names) if an event reports the moved file.
    // </llm-prose>
    pub(crate) has_event: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Looks {
    pub stats: u64,
    pub listings: u64,
}

#[derive(Clone, Debug)]
struct Unreported {
    effects: Vec<Effect>,
    after_calls: u32,
    removal_stalls: Option<u32>,
}

// <llm-prose>
/// Clones of a `World` share this.
// </llm-prose>
#[derive(Clone, Debug, Default)]
struct OpenDescriptors(Rc<RefCell<BTreeMap<DescriptorNumber, usize>>>);

impl OpenDescriptors {
    fn open(&self) -> OpenDescriptor {
        let mut clones = self.0.borrow_mut();
        let number = (0..)
            .map(DescriptorNumber)
            .find(|number| !clones.contains_key(number))
            .expect("there are more numbers than open descriptors");
        clones.insert(number, 1);
        OpenDescriptor { number, all: self.clone() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DescriptorNumber(usize);

#[derive(Debug)]
pub struct OpenDescriptor {
    number: DescriptorNumber,
    all: OpenDescriptors,
}

impl Clone for OpenDescriptor {
    fn clone(&self) -> Self {
        *self.all.0.borrow_mut().entry(self.number).or_default() += 1;
        Self { number: self.number, all: self.all.clone() }
    }
}

impl Drop for OpenDescriptor {
    fn drop(&mut self) {
        let mut clones = self.all.0.borrow_mut();
        // <llm-prose>
        // Descriptors from a saved run can already be gone, because `World::restore`
        // clears the map.
        // </llm-prose>
        if let Some(count) = clones.get_mut(&self.number) {
            *count -= 1;
            if *count == 0 {
                clones.remove(&self.number);
            }
        }
    }
}

// <llm-prose>
/// `None` in `events` means FSEvents never delivers that event.
// </llm-prose>
#[derive(Clone, Debug)]
pub(crate) struct Unheard {
    events: Vec<Option<EventNumber>>,
    touched: Touched,
}

// <llm-prose>
/// A set of paths and objects that some changes touched.
///
/// - `World::touched` is reset at the start of each sync and holds what changed during
///   it. Gander guarantees correct results only for paths unchanged during a sync, so
///   `check::Checker` accepts wrong results for these.
/// - `Unheard::touched` and the result of `World::take_heard` hold what was touched by
///   changes whose events gander hasn't read yet, including changes from before the sync.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct Touched {
    exact: BTreeSet<SimPath>,
    subtrees: BTreeSet<SimPath>,
    pub(crate) objects: BTreeSet<Object>,
}

impl Touched {
    fn add(&mut self, fs: &SimFs, effect: &Effect) {
        match effect {
            Effect::Created(entry) | Effect::MountChanged(entry) => {
                self.add_entry(fs, entry)
            }
            Effect::Linked(entry) | Effect::Removed { entry, .. } => {
                self.add_entry(fs, entry);
                self.add_aliases(fs, entry.ino);
            }
            Effect::Renamed { from, to, replaced } => {
                self.add_entry(fs, from);
                self.add_entry(fs, to);
                self.add_aliases(fs, to.ino);
                if let Some(replaced) = replaced {
                    self.add_entry(fs, &replaced.entry);
                    self.add_aliases(fs, replaced.entry.ino);
                }
            }
            Effect::Exchanged { a, b } => {
                self.add_entry(fs, a);
                self.add_entry(fs, b);
                self.add_aliases(fs, a.ino);
                self.add_aliases(fs, b.ino);
            }
            Effect::Written(entry)
            | Effect::WrittenWhileOpen(entry)
            | Effect::AttributesChanged(entry) => {
                self.add_aliases(fs, entry.ino);
            }
            Effect::WrittenWithoutName(ino) => self.add_aliases(fs, *ino),
            // <llm-prose>
            // `ClosedAfterWrite`'s write was already recorded when it happened, and
            // `note_known_limits` adds the directory whose timestamps `ClosedAfterDelete`
            // updates.
            // </llm-prose>
            Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::UnmountAttempted => {}
            Effect::RolledBack => {
                self.subtrees.insert(SimPath::top());
                let live = fs.live_paths().into_iter();
                let objects = live.filter_map(|(_, ino)| fs.object(ino));
                self.objects.extend(objects);
            }
        }
    }

    fn add_entry(&mut self, fs: &SimFs, entry: &Dirent) {
        self.subtrees.extend(fs.paths_of_name(entry.dir, &entry.name));
        self.exact.extend(fs.paths_of(entry.dir));
    }

    fn add_aliases(&mut self, fs: &SimFs, ino: Ino) {
        self.objects.extend(fs.object(ino));
        if fs.inode(ino).is_some() {
            self.subtrees.extend(fs.paths_of(ino));
        }
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        self.exact.extend(other.exact.iter().cloned());
        self.subtrees.extend(other.subtrees.iter().cloned());
        self.objects.extend(&other.objects);
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.subtrees.is_empty()
    }

    pub(crate) fn contains_spelling(&self, path: &RelPath) -> bool {
        let path = SimPath::in_root(path).as_rel_path().spelling_key();
        let mut subtrees = self.subtrees.iter();
        subtrees.any(|top| path.starts_with(&top.as_rel_path().spelling_key()))
    }

    pub fn contains(&self, path: &RelPath) -> bool {
        let path = SimPath::in_root(path);
        self.exact.contains(&path)
            || self.subtrees.iter().any(|subtree| path.is_at_or_below(subtree))
    }
}

// <llm-prose>
/// A simulated file opened by a program, where `version` stands in for the contents it
/// reads.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedFile {
    pub stat: Stat,
    pub version: Version,
}

impl OpenedFile {
    pub fn open(fs: &SimFs, path: &RelPath) -> Option<Self> {
        let ino = fs.resolve(&SimPath::in_root(path)).ok()?;
        let inode = fs.inode(ino)?;
        match inode.body {
            Body::File => Some(Self { stat: fs.stat_inode(ino), version: inode.version }),
            Body::Symlink | Body::Dir { .. } => None,
        }
    }
}

fn contents(fs: &SimFs) -> BTreeMap<SimPath, (Stat, Version)> {
    let live = fs.live_paths().into_iter();
    live.filter_map(|(path, ino)| {
        Some((path, (fs.stat_inode(ino), fs.inode(ino)?.version)))
    })
    .collect()
}

fn puts_at_root(op: &Op) -> bool {
    match op {
        Op::Create(to)
        | Op::Mkdir(to)
        | Op::Symlink(to)
        | Op::Link(_, to)
        | Op::Rename(_, to) => *to == SimPath::root(),
        Op::Remove(_)
        | Op::Exchange(..)
        | Op::Write(_)
        | Op::WriteKeepingTimes(_)
        | Op::Open(_)
        | Op::WriteOpen(_)
        | Op::Close(_)
        | Op::Chmod(..)
        | Op::SetMtimeAhead(..)
        | Op::AdvanceClock(_)
        | Op::TurnBackClock(_)
        | Op::SetClockAhead(_)
        | Op::Mount(_)
        | Op::Unmount(_)
        | Op::FailToUnmount
        | Op::FailInPorts(..)
        | Op::TakeSnapshot
        | Op::RollBack => false,
    }
}
