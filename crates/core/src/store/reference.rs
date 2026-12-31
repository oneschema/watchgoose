// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A simpler reference implementation of `Store` for testing, using ordinary maps keyed
//! by full path.
// </llm-prose>

use super::{Evidence, History, Tick};
use crate::{
    errno::Errno,
    path::{Name, RelPath},
    stat::Stat,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Leaf { stat: Stat, is_racy: bool },
    Dir { stat: Stat, is_racy: bool, listing: Listing },
    StatFailed(Errno),
}

impl Node {
    pub fn stat(&self) -> Option<&Stat> {
        match self {
            Self::Leaf { stat, .. } | Self::Dir { stat, .. } => Some(stat),
            Self::StatFailed(_) => None,
        }
    }

    pub fn error(&self) -> Option<Errno> {
        match self {
            Self::Leaf { .. } => None,
            Self::Dir { listing, .. } => listing.error(),
            Self::StatFailed(error) => Some(*error),
        }
    }

    fn looks_like(&self, other: &Node) -> bool {
        match (self, other) {
            (Self::Leaf { stat: a, .. }, Self::Leaf { stat: b, .. }) => a == b,
            (
                Self::Dir { stat: a, listing: x, .. },
                Self::Dir { stat: b, listing: y, .. },
            ) => a == b && x.error() == y.error(),
            (Self::StatFailed(a), Self::StatFailed(b)) => a == b,
            (Self::Leaf { .. } | Self::Dir { .. } | Self::StatFailed(_), _) => false,
        }
    }

    fn has_other_kind_than(&self, other: &Node) -> bool {
        match (self.stat(), other.stat()) {
            (Some(stat), Some(other)) => stat.kind != other.kind,
            (None, _) | (_, None) => false,
        }
    }

