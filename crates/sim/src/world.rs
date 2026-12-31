// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The simulated machine that watchy runs on in tests.
//!
//! Each scheduled change goes through three stages:
//!
//! - After a given number of watchy's system calls, it is _due_.
//! - Once applied to the file system, it is _visible_.
//! - Once the simulated kernels queue its events, it is _reported_.
// </llm-prose>

use crate::{
    fs::{Body, CaseRule, Dirent, Effect, Object, Op, Place, SimFs, Version},
    inotify::InotifyKernel,
    owed::{Report, Sign},
    path::SimPath,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, mem,
    rc::Rc,
    time::Duration,
};
use watchy_core::{
    errno::Errno,
    path::RelPath,
    stat::{Ino, Stat},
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
}

impl Scheduled {
    pub fn new(after_calls: u32, op: Op) -> Self {
        Self { after_calls, op }
    }
}

#[derive(Clone, Debug)]
pub struct World {
    pub fs: SimFs,
    pub inotify: InotifyKernel,
    pub(crate) overflows_read: usize,
    // <llm-prose>
    /// Hides mounts, matching Linux before version 5.8.
    // </llm-prose>
    pub hides_mounts: bool,
    pub(crate) ever_mounted: BTreeSet<Place>,
    pub(crate) ever_mounted_paths: BTreeSet<RelPath>,
    scheduled: VecDeque<Scheduled>,
    faults: BTreeMap<u64, Errno>,
    pub injected: Vec<Errno>,
    calls: u64,
    pub looks: Looks,
    touched: Touched,
    // <llm-prose>
    /// Files whose writes watchy may miss, so tests accept stale results for them.
    ///
    /// On Linux, an event names only the path a program used, so watchy can miss writes
    /// through an unknown hard link or a deleted name. `check::Checker` clears this set
    /// before each sync.
    // </llm-prose>
    pub(crate) linked: BTreeSet<Object>,
    pub(crate) ever_linked: BTreeSet<Object>,
    pub changes: usize,
    pub(crate) setbacks: usize,
    pub(crate) name_changes: Vec<NameChange>,
    pub(crate) reports: Vec<Report>,
    log: Vec<String>,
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
            overflows_read: 0,
            hides_mounts: false,
            ever_mounted: BTreeSet::new(),
            ever_mounted_paths: BTreeSet::new(),
            scheduled: VecDeque::new(),
            faults: BTreeMap::new(),
            injected: Vec::new(),
            calls: 0,
            looks: Looks::default(),
            touched: Touched::default(),
            linked: BTreeSet::new(),
            ever_linked: BTreeSet::new(),
            changes: 0,
            setbacks: 0,
            name_changes: Vec::new(),
            reports: Vec::new(),
            log: Vec::new(),
        }))
    }

    pub fn note<F: FnOnce() -> String>(&mut self, line: F) {
        self.log.push(line());
    }

    pub fn log(&self) -> String {
        self.log.join("\n")
    }

    pub(crate) fn pending_changes(&self) -> usize {
        self.scheduled.len()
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

    pub fn clear_faults(&mut self) {
        self.faults.clear();
    }

    pub(crate) fn take_touched(&mut self) -> Touched {
        mem::take(&mut self.touched)
    }

    pub fn run_scheduled(&mut self) {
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

    pub(crate) fn enter_call(&mut self, call: fmt::Arguments<'_>) -> Result<(), Errno> {
        self.run_due();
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
        while let Some(next) = self.scheduled.front_mut() {
            if next.after_calls > 0 {
                next.after_calls -= 1;
                break;
            }
            let next = self.scheduled.pop_front().expect("there is a next change");
            self.apply(&next.op);
        }
    }

    pub fn apply(&mut self, op: &Op) {
        let effects = self.make_visible(op);
        self.report(effects);
    }

    pub fn apply_all(&mut self, ops: &[Op]) {
        for op in ops {
            self.apply(op);
        }
    }

    fn make_visible(&mut self, op: &Op) -> Vec<Effect> {
        let effects = self.fs.apply(op);
        self.changes += 1;
        if let Op::TurnBackClock(_) = op {
            self.setbacks += 1;
        }
        self.note(|| format!("{op:?} -> {effects:?}"));
        let effects = effects.unwrap_or_default();
        self.ever_mounted_paths.extend(self.mounts_in_root());
        for effect in &effects {
            self.touch(effect);
            self.note_known_limits(effect);
        }
        effects
    }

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
            Effect::Created(_)
            | Effect::Removed { .. }
            | Effect::Renamed { .. }
            | Effect::Exchanged { .. }
            | Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_) => {}
        }
    }

    fn report(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            let first_new = self.name_changes.len();
            // <llm-prose>
            // We check whether watchy gets an event here rather than in `make_visible`,
            // because a change counts from when its system call returns.
            // </llm-prose>
            self.note_name_changes(&effect);
            self.inotify.deliver(&self.fs, &effect);
            self.note_reports(&effect, first_new);
        }
    }

    fn note_reports(&mut self, effect: &Effect, first_new: usize) {
        let mut reports = self.inotify.reports(&self.fs, effect);
        for change in &self.name_changes[first_new..] {
            if !change.has_event {
                continue;
            }
            let path = change.path.clone();
            reports.push(Report { path, sign: Sign::Named });
            reports.extend(
                change
                    .contents
                    .iter()
                    .map(|path| Report { path: path.clone(), sign: Sign::Below }),
            );
        }
        self.reports.extend(reports);
    }

    pub(crate) fn take_reports(&mut self) -> Vec<Report> {
        mem::take(&mut self.reports)
    }

    // <llm-prose>
    // Mounts are omitted on purpose, so tests don't check which paths appeared or
    // disappeared because of them.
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
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_) => return,
        };
        let contents: BTreeSet<RelPath> = moved
            .into_iter()
            .filter(|ino| self.fs.entries(*ino).is_ok())
            .flat_map(|ino| self.fs.paths_below(ino))
            .collect();
        for entry in entries {
            for path in self.fs.paths_in_root(&entry.place()) {
                let has_event = !self.fs.is_remote(entry.dir)
                    && self.inotify.names_change(entry, &path);
                self.name_changes.push(NameChange {
                    contents: contents
                        .iter()
                        .map(|below| path.join_path(below))
                        .collect(),
                    path,
                    has_event,
                });
            }
        }
    }

    fn touch(&mut self, effect: &Effect) {
        if let Effect::MountChanged(entry) = effect {
            self.ever_mounted.insert(entry.place());
        }
        self.touched.add(&self.fs, effect);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NameChange {
    pub(crate) path: RelPath,
    // <llm-prose>
    /// For a moved directory, the paths below `path` right before or right after the
    /// change.
    // </llm-prose>
    pub(crate) contents: Vec<RelPath>,
    // <llm-prose>
    /// True if an event tells watchy about `path`.
    // </llm-prose>
    pub(crate) has_event: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Looks {
    pub stats: u64,
    pub listings: u64,
}

// <llm-prose>
/// A set of paths and objects that some changes touched.
///
/// `World::touched` is reset at the start of each sync and holds what changed during it.
/// Watchy guarantees correct results only for paths unchanged during a sync, so
/// `check::Checker` accepts wrong results for these.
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
