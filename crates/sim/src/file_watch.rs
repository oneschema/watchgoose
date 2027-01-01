// SPDX-License-Identifier: MPL-2.0

use crate::{
    fs::{
        Body, CaseRule, Dirent, EACCES, ELOOP, ENOENT, ENOSPC, ENOTDIR, Effect, Object,
        Op, SimFs, TOP, Version,
    },
    path::SimPath,
    world::System,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fmt, mem,
    rc::Rc,
    time::{Duration, Instant},
};
use watchgoose_core::{
    errno::{Errno, ErrnoKind},
    file_watch::{
        DirectoryRule, EventRules, EventsLost, FileEvent, FileEventKind, FilePath,
        FileQueue, FileSys, LastLink, Opened, Rules,
    },
    path::Name,
    stat::{Ino, Stat, Timestamp},
};

const MOST_LINKS: usize = 40;
const CHECKS_DONT_MATTER: Duration = Duration::ZERO;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOp {
    Fs(Op),
    SymlinkTo(SimPath, &'static str),
    // <llm-prose>
    /// Models ZFS generating a deleted file's events before the file is gone. The next
    /// `FinishRemovals` removes the name.
    // </llm-prose>
    AnnounceRemoval(SimPath),
    FinishRemovals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Truth {
    pub stat: Stat,
    pub version: Version,
}

#[derive(Clone)]
pub struct FileWorld(Rc<RefCell<Inner>>);

struct Inner {
    system: System,
    check_interval: Duration,
    reports_writes: bool,
    fs: SimFs,
    link_targets: BTreeMap<Ino, &'static str>,
    announced: Vec<SimPath>,
    start: Instant,
    kernel: Kernel,
    calls: u64,
    before_call: Option<Rc<dyn Fn()>>,
}

impl FileWorld {
    pub fn new(
        system: System,
        case: CaseRule,
        granularity: Duration,
        check_interval: Duration,
    ) -> Self {
        Self(Rc::new(RefCell::new(Inner {
            system,
            check_interval,
            reports_writes: true,
            fs: SimFs::new(case, granularity),
            link_targets: BTreeMap::new(),
            announced: Vec::new(),
            start: Instant::now(),
            kernel: Kernel::default(),
            calls: 0,
            before_call: None,
        })))
    }

    pub fn set_before_call(&self, run: Option<Rc<dyn Fn()>>) {
        self.0.borrow_mut().before_call = run;
    }

    pub fn now(&self) -> Instant {
        let inner = self.0.borrow();
        inner.start + inner.fs.uptime()
    }

    pub fn calls(&self) -> u64 {
        self.0.borrow().calls
    }

    pub fn watch_count(&self) -> usize {
        self.0.borrow().kernel.watches.len()
    }

    pub fn dropped_events(&self) -> usize {
        self.0.borrow().kernel.dropped_events
    }

    pub fn has_events(&self) -> bool {
        let inner = self.0.borrow();
        !inner.kernel.queue.is_empty() || inner.kernel.has_lost
    }

    pub fn has_remote_dirs(&self, has_remote_dirs: bool) {
        self.0.borrow_mut().fs.has_remote_dirs = has_remote_dirs;
    }

    pub fn limit_port(&self, capacity: usize) {
        self.0.borrow_mut().kernel.port_capacity = capacity;
    }

    pub fn report_writes(&self, reports_writes: bool) {
        self.0.borrow_mut().reports_writes = reports_writes;
    }

    pub fn limit(&self, queue: usize, watches: usize) {
        let kernel = &mut self.0.borrow_mut().kernel;
        kernel.queue_limit = queue;
        kernel.watch_limit = watches;
    }

    // <llm-prose>
    /// Applies `op`, doing nothing if the change isn't possible.
    // </llm-prose>
    pub fn apply(&self, op: &FileOp) -> Vec<Effect> {
        let mut inner = self.0.borrow_mut();
        let effects = match op {
            FileOp::Fs(op) => inner.fs.apply(op),
            FileOp::SymlinkTo(path, target) => {
                let effects = inner.fs.apply(&Op::Symlink(path.clone()));
                if let Ok([Effect::Created(entry)]) = effects.as_deref() {
                    inner.link_targets.insert(entry.ino, target);
                }
                effects
            }
            FileOp::AnnounceRemoval(path) => {
                if let Ok(entry) = inner.fs.dirent(path) {
                    let Inner { kernel, system, .. } = &mut *inner;
                    kernel.post(*system, entry.ino, Note::Other);
                    inner.announced.push(path.clone());
                }
                return Vec::new();
            }
            FileOp::FinishRemovals => {
                let removals = mem::take(&mut inner.announced);
                let mut all = Vec::new();
                for path in removals {
                    let effects = inner.fs.apply(&Op::Remove(path)).unwrap_or_default();
                    for effect in &effects {
                        // <llm-prose>
                        // `AnnounceRemoval` already posted the event for the file itself.
                        // </llm-prose>
                        if let Effect::Removed { entry, freed } = effect {
                            let note = Note::Name(entry.name.clone());
                            inner.post(entry.dir, note);
                            if *freed {
                                inner.kernel.end(entry.ino);
                            }
                        }
                    }
                    all.extend(effects);
                }
                return all;
            }
        };
        let effects = effects.unwrap_or_default();
        for effect in &effects {
            inner.deliver(effect);
        }
        effects
    }

    pub fn truth(&self, path: &str) -> Result<Truth, Errno> {
        let inner = self.0.borrow();
        let found = inner.resolve(path.as_bytes(), LastLink::Follow)?;
        let version = inner.fs.inode(found.ino).expect("it was found").version;
        Ok(Truth { stat: inner.fs.stat_inode(found.ino), version })
    }

    pub fn watched_places(&self, path: &str) -> WatchedPlaces {
        let inner = self.0.borrow();
        let target = inner.resolve(path.as_bytes(), LastLink::Follow);
        let mut prefix = path;
        let mut name = None;
        while let Some((parent, last)) = without_directory_end(prefix).rsplit_once('/') {
            if last == ".." {
                prefix = parent;
                continue;
            }
            let parent_path = if parent.is_empty() { "/" } else { parent };
            let parent_dir = inner.resolve(parent_path.as_bytes(), LastLink::Follow);
            if let Ok(dir) = parent_dir
                && inner.fs.entries(dir.ino).is_ok()
            {
                name = Some((dir.ino, Name::new(last.as_bytes()).expect("a valid name")));
                break;
            }
            prefix = parent;
        }
        // <llm-prose>
        // In `/a/b/..`, `b` isn't the last name, so only a check of the file needs to
        // notice if `b` is replaced. The directory stays watched while the path is
        // missing or when rules always watch directories.
        // </llm-prose>
        let is_mac = inner.system == System::MacOs;
        if is_mac && target.is_ok() && without_directory_end(path).ends_with("/..") {
            name = None;
        }
        WatchedPlaces { target: target.ok().map(|found| found.ino), name }
    }

    pub fn is_covered(&self, path: &str) -> bool {
        let inner = self.0.borrow();
        let Some(rules) =
            rules(inner.system, CHECKS_DONT_MATTER, inner.reports_writes).events
        else {
            return false;
        };
        let is_local = |ino| !inner.fs.is_remote(ino);
        let is_watched = |ino| is_local(ino) && inner.is_watched(ino);
        let link = inner
            .resolve(without_directory_end(path).as_bytes(), LastLink::Keep)
            .ok()
            .filter(|found| inner.link_target(found.ino).is_some());
        let is_link_covered =
            link.is_none_or(|link| !rules.watches_link || is_watched(link.ino));
        let target = inner.resolve(path.as_bytes(), LastLink::Follow);
        let name = self.watched_places(path).name;
        let is_name_covered = name
            .as_ref()
            .is_some_and(|(dir, _)| !inner.fs.is_remote(*dir) && inner.is_watched(*dir));
        is_link_covered
            && match target {
                Ok(target) => {
                    !inner.fs.is_remote(target.dir)
                        && !inner.fs.is_remote(target.ino)
                        && inner.is_watched(target.ino)
                        && rules.reports_writes
                        && (is_name_covered
                            || rules.directory == DirectoryRule::WhileMissing)
                }
                Err(error) => {
                    // <llm-prose>
                    // Nothing watches a dangling symlink's target.
                    // </llm-prose>
                    let is_dangling = name.is_some_and(|(dir, name)| {
                        let entry = inner.fs.entry_in(dir, &name);
                        entry.is_ok_and(|entry| inner.link_target(entry.ino).is_some())
                    });
                    error.kind() == ErrnoKind::Gone && is_name_covered && !is_dangling
                }
            }
    }

    fn enter_call(&self) {
        let before = {
            let mut inner = self.0.borrow_mut();
            inner.calls += 1;
            inner.before_call.clone()
        };
        if let Some(before) = before {
            before();
        }
    }
}

impl fmt::Debug for FileWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileWorld").finish_non_exhaustive()
    }
}

