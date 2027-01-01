// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Simulated clients that treat gander's answers as paths to look at on disk, as jj does
//! (see "Disk-reading clients" in `docs/design.md`).
//!
//! Once files stop changing, one more round must leave a `Client` matching the disk
//! exactly.
// </llm-prose>

use crate::{
    dirs::ListingRule,
    fs::{Body, ENOENT, ENOTDIR, Object, SimFs, Version},
    hidden::Hidden,
    path::SimPath,
    world::World,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    iter, mem,
};
use watchgoose_core::{
    errno::Errno,
    path::{Name, RelPath},
    stat::{FileKind, Ino, Permissions},
    store::{Delta, Doubts, Store, Tick},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duties {
    // <llm-prose>
    /// The first three duties under "Client requirements" in `docs/design.md`.
    // </llm-prose>
    Both,
    WithoutListing,
    // <llm-prose>
    /// None of those duties, matching jj 0.48. This client remembers only files, forgets
    /// only the exact reported paths, and reads below a directory when its `IGNORE_FILE`
    /// is reported.
    // </llm-prose>
    LikeJj,
}

impl Duties {
    pub(crate) fn find(self, fs: &SimFs, ino: Ino) -> Option<Found> {
        Some(Found::new(fs, ino)).filter(|found| self != Self::LikeJj || !found.is_dir())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Queries,
    // <llm-prose>
    /// A `watchgoose_directory_changes` subscription receives a message only when
    /// something changes. A change to the root alone still sends a message listing no
    /// files.
    // </llm-prose>
    Subscription,
}

impl Source {
    pub(crate) fn doubts(self) -> Doubts {
        match self {
            Self::Queries => Doubts::Include,
            Self::Subscription => Doubts::LeaveOut,
        }
    }
}

const IGNORE_FILE: &[u8] = b"b";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plan {
    #[default]
    Finish,
    KeepClock,
    Crash(u32),
    // <llm-prose>
    /// Pauses after this many system calls, then resumes when the next sync starts.
    // </llm-prose>
    Pause(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Leaf { object: Object, kind: FileKind, permissions: Permissions, version: Version },
    Dir { permissions: Permissions },
}

impl Found {
    pub(crate) fn new(fs: &SimFs, ino: Ino) -> Self {
        let inode = fs.inode(ino).expect("the inode was just looked up");
        let object = fs.object(ino).expect("the inode was just looked up");
        let permissions = inode.permissions;
        match inode.body {
            Body::Dir { .. } => Self::Dir { permissions },
            Body::File | Body::Symlink => Self::Leaf {
                object,
                kind: fs.stat_inode(ino).kind,
                permissions,
                version: inode.version,
            },
        }
    }

    pub(crate) fn is_dir(&self) -> bool {
        match self {
            Self::Dir { .. } => true,
            Self::Leaf { .. } => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Client {
    pub(crate) duties: Duties,
    pub(crate) source: Source,
    hidden: Option<Hidden>,
    saved: Saved,
    round: Option<Round>,
}

impl Client {
    pub(crate) fn new(duties: Duties, source: Source, hidden: Option<Hidden>) -> Self {
        Self { duties, source, hidden, saved: Saved::default(), round: None }
    }

    pub(crate) fn saved(&self) -> &Saved {
        &self.saved
    }

    pub(crate) fn states(&mut self) -> impl Iterator<Item = &mut Saved> {
        let running = self.round.as_mut().map(|round| &mut round.new);
        iter::once(&mut self.saved).chain(running)
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.round.is_some()
    }

    pub(crate) fn query(&mut self, store: &Store, plan: Plan, root_changes: usize) {
        if self.is_busy() {
            return;
        }
        if self.saved.root_changes != root_changes {
            self.saved = Saved { root_changes, ..Saved::default() };
        }
        let mut new = self.saved.clone();
        let doubts = self.source.doubts();
        if self.source == Source::Subscription
            && let Some(clock) = new.clock
            && let Some(mut deltas) = store.deltas_since(clock, doubts)
            && !store.root_is_news_since(clock)
            && deltas.all(|(path, _, _)| path.is_root())
        {
            return;
        }
        let deltas = new.clock.and_then(|clock| store.deltas_since(clock, doubts));
        let mut looks: BTreeMap<RelPath, Extent> = BTreeMap::new();
        match deltas {
            Some(deltas) => {
                if self.duties == Duties::Both {
                    looks.insert(RelPath::root(), Extent::Path);
                }
                for (path, delta, _) in deltas.filter(|(path, _, _)| !path.is_root()) {
                    match delta {
                        Delta::Present(_) => new.reported.insert(path.clone()),
                        Delta::Deleted { .. } => new.reported.remove(&path),
                    };
                    if self.duties == Duties::LikeJj
                        && let Some((dir, name)) = path.split_last()
                        && name.as_bytes() == IGNORE_FILE
                    {
                        looks.insert(dir, Extent::Tree);
                    }
                    looks.entry(path).or_insert(Extent::Path);
                }
                let failed = mem::take(&mut new.unresolved);
                looks.extend(failed.into_iter().map(|path| (path, Extent::Tree)));
            }
            None => {
                new.seen.clear();
                new.doubts.clear();
                new.unresolved.clear();
                new.reported = store.iter().map(|(path, _, _)| path).collect();
                looks.insert(RelPath::root(), Extent::Tree);
            }
        }
        let steps = looks.into_iter().rev();
        let steps = steps.map(|(path, extent)| Step::Look { path, dir: None, extent });
        let old_clock = new.clock.replace(store.now());
        self.round = Some(Round { new, old_clock, plan, steps: steps.collect() });
        self.save_if_done();
    }

    pub(crate) fn resume(&mut self) {
        if let Some(round) = &mut self.round
            && let Plan::Pause(_) = round.plan
        {
            round.plan = Plan::Finish;
        }
    }

    pub(crate) fn step(&mut self, world: &mut World) -> bool {
        let Some(round) = &mut self.round else { return false };
        if round.new.root_changes != world.root_changes {
            self.round = None;
            return false;
        }
        match &mut round.plan {
            Plan::Finish | Plan::KeepClock => {}
            Plan::Crash(0) => {
                self.round = None;
                return false;
            }
            Plan::Pause(0) => return false,
            Plan::Crash(calls) | Plan::Pause(calls) => *calls -= 1,
        }
        let step = round.steps.pop().expect("a round without steps is over");
        world.note(|| format!("  {:?}: {step:?}", self.duties));
        let looked_at = match &step {
            Step::Look { path, .. } => Some(path.clone()),
            Step::Open { .. } | Step::Read { .. } | Step::Verify { .. } => None,
        };
        round.run(step, world, self.duties, self.hidden.as_ref());
        let has_missed = looked_at.is_some_and(|path| {
            round.new.reported.contains(&path) && !round.new.seen.contains_key(&path)
        });
        world.missed_looks += usize::from(self.duties == Duties::Both && has_missed);
        self.save_if_done();
        true
    }

    fn save_if_done(&mut self) {
        let Some(round) = self.round.take_if(|round| round.steps.is_empty()) else {
            return;
        };
        let clock = match round.plan {
            Plan::Finish | Plan::Crash(_) | Plan::Pause(_) => round.new.clock,
            Plan::KeepClock => round.old_clock,
        };
        self.saved = Saved { clock, ..round.new };
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Saved {
    clock: Option<Tick>,
    // <llm-prose>
    /// The `World::root_changes` value this state belongs to. A client can keep its state
    /// only while the same directory remains at the root's path.
    // </llm-prose>
    root_changes: usize,
    pub(crate) seen: BTreeMap<RelPath, Found>,
    // <llm-prose>
    /// Paths whose state and subtrees are unknown because reading them failed.
    // </llm-prose>
    pub(crate) unresolved: BTreeSet<RelPath>,
    // <llm-prose>
    /// Bookkeeping for the checker, not client state: it tracks which deletions gander
    /// must report by name.
    // </llm-prose>
    pub(crate) reported: BTreeSet<RelPath>,
    // <llm-prose>
    /// Paths where a known limit excuses the client for being wrong. The client only
    /// removes entries, because looking at a path again requires getting it right.
    // </llm-prose>
    pub(crate) doubts: BTreeMap<RelPath, Doubt>,
}

impl Saved {
    fn forget_below(&mut self, dir: &RelPath) {
        let is_kept = |path: &RelPath| path == dir || !path.is_at_or_below(dir);
        self.seen.retain(|path, _| is_kept(path));
        self.doubts.retain(|path, _| is_kept(path));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Doubt {
    // <llm-prose>
    /// The last change had no event naming this path, so a client that doesn't list
    /// directories may still remember it after deletion.
    // </llm-prose>
    Unnamed,
    // <llm-prose>
    /// The disk matches the view again, so gander reports nothing even though the client
    /// saw something else there.
    // </llm-prose>
    LooksTheSame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extent {
    Path,
    Tree,
}

#[derive(Clone, Debug)]
enum Step {
    Look {
        path: RelPath,
        dir: Option<Object>,
        extent: Extent,
    },
    Open {
        path: RelPath,
        dir: Option<Object>,
        extent: Extent,
    },
    Read {
        path: RelPath,
        dir: Object,
        names: BTreeSet<Name>,
        extent: Extent,
    },
    // <llm-prose>
    /// If another directory replaced `dir` at `path`, the entries we read may never have
    /// been under `path`, so the walk starts over there.
    // </llm-prose>
    Verify {
        path: RelPath,
        dir: Object,
    },
}

#[derive(Clone, Debug)]
struct Round {
    new: Saved,
    old_clock: Option<Tick>,
    plan: Plan,
    steps: Vec<Step>,
}

impl Round {
    fn run(
        &mut self,
        step: Step,
        world: &World,
        duties: Duties,
        hidden: Option<&Hidden>,
    ) {
        let fs = &world.fs;
        let entries_of = |dir: Object| {
            let is_there = fs.exists(dir);
            if is_there { fs.entries(dir.ino).expect("it's a directory") } else { &[] }
        };
        // <llm-prose>
        // On a case-insensitive volume, `entry_in` for `readme` can find `README`.
        // </llm-prose>
        let find_in = |dir: Ino, name: &Name| {
            let entry = fs.entry_in(dir, name)?;
            if entry.name == *name { Ok(entry.ino) } else { Err(ENOENT) }
        };
        let find = |path: &RelPath, dir: Option<Object>| match (dir, path.split_last()) {
            (Some(dir), Some((_, name))) => {
                if entries_of(dir).is_empty() {
                    return Err(ENOENT);
                }
                find_in(dir.ino, &name)
            }
            (None, _) | (_, None) => {
                let mut names = path.names();
                names.try_fold(fs.resolve(&SimPath::root())?, |dir, name| {
                    find_in(dir, &name)
                })
            }
        };
        match step {
            Step::Look { path, dir, extent } => match find(&path, dir) {
                Ok(ino) => {
                    self.note_found(path, dir, extent, Found::new(fs, ino), duties)
                }
                Err(error) => self.note_failure(path, extent, error, duties),
            },
            Step::Open { path, dir, extent } => match find(&path, dir) {
                Ok(ino) if fs.entries(ino).is_err() => {
                    self.steps.push(Step::Look { path, dir, extent });
                }
                Ok(ino) if !fs.is_readable(ino) => {
                    self.new.unresolved.insert(path);
                }
                Ok(ino) => self.steps.push(Step::Read {
                    path,
                    dir: fs.object(ino).expect("the inode was just looked up"),
                    names: BTreeSet::new(),
                    extent,
                }),
                Err(error) => self.note_failure(path, extent, error, duties),
            },
            Step::Verify { path, dir } => {
                if find(&path, None).is_ok_and(|ino| fs.object(ino) == Some(dir)) {
                    return;
                }
                self.steps.push(Step::Look { path, dir: None, extent: Extent::Tree });
            }
            Step::Read { path, dir, mut names, extent } => {
                let batch = match world.listing {
                    ListingRule::Live => 1,
                    ListingRule::FrozenAtOpen => usize::MAX,
                };
                let is_new = |(name, _): &&(Name, Ino)| !names.contains(name);
                let new = entries_of(dir).iter().filter(is_new).take(batch);
                let new: Vec<Name> = new.map(|(name, _)| name.clone()).collect();
                if !new.is_empty() {
                    names.extend(new);
                    self.steps.push(Step::Read { path, dir, names, extent });
                    return;
                }
                self.keep_only(&path, &names);
                match extent {
                    Extent::Path => {}
                    Extent::Tree => {
                        self.steps.push(Step::Verify { path: path.clone(), dir });
                        let paths = names.iter().rev().map(|name| path.join(name));
                        let visible = paths.filter(|path| {
                            hidden.is_none_or(|hidden| hidden.is_reported(path))
                        });
                        self.steps.extend(visible.map(|path| Step::Look {
                            path,
                            dir: Some(dir),
                            extent,
                        }));
                    }
                }
            }
        }
    }

    fn note_found(
        &mut self,
        path: RelPath,
        dir: Option<Object>,
        extent: Extent,
        found: Found,
        duties: Duties,
    ) {
        self.new.doubts.remove(&path);
        let lists = match (extent, duties) {
            (Extent::Tree, _) | (Extent::Path, Duties::Both) => true,
            (Extent::Path, Duties::WithoutListing | Duties::LikeJj) => false,
        };
        match found {
            Found::Dir { .. } => {
                if duties == Duties::LikeJj {
                    self.new.seen.remove(&path);
                } else {
                    self.new.seen.insert(path.clone(), found);
                }
                if lists {
                    self.steps.push(Step::Open { path, dir, extent });
                }
            }
            Found::Leaf { .. } => {
                if forgets_below(extent, duties) {
                    self.new.forget_below(&path);
                }
                self.new.seen.insert(path, found);
            }
        }
    }

    fn note_failure(
        &mut self,
        path: RelPath,
        extent: Extent,
        error: Errno,
        duties: Duties,
    ) {
        match error {
            ENOENT | ENOTDIR => {
                if forgets_below(extent, duties) {
                    self.new.forget_below(&path);
                }
                self.new.seen.remove(&path);
                self.new.doubts.remove(&path);
            }
            _ => {
                self.new.unresolved.insert(path);
            }
        }
    }

    fn keep_only(&mut self, dir: &RelPath, names: &BTreeSet<Name>) {
        let is_kept = |path: &RelPath| {
            let below = path.strip_prefix(dir).filter(|below| !below.is_root());
            let name = below.and_then(|below| below.names().next());
            name.is_none_or(|name| names.contains(&name))
        };
        self.new.seen.retain(|path, _| is_kept(path));
        self.new.doubts.retain(|path, _| is_kept(path));
    }
}

fn forgets_below(extent: Extent, duties: Duties) -> bool {
    match (extent, duties) {
        (Extent::Tree, _) | (Extent::Path, Duties::Both | Duties::WithoutListing) => true,
        (Extent::Path, Duties::LikeJj) => false,
    }
}