    fn is_racy(&self) -> bool {
        match self {
            Self::Leaf { is_racy, .. } | Self::Dir { is_racy, .. } => *is_racy,
            Self::StatFailed(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Read(BTreeSet<Name>),
    Failed(Errno),
}

impl Listing {
    pub fn error(&self) -> Option<Errno> {
        match self {
            Self::Read(_) => None,
            Self::Failed(errno) => Some(*errno),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct View {
    entries: BTreeMap<RelPath, Entry>,
    by_tick: BTreeSet<(Tick, RelPath)>,
    tombstones: BTreeSet<(Tick, RelPath)>,
    now: Tick,
    pruned_through: Tick,
    pruned_below: BTreeSet<RelPath>,
    log: BTreeMap<RelPath, BTreeMap<Tick, Reason>>,
    last_news: Tick,
}

impl View {
    pub fn now(&self) -> Tick {
        self.now
    }

    pub fn last_change(&self) -> Tick {
        self.by_tick.last().map_or(Tick(0), |(tick, _)| *tick)
    }

    pub fn advance(&mut self) {
        self.now = Tick(self.now.0 + 1);
    }

    pub fn last_news(&self) -> Tick {
        self.last_news
    }

    pub fn announce_doubts(&mut self) {
        let doubted: Vec<RelPath> =
            self.log.keys().filter(|path| self.has_doubt(path)).cloned().collect();
        for path in doubted {
            let entry = &self.entries[&path];
            let history = History { changed: self.now, ..entry.history };
            self.replace(&path, Entry { history, ..entry.clone() });
        }
    }

    fn has_doubt(&self, path: &RelPath) -> bool {
        let last = self.log[path].values().next_back();
        *last.expect("the path has a change") == Reason::Doubt
    }

    pub fn is_news_since(&self, path: &RelPath, tick: Tick) -> bool {
        let mut changes = self.log[path].range(Tick(tick.0 + 1)..);
        changes.any(|(_, reason)| *reason == Reason::Change)
    }

    pub fn get(&self, path: &RelPath) -> Option<&Node> {
        match &self.entries.get(path)?.slot {
            Slot::Present(node) => Some(node),
            Slot::Deleted { .. } => None,
        }
    }

    pub fn children(&self, dir: &RelPath) -> Option<&BTreeSet<Name>> {
        match self.get(dir)? {
            Node::Dir { listing: Listing::Read(names), .. } => Some(names),
            Node::Dir { listing: Listing::Failed(_), .. }
            | Node::Leaf { .. }
            | Node::StatFailed(_) => None,
        }
    }

    // <llm-prose>
    /// Leaves the directory empty, so the caller must `put` its new state next.
    // </llm-prose>
    pub fn take_children(&mut self, dir: &RelPath) -> Option<BTreeSet<Name>> {
        match &mut self.entries.get_mut(dir)?.slot {
            Slot::Present(Node::Dir { listing: Listing::Read(names), .. }) => {
                Some(mem::take(names))
            }
            Slot::Present(
                Node::Dir { listing: Listing::Failed(_), .. }
                | Node::Leaf { .. }
                | Node::StatFailed(_),
            )
            | Slot::Deleted { .. } => None,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&RelPath, &Node, History)> {
        self.entries.iter().filter_map(|(path, entry)| match &entry.slot {
            Slot::Present(node) => Some((path, node, entry.history)),
            Slot::Deleted { .. } => None,
        })
    }

    // <llm-prose>
    /// Records `path`'s state at the current tick. Callers must add a new path's name to
    /// its parent's listing.
    // </llm-prose>
    pub fn put(
        &mut self,
        path: &RelPath,
        node: Node,
        evidence: Evidence,
    ) -> Option<Stat> {
        let mut created = self.now;
        let mut old_stat = None;
        let mut was_unreadable = false;
        let mut reason = Reason::Change;
        if let Some(Entry { history, slot: Slot::Present(old) }) =
            self.entries.get_mut(path)
        {
            old_stat = old.stat().copied();
            was_unreadable = old.error().is_some();
            let is_unchanged = match evidence {
                Evidence::Event | Evidence::Names => false,
                Evidence::Look => old.looks_like(&node) && !old.is_racy(),
            };
            if is_unchanged {
                *old = node;
                return old_stat;
            }
            if evidence == Evidence::Look && old.looks_like(&node) {
                reason = Reason::Doubt;
            }
            if !old.has_other_kind_than(&node) {
                created = history.created;
            }
        }
        let is_readable = node.error().is_none();
        let history = History { created, changed: self.now };
        self.replace_with(path, Entry { history, slot: Slot::Present(node) }, reason);
        if was_unreadable && is_readable {
            self.note_readable(path);
            self.report_deleted_again(path);
        }
        old_stat
    }

    // <llm-prose>
    /// Turns everything at or below `path` into tombstones and returns the removed paths.
    ///
    /// This leaves `path`'s name in its parent's listing (see `unlist`).
    // </llm-prose>
    pub fn remove_subtree(&mut self, path: &RelPath) -> Vec<(RelPath, Option<Stat>)> {
        let doomed: Vec<(RelPath, Option<Stat>)> = self
            .entries
            .range(path.clone()..)
            .take_while(|(candidate, _)| candidate.is_at_or_below(path))
            .filter_map(|(candidate, entry)| match &entry.slot {
                Slot::Present(node) => Some((candidate.clone(), node.stat().copied())),
                Slot::Deleted { .. } => None,
            })
            .collect();
        let is_unreadable =
            |path: &RelPath| self.get(path).is_some_and(|node| node.error().is_some());
        let unreadable: Vec<RelPath> = doomed
            .iter()
            .map(|(path, _)| path)
            .filter(|p| is_unreadable(p))
            .cloned()
            .collect();
        for (path, last_known) in &doomed {
            let created = self.entries[path].history.created;
            let history = History { created, changed: self.now };
            let slot = Slot::Deleted { last_known: *last_known, deleted_at: self.now };
            self.replace(path, Entry { history, slot });
        }
        for path in &unreadable {
            self.note_readable(path);
            self.report_deleted_again(path);
        }
        doomed
    }

    fn note_readable(&mut self, path: &RelPath) {
        if self.pruned_below.remove(path) {
            self.pruned_through = self.now;
        }
    }

    fn report_deleted_again(&mut self, ancestor: &RelPath) {
        let deleted: Vec<(RelPath, Entry)> = self
            .entries
            .range(ancestor.clone()..)
            .take_while(|(path, _)| path.is_at_or_below(ancestor))
            .filter_map(|(path, entry)| match entry.slot {
                Slot::Deleted { .. } if path != ancestor => {
                    Some((path.clone(), entry.clone()))
                }
                Slot::Deleted { .. } | Slot::Present(_) => None,
            })
            .collect();
        for (path, entry) in deleted {
            let history = History { changed: self.now, ..entry.history };
            self.replace(&path, Entry { history, ..entry });
        }
    }

    pub fn note_transient(&mut self, path: &RelPath) {
        let last_known = match self.entries.get(path).map(|entry| &entry.slot) {
            Some(Slot::Deleted { deleted_at, .. }) if *deleted_at == self.now => return,
            Some(Slot::Deleted { last_known, .. }) => *last_known,
            Some(Slot::Present(_)) => panic!("{path:?} is gone"),
            None => None,
        };
        let history = History { created: self.now, changed: self.now };
        let slot = Slot::Deleted { last_known, deleted_at: self.now };
        self.replace(path, Entry { history, slot });
    }

    pub fn note_transients_below(&mut self, top: &RelPath) {
        let deleted: Vec<RelPath> = self
            .tombstones
            .iter()
            .map(|(_, path)| path)
            .filter(|path| path.is_at_or_below(top))
            .cloned()
            .collect();
        for path in deleted {
            self.note_transient(&path);
        }
    }

    pub fn unlist(&mut self, dir: &RelPath, name: &Name) {
        let Some(entry) = self.entries.get_mut(dir) else { return };
        match &mut entry.slot {
            Slot::Present(Node::Dir { listing: Listing::Read(names), .. }) => {
                names.remove(name);
            }
            Slot::Present(
                Node::Dir { listing: Listing::Failed(_), .. }
                | Node::Leaf { .. }
                | Node::StatFailed(_),
            )
            | Slot::Deleted { .. } => {}
        }
    }

    pub fn since(
        &self,
        tick: Tick,
    ) -> Option<impl Iterator<Item = (&RelPath, Delta<'_>, History)>> {
        if tick < self.pruned_through || tick > self.now {
            return None;
        }
        let is_listed = move |(changed, path): &&(Tick, RelPath)| {
            *changed > tick || self.has_doubt(path)
        };
        Some(self.by_tick.iter().filter(is_listed).map(|(_, path)| {
            let entry = &self.entries[path];
            (path, entry.slot.delta(), entry.history)
        }))
    }

    // <llm-prose>
    /// Prunes the given tombstones, which must be the oldest ones.
    ///
    /// Callers pass them explicitly because `Store` can prune tombstones with the same
    /// tick in any order.
    // </llm-prose>
    pub fn prune_tombstones(&mut self, oldest: BTreeSet<(Tick, RelPath)>) {
        for (tick, path) in oldest {
            let first = self.tombstones.first().expect("there is a tombstone");
            assert_eq!(first.0, tick, "the oldest tombstones go first");
            assert!(
                self.tombstones.remove(&(tick, path.clone())),
                "{path:?} was deleted"
            );
            self.pruned_through = self.pruned_through.max(tick);
            let closest = path.ancestors().find(|ancestor| self.get(ancestor).is_some());
            if let Some(closest) = closest
                && self.get(&closest).is_some_and(|node| node.error().is_some())
            {
                self.pruned_below.insert(closest);
            }
            self.entries.remove(&path);
            self.by_tick.remove(&(tick, path));
        }
    }

    pub fn pruned_through(&self) -> Tick {
        self.pruned_through
    }

    pub fn pruned_below(&self) -> &BTreeSet<RelPath> {
        &self.pruned_below
    }

    pub fn entries(&self) -> impl Iterator<Item = (&RelPath, Delta<'_>, History)> {
        self.entries.iter().map(|(path, entry)| (path, entry.slot.delta(), entry.history))
    }

    pub fn live_len(&self) -> usize {
        self.entries.len() - self.tombstones.len()
    }

    fn replace(&mut self, path: &RelPath, entry: Entry) {
        self.replace_with(path, entry, Reason::Change);
    }

    fn replace_with(&mut self, path: &RelPath, entry: Entry, reason: Reason) {
        let changed = entry.history.changed;
        if reason == Reason::Change {
            self.last_news = changed;
        }
        let logged = self.log.entry(path.clone()).or_default();
        let logged = logged.entry(changed).or_insert(reason);
        *logged = reason.max(*logged);
        let deleted = match entry.slot {
            Slot::Present(_) => false,
            Slot::Deleted { .. } => true,
        };
        if let Some(old) = self.entries.insert(path.clone(), entry) {
            let key = (old.history.changed, path.clone());
            self.by_tick.remove(&key);
            self.tombstones.remove(&key);
        }
        self.by_tick.insert((changed, path.clone()));
        if deleted {
            self.tombstones.insert((changed, path.clone()));
        }
    }
}

// <llm-prose>
/// `Change` must sort after `Doubt` so it wins when both happen in one tick.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reason {
    Doubt,
    Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delta<'a> {
    Present(&'a Node),
    Deleted { last_known: Option<&'a Stat> },
}

#[derive(Clone, Debug)]
struct Entry {
    history: History,
    slot: Slot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    Present(Node),
    Deleted { last_known: Option<Stat>, deleted_at: Tick },
}

impl Slot {
    fn delta(&self) -> Delta<'_> {
        match self {
            Self::Present(node) => Delta::Present(node),
            Self::Deleted { last_known, .. } => {
                Delta::Deleted { last_known: last_known.as_ref() }
            }
        }
    }
}