fn without_directory_end(path: &str) -> &str {
    let mut path = path;
    while let Some(shorter) = path.strip_suffix('/').or(path.strip_suffix("/.")) {
        path = shorter;
    }
    path
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedPlaces {
    pub target: Option<Ino>,
    pub name: Option<(Ino, Name)>,
}

impl WatchedPlaces {
    pub fn are_touched(&self, effect: &Effect) -> bool {
        let is_name = |entry: &Dirent| {
            self.name.as_ref().is_some_and(|(dir, name)| {
                *dir == entry.dir && name.spelling_key() == entry.name.spelling_key()
            })
        };
        // <llm-prose>
        // When the target is a directory, entries inside it count as touching it.
        // </llm-prose>
        let is_here = |entry: &Dirent| {
            [entry.ino, entry.dir].map(Some).contains(&self.target) || is_name(entry)
        };
        match effect {
            Effect::Created(entry)
            | Effect::Linked(entry)
            | Effect::Removed { entry, .. }
            | Effect::Written(entry)
            | Effect::WrittenWhileOpen(entry)
            | Effect::AttributesChanged(entry) => is_here(entry),
            Effect::Renamed { from, to, replaced } => {
                let replaced = replaced.as_ref().map(|replaced| &replaced.entry);
                is_here(from) || is_here(to) || replaced.is_some_and(is_here)
            }
            Effect::Exchanged { a, b } => is_here(a) || is_here(b),
            Effect::WrittenWithoutName(ino) | Effect::ClosedAfterWrite(ino) => {
                Some(*ino) == self.target
            }
            // <llm-prose>
            // A watch doesn't have to report mount changes immediately.
            // </llm-prose>
            Effect::MountChanged(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => false,
        }
    }
}

struct Found {
    ino: Ino,
    dir: Ino,
}

impl Inner {
    fn may_watch(&self, ino: Ino) -> bool {
        self.fs.is_readable(ino) || self.link_target(ino).is_some()
    }

    // <llm-prose>
    /// Fired watches still count on illumos because the next look renews them.
    // </llm-prose>
    fn is_watched(&self, ino: Ino) -> bool {
        let is_renewed = self.system == System::Illumos;
        let file = self.fs.object(ino);
        let mut watches = self.kernel.watches.values();
        watches.any(|watch| {
            Some(watch.file) == file && !watch.is_silent && (watch.is_live || is_renewed)
        })
    }

    fn resolve(&self, path: &[u8], last: LastLink) -> Result<Found, Errno> {
        let split = |path: &[u8]| -> VecDeque<Vec<u8>> {
            path.split(|byte| *byte == b'/').map(<[u8]>::to_vec).collect()
        };
        let mut names = split(path);
        let mut above = vec![TOP];
        let mut links = 0;
        while let Some(name) = names.pop_front() {
            let dir = *above.last().expect("the top is never left");
            // <llm-prose>
            // Slashes produce empty names, which still require a directory just like `.`.
            // </llm-prose>
            self.fs.entries(dir)?;
            match &*name {
                b"" | b"." => continue,
                b".." => {
                    if above.len() > 1 {
                        above.pop();
                    }
                    continue;
                }
                _ => {}
            }
            if !self.fs.is_searchable(dir) {
                return Err(EACCES);
            }
            let name = Name::new(&name).map_err(|_| ENOENT)?;
            let ino = self.fs.entry_in(dir, &name)?.ino;
            if let Some(target) = self.link_target(ino)
                && (!names.is_empty() || last == LastLink::Follow)
            {
                links += 1;
                if links > MOST_LINKS {
                    return Err(ELOOP);
                }
                if target.starts_with('/') {
                    above.truncate(1);
                }
                for name in split(target.as_bytes()).into_iter().rev() {
                    names.push_front(name);
                }
                continue;
            }
            if names.is_empty() {
                return Ok(Found { ino, dir });
            }
            if self.fs.entries(ino).is_err() {
                return Err(ENOTDIR);
            }
            above.push(ino);
        }
        let ino = above.pop().expect("the top is never left");
        Ok(Found { ino, dir: ino })
    }

    fn link_target(&self, ino: Ino) -> Option<&'static str> {
        let is_link = match self.fs.inode(ino)?.body {
            Body::Symlink => true,
            Body::File | Body::Dir { .. } => false,
        };
        self.link_targets.get(&ino).copied().filter(|_| is_link)
    }

    fn post(&mut self, ino: Ino, note: Note) {
        if !self.fs.is_remote(ino) {
            self.kernel.post(self.system, ino, note);
        }
    }

    fn deliver(&mut self, effect: &Effect) {
        let names = |entry: &Dirent| (entry.dir, Note::Name(entry.name.clone()));
        let dropped = |entry: &Dirent, freed: bool| {
            (entry.ino, if freed { Note::Gone } else { Note::Other })
        };
        let notes = match effect {
            Effect::Created(entry) => vec![names(entry)],
            Effect::Linked(entry) => vec![names(entry), (entry.ino, Note::Other)],
            Effect::Removed { entry, freed } => {
                vec![dropped(entry, *freed), names(entry)]
            }
            Effect::Renamed { from, to, replaced } => {
                let replaced = replaced.iter().map(|r| dropped(&r.entry, r.freed));
                let moved = [names(from), names(to), (to.ino, Note::Other)];
                replaced.chain(moved).collect()
            }
            Effect::Exchanged { a, b } => {
                vec![names(a), names(b), (a.ino, Note::Other), (b.ino, Note::Other)]
            }
            Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
                if !self.reports_writes =>
            {
                Vec::new()
            }
            Effect::Written(entry) | Effect::WrittenWhileOpen(entry) => {
                vec![(entry.ino, Note::Written)]
            }
            Effect::WrittenWithoutName(ino) => vec![(*ino, Note::Written)],
            Effect::ClosedAfterWrite(ino) => vec![(*ino, Note::Closed)],
            Effect::AttributesChanged(entry) => {
                let name = entry.name.clone();
                vec![(entry.ino, Note::Other), (entry.dir, Note::Entry(name))]
            }
            Effect::MountChanged(_) => {
                let watched = self.kernel.watches.values().map(|watch| watch.file.ino);
                let gone = watched.filter(|ino| self.fs.inode(*ino).is_none());
                gone.map(|ino| (ino, Note::Gone)).collect()
            }
            Effect::ClosedAfterDelete(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => Vec::new(),
        };
        for (ino, note) in notes {
            self.post(ino, note);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Note {
    Written,
    Closed,
    Name(Name),
    Entry(Name),
    Other,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SimWatch(u32);

struct Kernel {
    port_capacity: usize,
    watches: BTreeMap<SimWatch, Watch>,
    next: u32,
    queue: VecDeque<FileEvent<SimWatch>>,
    has_lost: bool,
    dropped_events: usize,
    queue_limit: usize,
    watch_limit: usize,
}

struct Watch {
    file: Object,
    is_live: bool,
    // <llm-prose>
    /// The port was full, leaving the file unwatched without the system reporting it.
    // </llm-prose>
    is_silent: bool,
}

impl Default for Kernel {
    fn default() -> Self {
        Self {
            port_capacity: usize::MAX,
            watches: BTreeMap::new(),
            next: 0,
            queue: VecDeque::new(),
            has_lost: false,
            dropped_events: 0,
            queue_limit: usize::MAX,
            watch_limit: usize::MAX,
        }
    }
}

impl Kernel {
    fn add(&mut self, file: Object) -> Result<SimWatch, Errno> {
        if self.watches.len() >= self.watch_limit {
            return Err(ENOSPC);
        }
        let is_live = self.watches.len() < self.port_capacity;
        let watch = SimWatch(self.next);
        self.next += 1;
        self.watches.insert(watch, Watch { file, is_live, is_silent: !is_live });
        Ok(watch)
    }

    fn post(&mut self, system: System, ino: Ino, note: Note) {
        let is_linux = system == System::Linux;
        let event = match &note {
            Note::Written => FileEventKind::Written,
            Note::Closed if is_linux => FileEventKind::Other,
            Note::Name(name) if is_linux => FileEventKind::NameChanged(name.clone()),
            Note::Name(_) => FileEventKind::Written,
            Note::Entry(name) if is_linux => FileEventKind::EntryChanged(name.clone()),
            Note::Closed | Note::Entry(_) => return,
            Note::Other | Note::Gone => FileEventKind::Other,
        };
        let live = |(watch, state): (&SimWatch, &Watch)| {
            (state.file.ino == ino && state.is_live).then_some(*watch)
        };
        let watches: Vec<SimWatch> = self.watches.iter().filter_map(live).collect();
        for watch in watches {
            let event = FileEvent { watch, kind: event.clone() };
            // <llm-prose>
            // A kqueue keeps one note per registration, while inotify drops an event only
            // if it matches the previous one.
            // </llm-prose>
            let is_known = match system {
                System::MacOs => self.queue.contains(&event),
                System::Linux => self.queue.back() == Some(&event),
                System::Illumos | System::Windows => false,
            };
            if !is_known && self.queue.len() >= self.queue_limit {
                self.has_lost = true;
                self.dropped_events += 1;
            } else if !is_known {
                self.queue.push_back(event);
            }
            if system == System::Illumos {
                self.watches.get_mut(&watch).expect("it's watched").is_live = false;
            }
        }
        if note == Note::Gone {
            self.end(ino);
        }
    }

    // <llm-prose>
    /// Once a file is deleted, a new file can reuse its inode number. Because `post`
    /// matches only by inode number, old watches must stop receiving events.
    // </llm-prose>
    fn end(&mut self, ino: Ino) {
        for watch in self.watches.values_mut().filter(|watch| watch.file.ino == ino) {
            watch.is_live = false;
        }
    }
}

pub struct SimFileSys(pub FileWorld);

impl FileSys for SimFileSys {
    type Object = Object;

    fn now(&mut self) -> Timestamp {
        self.0.0.borrow().fs.now()
    }

    fn stat(&mut self, path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
        self.0.enter_call();
        let inner = self.0.0.borrow();
        let found = inner.resolve(path.as_bytes(), last)?;
        Ok(inner.fs.stat_inode(found.ino))
    }

    fn open(&mut self, path: &FilePath, last: LastLink) -> Result<Opened<Object>, Errno> {
        self.0.enter_call();
        let inner = self.0.0.borrow();
        let Found { ino, dir } = inner.resolve(path.as_bytes(), last)?;
        Ok(Opened {
            object: inner.fs.object(ino).expect("it was found"),
            stat: inner.fs.stat_inode(ino),
            has_events: !inner.fs.is_remote(ino)
                && !inner.fs.is_remote(dir)
                && inner.may_watch(ino),
        })
    }

    fn stat_in(&mut self, dir: &Object, name: &Name) -> Result<Stat, Errno> {
        self.0.enter_call();
        let inner = self.0.0.borrow();
        if !inner.fs.exists(*dir) {
            return Err(ENOENT);
        }
        if !inner.fs.is_searchable(dir.ino) {
            return Err(EACCES);
        }
        Ok(inner.fs.stat_inode(inner.fs.entry_in(dir.ino, name)?.ino))
    }
}

pub struct SimFileQueue(pub FileWorld);

impl FileQueue for SimFileQueue {
    type Object = Object;
    type Watch = SimWatch;

    fn rules(&self) -> Rules {
        let inner = self.0.0.borrow();
        rules(inner.system, inner.check_interval, inner.reports_writes)
    }

    fn register(
        &mut self,
        opened: Opened<Object>,
        current: Option<SimWatch>,
    ) -> Result<SimWatch, Errno> {
        let inner = &mut *self.0.0.borrow_mut();
        let file = opened.object;
        let kernel = &mut inner.kernel;
        let live = inner.fs.inode(file.ino).filter(|_| inner.fs.exists(file));
        let Some(inode) = live else {
            // <llm-prose>
            // The file was deleted after open. Watching it succeeds, and the watch
            // receives no events.
            // </llm-prose>
            let watch = kernel.add(file)?;
            kernel.watches.get_mut(&watch).expect("just added").is_live = false;
            return Ok(watch);
        };
        match inner.system {
            System::Linux => {
                let mut watches = kernel.watches.iter();
                match watches.find(|(_, watch)| watch.file == file && watch.is_live) {
                    Some((watch, _)) => Ok(*watch),
                    None => kernel.add(file),
                }
            }
            System::MacOs => {
                let current = current.filter(|watch| {
                    let watch = kernel.watches.get(watch);
                    watch.is_some_and(|watch| watch.file == file && watch.is_live)
                });
                current.map_or_else(|| kernel.add(file), Ok)
            }
            System::Illumos => {
                let watch = match current {
                    Some(watch) => {
                        kernel.queue.retain(|event| event.watch != watch);
                        let is_silent = kernel.watches[&watch].is_silent;
                        let renewed = Watch { file, is_live: !is_silent, is_silent };
                        kernel.watches.insert(watch, renewed);
                        watch
                    }
                    None => kernel.add(file)?,
                };
                if (inode.mtime, inode.ctime) != (opened.stat.mtime, opened.stat.ctime) {
                    let is_written = inode.mtime != opened.stat.mtime;
                    let kind = if is_written {
                        FileEventKind::Written
                    } else {
                        FileEventKind::Other
                    };
                    let event = FileEvent { watch, kind };
                    kernel.queue.push_back(event);
                    kernel.watches.get_mut(&watch).expect("just added").is_live = false;
                }
                Ok(watch)
            }
            System::Windows => Err(ENOSPC),
        }
    }

    fn capacity(&self) -> Option<usize> {
        let inner = self.0.0.borrow();
        let has_port = inner.system == System::Illumos;
        has_port.then_some(inner.kernel.port_capacity)
    }

    fn release(&mut self, watch: SimWatch) {
        let kernel = &mut self.0.0.borrow_mut().kernel;
        kernel.watches.remove(&watch).expect("each watch is released once");
        kernel.queue.retain(|event| event.watch != watch);
    }

    fn read(&mut self, events: &mut Vec<FileEvent<SimWatch>>) -> Result<(), EventsLost> {
        let kernel = &mut self.0.0.borrow_mut().kernel;
        events.extend(kernel.queue.drain(..));
        if mem::take(&mut kernel.has_lost) { Err(EventsLost) } else { Ok(()) }
    }
}

fn rules(system: System, check_interval: Duration, reports_writes: bool) -> Rules {
    let events = EventRules {
        directory: DirectoryRule::Always,
        watches_link: true,
        reports_writes,
        fires_once: false,
        read_rest: Duration::ZERO,
    };
    let events = match system {
        System::Linux => EventRules {
            watches_link: false,
            read_rest: Duration::from_millis(10),
            ..events
        },
        System::MacOs => EventRules { directory: DirectoryRule::WhileMissing, ..events },
        System::Illumos => EventRules { fires_once: true, ..events },
        System::Windows => return Rules { check_interval, events: None },
    };
    Rules { check_interval, events: Some(events) }
}
