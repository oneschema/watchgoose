// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Store` holds the in-memory state of a root and tracks what changed between syncs.
//!
//! - Each sync records its changes under a new _tick_.
//! - Deleting a path leaves a _tombstone_ so callers can learn that it's gone. A
//!   transient path that appeared and disappeared between syncs gets one too, because a
//!   caller could have seen it in between.
//! - Names recorded by `Store::list` are _listed_, and a new name has no state until
//!   `Store::put` sets it.
//! - Paths hidden by `HiddenPaths` are left out of caller-facing methods such as
//!   `Store::since` (apart from `Store::unreadable_paths`), while sync methods such as
//!   `Store::get` still include them.
// </llm-prose>

mod check;
mod hidden;
mod index;
mod metadata;
mod names;
mod node_map;
mod nodes;
mod records;
#[cfg(test)]
mod reference;
#[cfg(test)]
mod tests;
mod times;

pub use hidden::{HiddenPaths, HiddenPathsId, Visibility};
pub use nodes::NodeId;
pub use records::{Past, Record, Records, Which};
pub use times::{Stamp, UnixTime};

use crate::{
    clock::Setback,
    errno::Errno,
    path::{Name, PathBuilder, RelPath},
    stat::{DeviceId, FileId, Stat, Timestamp},
};
use index::{IndexRange, NodeIndex};
use metadata::Metadata;
use node_map::NodeMap;
use nodes::{Key, LastKnown, Node, Nodes, Present, SLOTS_PER_BLOCK, Section, Status};
use std::{collections::BTreeSet, iter, sync::Arc, vec};
use times::Times;

// <llm-prose>
/// Version from `Store::dirs_version`. Equal values from one store mean the same set of
/// directory IDs.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirsVersion(u64);

// <llm-prose>
/// Holds the state of every path under one root and when each path last changed.
///
/// Cloning takes a cheap _snapshot_ unaffected by later changes to either store. Keeping
/// a snapshot around can retain as much memory as the store used when it was cloned.
///
/// Paths below an unreadable directory are reported as deleted even though they may still
/// exist. If a later sync finds that a path is really gone, the deletion is reported
/// again.
///
/// Panics if the store would need 2^32 nodes (one for each path it keeps).
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Store {
    hidden: Option<HiddenPaths>,
    nodes: Nodes,
    // <llm-prose>
    /// Keys live in `nodes`, so remove a node here before changing its key (see
    /// `set_status`).
    // </llm-prose>
    by_name: NodeIndex,
    metadata: Metadata,
    unreadable: NodeMap<Unreadable>,
    // <llm-prose>
    /// Holds the latest change tick for each group of node IDs, excluding hidden nodes.
    // </llm-prose>
    newest: Arc<Vec<Tick>>,
    // <llm-prose>
    /// Tombstone nodes are sorted by `history.changed` in `nodes`, so remove a node
    /// before changing that tick.
    // </llm-prose>
    tombstones: NodeIndex,
    // <llm-prose>
    /// Saves a tombstone's original deletion tick when `report_deleted_again` gives it a
    /// newer `history.changed`.
    // </llm-prose>
    deleted_at: NodeMap<Tick>,
    earlier: NodeMap<Earlier>,
    times: Times,
    present_len: usize,
    dirs_len: usize,
    dirs_version: DirsVersion,
    now: Tick,
    last_change: Tick,
    // <llm-prose>
    /// Maps each node with a _doubt_ (recorded as changed only because its old state was
    /// racy) to the tick of its latest real change.
    ///
    /// Queries include doubted nodes like any changed path, while waits don't hear about
    /// them until the next background check. Otherwise, a trigger whose command runs a
    /// query would keep triggering itself.
    // </llm-prose>
    doubts: NodeMap<Tick>,
    last_news: Tick,
    forgotten_through: Tick,
    forgotten_at: Tick,
}

impl Store {
    pub fn new() -> Self {
        Self::with_hidden(None)
    }

    pub fn with_hidden(hidden: Option<HiddenPaths>) -> Self {
        let root = hidden
            .as_ref()
            .map_or(Visibility::Reported, |hidden| hidden.visibility(&RelPath::root()));
        Self {
            hidden,
            nodes: Nodes::new(root),
            by_name: NodeIndex::default(),
            metadata: Metadata::default(),
            unreadable: NodeMap::default(),
            newest: Arc::default(),
            tombstones: NodeIndex::default(),
            deleted_at: NodeMap::default(),
            earlier: NodeMap::default(),
            times: Times::new(),
            present_len: 0,
            dirs_len: 0,
            dirs_version: DirsVersion(0),
            now: Tick(0),
            last_change: Tick(0),
            doubts: NodeMap::default(),
            last_news: Tick(0),
            forgotten_through: Tick(0),
            forgotten_at: Tick(0),
        }
    }

    // <llm-prose>
    /// Returns true if [`HiddenPaths`] hides `path` itself or with an ancestor directory,
    /// even if `path` doesn't exist.
    // </llm-prose>
    pub fn is_hidden(&self, path: &RelPath) -> bool {
        let Some(hidden) = &self.hidden else { return false };
        let paths: Vec<RelPath> =
            iter::successors(Some(path.clone()), RelPath::parent).collect();
        let of_child = |dir: Visibility, path| dir.of_child(Some(hidden), || path);
        paths.into_iter().rev().fold(Visibility::Reported, of_child).is_hidden()
    }

    // <llm-prose>
    /// Returns true if the root is hidden, using the visibility cached at creation rather
    /// than calling [`HiddenPaths`] again.
    // </llm-prose>
    pub fn is_root_hidden(&self) -> bool {
        self.nodes.get(NodeId::ROOT).visibility.is_hidden()
    }

    // <llm-prose>
    /// Returns true before any sync has recorded the root's state.
    // </llm-prose>
    pub fn is_empty(&self) -> bool {
        self.state(NodeId::ROOT).is_none()
    }

    pub fn now(&self) -> Tick {
        self.now
    }

    // <llm-prose>
    /// Returns the tick of the latest change callers can see.
    ///
    /// This advances on changes to non-hidden paths, `unreadable_paths`, or the root
    /// (even if hidden), and on `note_news` or `forget_history`.
    // </llm-prose>
    pub fn last_change(&self) -> Tick {
        self.last_change
    }

    // <llm-prose>
    /// Returns the tick of the latest change waiting callers hear about. Unlike
    /// `last_change`, it excludes doubts until a check announces them.
    // </llm-prose>
    pub fn last_news(&self) -> Tick {
        self.last_news
    }

    // <llm-prose>
    /// Returns true if any path has a _doubt_ (see `Doubts`) that no check has announced
    /// yet.
    // </llm-prose>
    pub fn has_doubts(&self) -> bool {
        self.doubts.iter().next().is_some()
    }

    // <llm-prose>
    /// Advances `last_change` and `last_news` to the current tick.
    ///
    /// Call this before exposing the tick when a sync has news that no path change
    /// reflects, such as lost events.
    // </llm-prose>
    pub fn note_news(&mut self) {
        self.last_change = self.now();
        self.last_news = self.now();
    }

    pub(crate) fn doubted_nodes(&self) -> Vec<NodeId> {
        self.doubts.iter().map(|(id, _)| id).collect()
    }

    pub(crate) fn announce_doubt(&mut self, id: NodeId) {
        self.note_earlier(id, true);
        self.record_change(id);
    }

    // <llm-prose>
    /// Returns true if the root's metadata or names may have changed after `tick`, even
    /// when hidden.
    // </llm-prose>
    pub fn root_changed_since(&self, tick: Tick) -> bool {
        self.nodes.get(NodeId::ROOT).history.changed > tick
            || self.doubts.get(NodeId::ROOT).is_some()
    }

    // <llm-prose>
    /// Behaves like `Record::is_news_since` for the root, including when the root is
    /// hidden.
    // </llm-prose>
    pub fn root_is_news_since(&self, tick: Tick) -> bool {
        self.is_news_since(NodeId::ROOT, tick)
    }

    pub fn advance(&mut self) {
        self.now = Tick(self.now.0 + 1);
    }

    // <llm-prose>
    /// Records a time by which the current tick's changes were found, for clients that
    /// ask what changed since a time.
    ///
    /// Call this after the last change of a sync, because `time` must not be earlier than
    /// when any of this tick's changes was found, or a time-based query can miss it. For
    /// a sync with no changes (`last_change != self.now()`), this does nothing.
    // </llm-prose>
    pub(crate) fn record_time(&mut self, time: UnixTime) {
        if self.last_change != self.now() {
            return;
        }
        self.times.record(self.now(), time);
        if self.times.needs_compacting() {
            let nodes = self.nodes.iter().filter(|(_, node)| node.is_reportable());
            let ticks =
                nodes.flat_map(|(_, node)| [node.history.created, node.history.changed]);
            // <llm-prose>
            // `is_reportable` skips a hidden root, yet `root_changed_since` still needs
            // its tick.
            // </llm-prose>
            let of_root = self.nodes.get(NodeId::ROOT).history.changed;
            self.times.compact(ticks.chain([self.forgotten_through, of_root]));
        }
    }

    // <llm-prose>
    /// Returns the number of existing non-hidden paths, including the root.
    // </llm-prose>
    pub fn live_len(&self) -> usize {
        self.present_len
    }

    // <llm-prose>
    /// Returns a version that changes whenever a readable directory is added, removed, or
    /// gets a new file ID (matching `dir_nodes`).
    // </llm-prose>
    pub fn dirs_version(&self) -> DirsVersion {
        self.dirs_version
    }

    // <llm-prose>
    /// Returns the number of existing non-hidden directories, including the root.
    // </llm-prose>
    pub fn live_dirs_len(&self) -> usize {
        self.dirs_len
    }

    // <llm-prose>
    /// Returns `path`'s node if it is listed. The root is always listed.
    // </llm-prose>
    pub fn listed(&self, path: &RelPath) -> Option<NodeId> {
        path.components().try_fold(NodeId::ROOT, |parent, name| {
            self.find(Key { parent, section: Section::Listed, name })
        })
    }

    pub(crate) fn listed_in(&self, dir: NodeId, name: &Name) -> Option<NodeId> {
        self.find(Key { parent: dir, section: Section::Listed, name: name.as_bytes() })
    }

    pub(crate) fn path_of(&self, id: NodeId) -> RelPath {
        self.path(id).to_path()
    }

    pub fn get(&self, path: &RelPath) -> Option<State> {
        self.state(self.listed(path)?)
    }

    // <llm-prose>
    /// Returns true if an ancestor directory of `path` is unreadable. Paths under an
    /// unreadable directory are stored as deleted even though they may still exist.
    // </llm-prose>
    pub fn is_unreachable(&self, path: &RelPath) -> bool {
        path.ancestors()
            .find_map(|ancestor| self.get(&ancestor))
            .is_some_and(|closest| closest.error().is_some())
    }

    // <llm-prose>
    /// Returns the path's state, or `None` if it doesn't exist or is listed without a
    /// `put` yet.
    // </llm-prose>
    pub fn state(&self, id: NodeId) -> Option<State> {
        let node = self.nodes.get(id);
        let stat = || self.metadata.unpack(id, &node.stat);
        Some(match node.status.present()? {
            Present::Leaf { is_racy } => State::Leaf { stat: stat(), is_racy },
            Present::Dir { is_racy } => State::Dir { stat: stat(), is_racy },
            Present::UnreadableDir { is_racy } => {
                State::UnreadableDir { stat: stat(), is_racy, error: self.error(id) }
            }
            Present::StatFailed => State::StatFailed(self.error(id)),
        })
    }

    // <llm-prose>
    /// Returns the names in `dir` in order, or `None` if `dir` isn't a readable
    /// directory.
    // </llm-prose>
    pub fn names(&self, dir: &RelPath) -> Option<impl Iterator<Item = Name>> {
        let dir = self.listed(dir)?;
        let is_readable = self.nodes.get(dir).status.is_readable_dir();
        is_readable.then(|| self.names_in(dir))
    }

    pub(crate) fn names_in(&self, dir: NodeId) -> impl Iterator<Item = Name> {
        let listed = self.children_in(dir, Section::Listed);
        listed.map(|child| Name::from_valid(self.nodes.name(child)))
    }

    // <llm-prose>
    /// Returns the listed child nodes of `id`, or an empty list if `id` isn't a readable
    /// directory.
    // </llm-prose>
    pub fn children(&self, id: NodeId) -> Vec<NodeId> {
        if !self.nodes.get(id).status.is_readable_dir() {
            return Vec::new();
        }
        self.children_in(id, Section::Listed).collect()
    }

    // <llm-prose>
    /// Iterates over every existing non-hidden path in path order.
    // </llm-prose>
    pub fn iter(&self) -> impl Iterator<Item = (RelPath, State, History)> {
        let walk = Walk::new(self, Some(NodeId::ROOT), Which::Existing);
        walk.filter_map(|(id, path)| {
            let node = self.nodes.get(id);
            let state = self.state(id).filter(|_| !node.visibility.is_hidden())?;
            Some((path, state, node.history))
        })
    }

    // <llm-prose>
    /// Iterates over every readable directory, including hidden ones, in arbitrary order.
    /// This scans every node.
    // </llm-prose>
    pub fn dirs(&self) -> impl Iterator<Item = (RelPath, State)> {
        let dirs = self.nodes.iter().filter(|(_, node)| node.status.is_readable_dir());
        dirs.filter_map(|(id, _)| Some((self.path_of(id), self.state(id)?)))
    }

    // <llm-prose>
    /// Yields each readable directory's file ID and node. A returned `NodeId` is only
    /// valid for `path_of` while `dirs_version` stays the same.
    // </llm-prose>
    pub(crate) fn dir_nodes(&self) -> impl Iterator<Item = (FileId, NodeId)> {
        let dirs = self.nodes.iter().filter(|(_, node)| node.status.is_readable_dir());
        dirs.map(|(id, node)| (self.metadata.file_id(id, &node.stat), id))
    }

    // <llm-prose>
    /// Returns every unreadable path and its error in path order, leaving out
    /// `HiddenWithContents` paths.
    ///
    /// Nothing is known about paths below these.
    // </llm-prose>
    pub fn unreadable_paths(&self) -> Vec<(RelPath, Errno)> {
        let mut paths: Vec<(RelPath, Errno)> = self
            .unreadable
            .iter()
            .filter(|(id, _)| self.nodes.get(*id).visibility.reports_failures())
            .map(|(id, unreadable)| (self.path_of(id), unreadable.error))
            .collect();
        paths.sort_unstable();
        paths
    }

    // <llm-prose>
    /// This scans every node, so ask for all the IDs in one call.
    // </llm-prose>
    pub(crate) fn leaves_with_ids<F: Fn(FileId) -> bool>(
        &self,
        is_wanted: F,
    ) -> impl Iterator<Item = (FileId, RelPath)> {
        self.nodes.iter().filter_map(move |(id, node)| match node.status.present()? {
            Present::Leaf { .. } => {
                let file = self.metadata.file_id(id, &node.stat);
                is_wanted(file).then(|| (file, self.path_of(id)))
            }
            Present::Dir { .. } | Present::UnreadableDir { .. } | Present::StatFailed => {
                None
            }
        })
    }

    // <llm-prose>
    /// Returns paths changed after `tick` in arbitrary order, with their current state or
    /// marked deleted.
    ///
    /// Returns `None` if `tick` is in the future or a later deletion may have been
    /// pruned. When that happens, the caller can't get a delta and needs a complete
    /// listing instead.
    // </llm-prose>
    pub fn since(
        &self,
        tick: Tick,
    ) -> Option<impl Iterator<Item = (RelPath, Delta, History)>> {
        self.deltas_since(tick, Doubts::Include)
    }

    // <llm-prose>
    /// Returns false if `tick` is in the future, or if a deletion after it may have been
    /// pruned.
    // </llm-prose>
    pub fn knows_changes_since(&self, tick: Tick) -> bool {
        self.forgotten_through <= tick && tick <= self.now()
    }

    pub fn deltas_since(
        &self,
        tick: Tick,
        doubts: Doubts,
    ) -> Option<impl Iterator<Item = (RelPath, Delta, History)>> {
        if !self.knows_changes_since(tick) {
            return None;
        }
        let records = self.unsorted_records_since(tick, doubts);
        Some(records.map(|record| (record.path(), record.latest(), record.history())))
    }

    fn changed_nodes(
        &self,
        tick: Tick,
        doubts: Doubts,
    ) -> impl Iterator<Item = (NodeId, &Node)> {
        // <llm-prose>
        // Most queries see no changes since `tick`, so we skip scanning `newest`.
        // </llm-prose>
        let groups = if tick < self.last_change { &self.newest[..] } else { &[] };
        let groups = groups.iter().enumerate().filter(move |(_, newest)| **newest > tick);
        let nodes = groups.flat_map(|(group, _)| {
            let first = group * BLOCKS_PER_GROUP;
            self.nodes.iter_blocks(first..first + BLOCKS_PER_GROUP)
        });
        let changed = nodes.filter(move |(id, node)| {
            node.history.changed > tick
                && match doubts {
                    Doubts::Include => true,
                    Doubts::LeaveOut => self.is_news_since(*id, tick),
                }
        });
        // <llm-prose>
        // A prior query with `LeaveOut` can advance the caller's tick without reporting
        // doubted paths, so `Include` has to re-emit doubts from `tick` or earlier.
        // </llm-prose>
        let doubted = match doubts {
            Doubts::Include => Some(self.doubts.iter()),
            Doubts::LeaveOut => None,
        };
        let doubted = doubted.into_iter().flatten();
        let older_doubts = doubted
            .map(|(id, _)| (id, self.nodes.get(id)))
            .filter(move |(_, node)| node.history.changed <= tick);
        changed.chain(older_doubts).filter(|(_, node)| !node.visibility.is_hidden())
    }

    // <llm-prose>
    /// Marks the nodes that can be written again without a sign in their metadata, and
    /// returns them.
    // </llm-prose>
    pub(crate) fn distrust(&mut self, setback: Setback) -> Vec<NodeId> {
        let can_repeat = |id: &NodeId| {
            self.state(*id).is_some_and(|state| {
                state.stat().is_some_and(|stat| setback.can_repeat(stat))
            })
        };
        let ids = self.nodes.iter().map(|(id, _)| id);
        let distrusted: Vec<NodeId> = ids.filter(can_repeat).collect();
        for id in &distrusted {
            if let Status::Present(present) = &mut self.nodes.get_mut(*id).status {
                match present {
                    Present::Leaf { is_racy }
                    | Present::Dir { is_racy }
                    | Present::UnreadableDir { is_racy } => *is_racy = true,
                    Present::StatFailed => {}
                }
            }
        }
        distrusted
    }

    // <llm-prose>
    /// Records a doubt about a listed path, unless it already changed at this tick.
    // </llm-prose>
    pub(crate) fn doubt(&mut self, id: NodeId) {
        if self.nodes.get(id).history.changed < self.now() {
            self.note_earlier(id, true);
            self.record_doubt(id);
        }
    }

    // <llm-prose>
    /// Records the state of a listed path and returns its previous metadata, if any.
    ///
    /// This counts as a change at the current tick except as documented on
    /// `Evidence::Look`.
    ///
    /// Panics if `id` isn't listed (see `list`), or if a readable directory becomes
    /// something else before its listed names are removed.
    // </llm-prose>
    pub fn put(&mut self, id: NodeId, state: State, evidence: Evidence) -> Option<Stat> {
        let status = self.nodes.get(id).status;
        assert_eq!(status.section(), Section::Listed, "a path is listed before it's put");
        let old = self.state(id);
        let old_stat = old.and_then(|old| old.stat().copied());
        let is_unchanged = old.is_some_and(|old| evidence.allows_unchanged(&old, &state));
        let present = state.present();
        if is_unchanged {
            // <llm-prose>
            // The next `put` needs the updated `is_racy`, but we only write when it
            // differs so we don't copy a block shared with a snapshot.
            // </llm-prose>
            if status != Status::Present(present) {
                self.nodes.get_mut(id).status = Status::Present(present);
            }
            return old_stat;
        }
        if status.is_readable_dir() && !Status::Present(present).is_readable_dir() {
            let is_empty = self.children_in(id, Section::Listed).next().is_none();
            assert!(is_empty, "names are removed before their directory");
        }
        let keeps_created = old.is_some_and(|old| !old.has_other_kind_than(&state));
        self.note_earlier(id, keeps_created);
        if status.tombstone().is_some() {
            self.remove_tombstone(id);
            self.deleted_at.remove(id);
        }
        if !keeps_created {
            self.nodes.get_mut(id).history.created = self.now();
        }
        // <llm-prose>
        // For `Evidence::Look`, matching metadata reaches here only when `old` was racy
        // (`allows_unchanged`). Because it isn't certain that anything changed, we record
        // only a doubt.
        // </llm-prose>
        let is_doubt =
            evidence == Evidence::Look && old.is_some_and(|old| old.looks_like(&state));
        if is_doubt {
            self.record_doubt(id);
        } else {
            self.record_change(id);
        }
        if old.and_then(|old| old.error()) != state.error() {
            self.note_unreadable_change(id);
        }
        let new_id = state.stat().map(|stat| stat.id);
        if Status::Present(present).is_readable_dir()
            && old_stat.map(|old| old.id) != new_id
        {
            self.dirs_version.0 += 1;
        }
        self.set_status(id, Status::Present(present));
        match state.stat() {
            Some(stat) => self.nodes.get_mut(id).stat = self.metadata.pack(id, stat),
            None => self.metadata.forget(id),
        }
        match state.error() {
            Some(error) => {
                let old = self.unreadable.get(id);
                let has_pruned = old.is_some_and(|unreadable| unreadable.has_pruned);
                self.unreadable.insert(id, Unreadable { error, has_pruned });
            }
            None => {
                if let Some(unreadable) = self.unreadable.remove(id) {
                    self.note_readable(unreadable);
                    self.report_deleted_again(id);
                }
            }
        }
        old_stat
    }

    pub(crate) fn parent_has_changed_now(&self, id: NodeId) -> bool {
        let parent = self.nodes.parent(id);
        parent.is_some_and(|dir| self.nodes.get(dir).history.changed == self.now())
    }

    pub(crate) fn parent_device(&self, id: NodeId) -> Option<DeviceId> {
        let parent = self.state(self.nodes.parent(id)?)?;
        parent.stat().map(|stat| stat.id.dev)
    }

    // <llm-prose>
    /// Updates the metadata of an unopened directory (whose contents are hidden) without
    /// recording a change. Call this only for unopened directories, because skipping the
    /// change would be wrong for an opened one.
    ///
    /// If the metadata differs, we mark the directory racy so a later `put` still records
    /// a change if its parent changes.
    // </llm-prose>
    pub(crate) fn refresh_dir(&mut self, id: NodeId, stat: Stat, is_racy: bool) {
        let old = self.state(id).expect("only a known directory is refreshed");
        let has_changed = old.stat() != Some(&stat);
        let is_racy = is_racy || has_changed || old.is_racy();
        let new = State::Dir { stat, is_racy };
        if old != new {
            let stat = self.metadata.pack(id, &stat);
            let node = self.nodes.get_mut(id);
            node.stat = stat;
            node.status = Status::Present(new.present());
        }
    }

    // <llm-prose>
    /// Records the names just read from `dir`, returning added names and gone nodes.
    ///
    /// Added names are now listed, while gone names stay listed until the caller removes
    /// them.
    ///
    /// Panics if `dir` isn't a readable directory.
    // </llm-prose>
    pub fn list<'a>(&mut self, dir: NodeId, names: &'a BTreeSet<Name>) -> Listing<'a> {
        let is_readable = self.nodes.get(dir).status.is_readable_dir();
        assert!(is_readable, "only a readable directory has names");
        let mut added = Vec::new();
        let mut gone = Vec::new();
        let mut old = self.children_in(dir, Section::Listed).peekable();
        for name in names {
            let bytes = name.as_bytes();
            while let Some(id) = old.next_if(|id| self.nodes.name(*id) < bytes) {
                gone.push(id);
            }
            if old.next_if(|id| self.nodes.name(*id) == bytes).is_none() {
                added.push(name);
            }
        }
        gone.extend(old);

        // <llm-prose>
        // A path can't have two nodes, so we must reuse any existing unlisted node (such
        // as a tombstone). Most directories have none, so we check once before the loop.
        // </llm-prose>
        let has_unlisted = self.children_in(dir, Section::Unlisted).next().is_some();
        let dir_visibility = self.nodes.get(dir).visibility;
        let dir_path = self.path_of(dir);
        for name in &added {
            let key =
                Key { parent: dir, section: Section::Unlisted, name: name.as_bytes() };
            let unlisted = if has_unlisted { self.find(key) } else { None };
            match unlisted {
                Some(id) => {
                    let status = match self.nodes.get(id).status {
                        Status::Structural => Status::Listed,
                        Status::Deleted(last_known) => Status::ListedAgain(last_known),
                        status @ (Status::Listed
                        | Status::ListedAgain(_)
                        | Status::Present(_)) => {
                            unreachable!("{status:?} isn't in the unlisted section")
                        }
                    };
                    self.set_status(id, status);
                }
                None => {
                    let visibility = dir_visibility
                        .of_child(self.hidden.as_ref(), || dir_path.join(name));
                    let id = self.nodes.add(dir, name, visibility);
                    self.add_to_index(id);
                }
            }
        }
        Listing { added, gone }
    }

    // <llm-prose>
    /// Begins removing `top` and everything below it. Call `remove_next` until it returns
    /// `None`, leaving none of them listed.
    ///
    /// Panics if `top` is the root or isn't listed.
    // </llm-prose>
    pub fn start_removal(&self, top: NodeId) -> Removal {
        assert_ne!(top, NodeId::ROOT, "the root is never removed");
        let section = self.nodes.get(top).status.section();
        assert_eq!(section, Section::Listed, "only a listed path is removed");
        Removal(vec![top])
    }

    // <llm-prose>
    /// Removes and returns one path from `removal`, yielding each directory's contents
    /// before the directory itself. The caller handles each returned path.
    ///
    /// Every removed non-hidden path gets a tombstone, including paths that were only
    /// listed.
    // </llm-prose>
    pub fn remove_next(&mut self, removal: &mut Removal) -> Option<Removed> {
        let Removal(pending) = removal;
        let id = loop {
            let id = *pending.last()?;
            let count = pending.len();
            pending.extend(self.children(id));
            if pending.len() == count {
                pending.pop();
                break id;
            }
        };
        let stat = self.state(id).and_then(|state| state.stat().copied());
        let removed = Removed { path: self.path_of(id), stat };
        match self.nodes.get(id).status {
            Status::Present(_) => {
                if self.nodes.get(id).visibility.is_hidden() {
                    self.metadata.forget(id);
                    self.set_status(id, Status::Structural);
                } else {
                    let last_known = match stat {
                        Some(_) => LastKnown::Stat,
                        None => LastKnown::Nothing,
                    };
                    self.note_earlier(id, true);
                    self.record_change(id);
                    self.set_status(id, Status::Deleted(last_known));
                    self.add_tombstone(id);
                }
                if let Some(unreadable) = self.unreadable.remove(id) {
                    self.note_readable(unreadable);
                    self.note_unreadable_change(id);
                    self.report_deleted_again(id);
                }
                self.free_unused(id);
            }
            Status::Listed => {
                self.set_status(id, Status::Structural);
                self.record_transient(id);
            }
            Status::ListedAgain(last_known) => {
                self.set_status(id, Status::Deleted(last_known));
                self.record_transient(id);
            }
            status @ (Status::Structural | Status::Deleted(_)) => {
                unreachable!("{status:?} isn't in the listed section")
            }
        }
        Some(removed)
    }

    // <llm-prose>
    /// Records a transient path as a new deletion, even if it already has a tombstone.
    /// Panics if `path` is listed.
    // </llm-prose>
    pub(crate) fn note_transient(&mut self, path: &RelPath) {
        assert_eq!(self.listed(path), None, "a transient path is gone");
        let mut id = NodeId::ROOT;
        let mut dir = RelPath::root();
        for name in path.names() {
            let child = dir.join(&name);
            id = self
                .child(id, name.as_bytes())
                .unwrap_or_else(|| self.add_structural(id, &name, &child));
            dir = child;
        }
        self.record_transient(id);
    }

    pub(crate) fn start_transients(&self, top: &RelPath) -> Vec<NodeId> {
        if self.tombstone_count() == 0 {
            return Vec::new();
        }
        self.known(top).into_iter().collect()
    }

    // <llm-prose>
    /// When a directory is moved away and back, there is no event for its contents, so
    /// deleted files inside it may have been back for a while too.
    // </llm-prose>
    pub(crate) fn note_next_transient(&mut self, pending: &mut Vec<NodeId>) -> bool {
        let Some(id) = pending.pop() else { return false };
        pending.extend(self.all_children(id));
        if self.nodes.get(id).status.tombstone().is_some() {
            self.record_transient(id);
        }
        true
    }

    pub fn tombstone_count(&self) -> usize {
        self.tombstones.len()
    }

    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize {
        self.nodes.slot_count()
    }

    pub(crate) fn hides_contents(&self, id: NodeId) -> bool {
        self.nodes.get(id).visibility.hides_contents()
    }

    pub(crate) fn unopened_above(&self, path: &RelPath) -> Option<RelPath> {
        self.hidden.as_ref()?;
        let mut dir = NodeId::ROOT;
        for name in path.components() {
            if self.hides_contents(dir) {
                return Some(self.path_of(dir));
            }
            dir = self.find(Key { parent: dir, section: Section::Listed, name })?;
        }
        None
    }

    // <llm-prose>
    /// Returns the unopened directory at or above `path`, using only what the store has
    /// already recorded.
    // </llm-prose>
    pub fn unopened_at(&self, path: &RelPath) -> Option<RelPath> {
        let top = self.unopened_above(path).unwrap_or_else(|| path.clone());
        let node = self.nodes.get(self.listed(&top)?);
        let is_unopened = match node.visibility {
            Visibility::Reported | Visibility::Hidden => false,
            Visibility::ContentsHidden => node.status.is_dir(),
            Visibility::HiddenWithContents => true,
        };
        is_unopened.then_some(top)
    }

    // <llm-prose>
    // Callers must give the new node a tombstone or a child, or free it.
    // </llm-prose>
    fn add_structural(&mut self, dir: NodeId, name: &Name, path: &RelPath) -> NodeId {
        let of_dir = self.nodes.get(dir).visibility;
        let visibility = of_dir.of_child(self.hidden.as_ref(), || path.clone());
        let id = self.nodes.add(dir, name, visibility);
        self.nodes.get_mut(id).status = Status::Structural;
        self.add_to_index(id);
        id
    }

    fn record_transient(&mut self, id: NodeId) {
        let node = self.nodes.get(id);
        if node.visibility.is_hidden() {
            self.free_unused(id);
            return;
        }
        if node.status.tombstone().is_none() {
            self.set_status(id, Status::Deleted(LastKnown::Nothing));
        } else if self.deleted_at(id) == self.now() {
            return;
        } else {
            self.note_earlier(id, false);
            self.remove_tombstone(id);
            self.deleted_at.remove(id);
        }
        self.nodes.get_mut(id).history.created = self.now();
        self.record_change(id);
        self.add_tombstone(id);
    }

    // <llm-prose>
    /// Drops the oldest tombstone to save memory. Afterward, `since` returns `None` for
    /// any tick older than that tombstone.
    ///
    /// Call `compact` after dropping enough tombstones. Panics if none exist.
    // </llm-prose>
    pub fn prune_oldest_tombstone(&mut self) {
        let oldest = self.tombstones.first().expect("there is a tombstone");
        self.prune(oldest);
    }

    pub(crate) fn prune_tombstones_until(&mut self, time: UnixTime) {
        let is_old = |id: &NodeId| {
            self.times.stamp(self.nodes.get(*id).history.changed).found_by <= time
        };
        let old: Vec<NodeId> = self.tombstones.iter().filter(is_old).collect();
        for id in old {
            self.prune(id);
        }
        self.compact();
    }

    // <llm-prose>
    /// Call this instead of `record_time` after a crawl when earlier changes may have
    /// been missed.
    ///
    /// This makes `since` return `None` for earlier ticks, marks `records_since`
    /// incomplete (see `forgotten`), and counts as a change.
    // </llm-prose>
    pub(crate) fn forget_history(&mut self, time: UnixTime) {
        self.note_news();
        self.forget_through(self.now());
        // <llm-prose>
        // Only callers from before the loss would need `earlier`, and a loss can leave
        // one entry per path, so we drop them.
        // </llm-prose>
        self.earlier = NodeMap::default();
        self.doubts = NodeMap::default();
        self.record_time(time);
    }

    // <llm-prose>
    /// Releases memory that the store no longer needs.
    // </llm-prose>
    pub fn compact(&mut self) {
        self.nodes.give_back_slots();
        let groups = self.nodes.slot_count().div_ceil(NODES_PER_GROUP);
        if self.newest.len() > groups {
            Arc::make_mut(&mut self.newest).truncate(groups);
        }
    }

    fn prune(&mut self, id: NodeId) {
        self.remove_tombstone(id);
        let reported = self.nodes.get(id).history.changed;
        self.forget_through(reported);
        self.deleted_at.remove(id);
        self.earlier.remove(id);
        // <llm-prose>
        // `report_deleted_again` might still need this tombstone if an ancestor directory
        // is unreadable:
        //
        // 1. A sync can't read `d` and removes `d/f` from the view.
        // 2. We prune `d/f`'s tombstone here.
        // 3. `d` becomes readable again with `d/f` gone, so without the tombstone we
        //    can't report the deletion a second time.
        //
        // To handle this, we set `has_pruned` on the unreadable ancestor so
        // `note_readable` later makes `since` return `None` for older ticks.
        // </llm-prose>
        let is_present = |id: &NodeId| self.nodes.get(*id).status.present().is_some();
        let parent = |id| self.nodes.parent(id);
        let closest = iter::successors(parent(id), |id| parent(*id)).find(is_present);
        if let Some(closest) = closest
            && let Some(Unreadable { error, has_pruned: false }) =
                self.unreadable.get(closest).copied()
        {
            self.unreadable.insert(closest, Unreadable { error, has_pruned: true });
        }
        self.metadata.forget(id);
        match self.nodes.get(id).status {
            Status::ListedAgain(_) => self.set_status(id, Status::Listed),
            Status::Deleted(_) => {
                self.set_status(id, Status::Structural);
                self.free_unused(id);
            }
            status @ (Status::Structural | Status::Listed | Status::Present(_)) => {
                unreachable!("{status:?} has no tombstone")
            }
        }
    }

    fn forget_through(&mut self, tick: Tick) {
        if tick > self.forgotten_through {
            self.forgotten_through = tick;
            self.forgotten_at = self.now();
        }
    }

    fn find(&self, key: Key<'_>) -> Option<NodeId> {
        self.by_name.find(|id| self.nodes.key(id).cmp(&key))
    }

    fn children_in(&self, parent: NodeId, section: Section) -> IndexRange<'_> {
        self.by_name.range(|id| {
            let key = self.nodes.key(id);
            (key.parent, key.section).cmp(&(parent, section))
        })
    }

    fn all_children(&self, parent: NodeId) -> IndexRange<'_> {
        self.by_name.range(|id| self.nodes.key(id).parent.cmp(&parent))
    }

    fn path(&self, id: NodeId) -> PathBuilder {
        let mut nodes: Vec<NodeId> =
            iter::successors(Some(id), |id| self.nodes.parent(*id)).collect();
        nodes.pop_if(|top| *top == NodeId::ROOT);
        let mut path = PathBuilder::default();
        for id in nodes.into_iter().rev() {
            path.push(self.nodes.name(id));
        }
        path
    }

    fn last_known(&self, id: NodeId, last_known: LastKnown) -> Option<Stat> {
        match last_known {
            LastKnown::Stat => Some(self.metadata.unpack(id, &self.nodes.get(id).stat)),
            LastKnown::Nothing => None,
        }
    }

    fn error(&self, id: NodeId) -> Errno {
        self.unreadable.get(id).expect("an unreadable path has an error").error
    }

    fn deleted_at(&self, id: NodeId) -> Tick {
        let reported = self.nodes.get(id).history.changed;
        self.deleted_at.get(id).copied().unwrap_or(reported)
    }

    // <llm-prose>
    // Call this before changing the path's state, because it reads the old state.
    // `keeps_created` is true when `History::created` stays unchanged, such as when a
    // file of the same kind replaces the old one.
    // </llm-prose>
    fn note_earlier(&mut self, id: NodeId, keeps_created: bool) {
        let Some(record) = self.reportable(id) else { return };
        let History { created, changed } = self.nodes.get(id).history;
        let has_kind = record.kind().is_some();
        let old = self.earlier.get(id);
        let changed = if changed < self.now() {
            changed
        } else if let Some(old) = old {
            old.changed
        } else {
            return;
        };
        // <llm-prose>
        // A path created and deleted in the same tick wasn't in any tick's view, so it
        // doesn't count as a predecessor.
        // </llm-prose>
        let ended = if record.exists() { self.now() } else { self.deleted_at(id) };
        let was_transient = created == ended;
        let had_predecessor = old.is_some_and(|old| old.had_predecessor);
        let was_kind_unknown = old.is_some_and(|old| old.was_kind_unknown);
        let earlier = Earlier {
            changed,
            had_predecessor: had_predecessor || (!keeps_created && !was_transient),
            was_kind_unknown: keeps_created && (was_kind_unknown || !has_kind),
        };
        self.earlier.insert(id, earlier);
    }

    fn is_news_since(&self, id: NodeId, tick: Tick) -> bool {
        let changed = self.nodes.get(id).history.changed;
        *self.doubts.get(id).unwrap_or(&changed) > tick
    }

    // <llm-prose>
    // A hidden root still counts, because an event may report only that the root changed.
    // </llm-prose>
    fn is_heard_of(&self, id: NodeId) -> bool {
        id == NodeId::ROOT || !self.nodes.get(id).visibility.is_hidden()
    }

    fn record_change(&mut self, id: NodeId) {
        self.record_tick(id);
        // <llm-prose>
        // A doubted change may have happened at any earlier time, so setting
        // `Earlier::changed` to `now` makes `Record::may_have_changed_between` true for
        // every earlier range.
        // </llm-prose>
        if self.doubts.remove(id).is_some()
            && let Some(earlier) = self.earlier.get(id).copied()
        {
            self.earlier.insert(id, Earlier { changed: self.now(), ..earlier });
        }
        if self.is_heard_of(id) {
            self.last_news = self.now();
        }
    }

    fn record_doubt(&mut self, id: NodeId) {
        let heard = self.nodes.get(id).history.changed;
        self.record_tick(id);
        // <llm-prose>
        // Callers already hear about a real change from this tick, so we don't record a
        // doubt when `heard == now`.
        // </llm-prose>
        if self.is_heard_of(id) && heard < self.now() && self.doubts.get(id).is_none() {
            self.doubts.insert(id, heard);
        }
    }

    fn record_tick(&mut self, id: NodeId) {
        let now = self.now();
        if self.is_heard_of(id) {
            self.last_change = now;
        }
        let node = self.nodes.get_mut(id);
        node.history.changed = now;
        if node.visibility.is_hidden() {
            return;
        }
        let group = id.group();
        let newest = Arc::make_mut(&mut self.newest);
        if newest.len() <= group {
            newest.resize(group + 1, Tick(0));
        }
        newest[group] = now;
    }

    // <llm-prose>
    // `Hidden` paths can appear in `unreadable_paths`, so this advances `last_change` for
    // them too.
    // </llm-prose>
    fn note_unreadable_change(&mut self, id: NodeId) {
        if self.nodes.get(id).visibility.reports_failures() {
            self.note_news();
        }
    }

    // <llm-prose>
    // When a node's section changes, we must remove it from `by_name` while it still has
    // its old status, and add it back after changing the status. `by_name` finds a node
    // by its key, which contains the section, and the section depends on the status.
    // </llm-prose>
    fn set_status(&mut self, id: NodeId, status: Status) {
        let old = self.nodes.get(id).status;
        let moves = old.section() != status.section();
        if moves {
            self.remove_from_index(id);
        }
        if old.is_readable_dir() != status.is_readable_dir() {
            self.dirs_version.0 += 1;
        }
        let node = self.nodes.get_mut(id);
        node.status = status;
        if !node.visibility.is_hidden() {
            self.present_len += usize::from(status.present().is_some());
            self.present_len -= usize::from(old.present().is_some());
            self.dirs_len += usize::from(status.is_dir());
            self.dirs_len -= usize::from(old.is_dir());
        }
        if moves {
            self.add_to_index(id);
        }
    }

    fn add_to_index(&mut self, id: NodeId) {
        let key = self.nodes.key(id);
        let is_new = self.by_name.insert(id, |other| self.nodes.key(other).cmp(&key));
        assert!(is_new, "{key:?} has one node");
    }

    fn remove_from_index(&mut self, id: NodeId) {
        let key = self.nodes.key(id);
        let was_there = self.by_name.remove(|other| self.nodes.key(other).cmp(&key));
        assert!(was_there, "{key:?} is in the index");
    }

    fn add_tombstone(&mut self, id: NodeId) {
        let key = self.nodes.tombstone_key(id);
        let cmp = |other| self.nodes.tombstone_key(other).cmp(&key);
        assert!(self.tombstones.insert(id, cmp), "{id:?} has one tombstone");
    }

    fn remove_tombstone(&mut self, id: NodeId) {
        let key = self.nodes.tombstone_key(id);
        let cmp = |other| self.nodes.tombstone_key(other).cmp(&key);
        assert!(self.tombstones.remove(cmp), "a deleted path has a tombstone");
    }

    fn free_unused(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(id) = next
            && self.nodes.get(id).status == Status::Structural
            && self.all_children(id).next().is_none()
        {
            next = self.nodes.parent(id);
            self.remove_from_index(id);
            self.nodes.free(id);
        }
    }

    // <llm-prose>
    // Pruned tombstones below this path can't be reported deleted again, so `since` has
    // to return `None` for older ticks.
    // </llm-prose>
    fn note_readable(&mut self, unreadable: Unreadable) {
        if unreadable.has_pruned {
            self.forget_through(self.now());
        }
    }

    // <llm-prose>
    // Called when an unreadable directory becomes readable again or is removed. Each
    // tombstone below it stays and gets a new tick, so callers hear again that those
    // paths are really gone.
    // </llm-prose>
    fn report_deleted_again(&mut self, ancestor: NodeId) {
        let mut pending: Vec<NodeId> = self.all_children(ancestor).collect();
        while let Some(id) = pending.pop() {
            pending.extend(self.all_children(id));
            if self.nodes.get(id).status.tombstone().is_some() {
                self.note_earlier(id, true);
                self.remove_tombstone(id);
                let deleted_at = self.deleted_at(id);
                self.deleted_at.insert(id, deleted_at);
                self.record_change(id);
                self.add_tombstone(id);
            }
        }
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

const NODES_PER_GROUP: usize = BLOCKS_PER_GROUP * SLOTS_PER_BLOCK;
const BLOCKS_PER_GROUP: usize = 4;

#[derive(Clone, Copy, Debug)]
struct Unreadable {
    error: Errno,
    has_pruned: bool,
}

#[derive(Clone, Copy, Debug)]
struct Earlier {
    changed: Tick,
    // <llm-prose>
    /// Set when something else existed at this path before `History::created`.
    // </llm-prose>
    had_predecessor: bool,
    // <llm-prose>
    /// Set when a metadata read failed since `History::created`, so `Record::at` returns
    /// no kind in case the kind changed unnoticed.
    // </llm-prose>
    was_kind_unknown: bool,
}

// <llm-prose>
/// Tracks how far back a view remembers deletions.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    // <llm-prose>
    /// Deletions at or before this tick may no longer have records.
    // </llm-prose>
    pub through: Stamp,
    // <llm-prose>
    /// The tick when [`through`](Self::through) last advanced. Any caller holding an
    /// older tick knows something was forgotten since then.
    // </llm-prose>
    pub noticed_at: Tick,
}

#[derive(Debug)]
struct Walk<'a> {
    store: &'a Store,
    which: Which,
    path: PathBuilder,
    top: Option<NodeId>,
    dirs: Vec<(usize, Children<'a>)>,
    has_entered: bool,
}

impl<'a> Walk<'a> {
    fn new(store: &'a Store, top: Option<NodeId>, which: Which) -> Self {
        let path = store.path(top.unwrap_or(NodeId::ROOT));
        Self { store, which, path, top, dirs: Vec::new(), has_entered: false }
    }

    fn next_id(&mut self) -> Option<NodeId> {
        self.has_entered = false;
        let id = self.top.take().or_else(|| self.next_child())?;
        let store = self.store;
        let children = match self.which {
            _ if store.hides_contents(id) => return Some(id),
            Which::Existing if store.nodes.get(id).status.is_readable_dir() => {
                Children::Listed(store.children_in(id, Section::Listed))
            }
            Which::Existing => return Some(id),
            Which::Everything => {
                let mut children: Vec<NodeId> = store.all_children(id).collect();
                children.sort_unstable_by_key(|child| store.nodes.name(*child));
                Children::Sorted(children.into_iter())
            }
        };
        self.dirs.push((self.path.len(), children));
        self.has_entered = true;
        Some(id)
    }

    fn skip_contents(&mut self) {
        if self.has_entered {
            self.has_entered = false;
            self.dirs.pop();
        }
    }

    fn next_child(&mut self) -> Option<NodeId> {
        while let Some((len, children)) = self.dirs.last_mut() {
            let child = match children {
                Children::Listed(children) => children.next(),
                Children::Sorted(children) => children.next(),
            };
            if let Some(id) = child {
                self.path.truncate(*len);
                self.path.push(self.store.nodes.name(id));
                return Some(id);
            }
            self.dirs.pop();
        }
        None
    }
}

impl Iterator for Walk<'_> {
    type Item = (NodeId, RelPath);

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.next_id()?;
        Some((id, self.path.to_path()))
    }
}

#[derive(Debug)]
enum Children<'a> {
    Listed(IndexRange<'a>),
    // <llm-prose>
    /// We copy and sort these because `Store::by_name` orders listed names before
    /// unlisted ones.
    // </llm-prose>
    Sorted(vec::IntoIter<NodeId>),
}

// <llm-prose>
/// Result of `Store::list`, holding newly added names and the nodes of names that
/// disappeared.
// </llm-prose>
#[derive(Debug)]
pub struct Listing<'a> {
    pub added: Vec<&'a Name>,
    pub gone: Vec<NodeId>,
}

// <llm-prose>
/// Tracks a removal in progress (see `Store::start_removal`).
// </llm-prose>
#[derive(Debug)]
#[must_use]
pub struct Removal(Vec<NodeId>);

// <llm-prose>
/// A path removed by `Store::remove_next` and its last known metadata.
///
/// `stat` is `None` if reading metadata failed or hadn't happened yet.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub path: RelPath,
    pub stat: Option<Stat>,
}

// <llm-prose>
/// Current state of a changed path.
///
/// For `Deleted`, `last_known` holds its last metadata, or `None` if reading it failed or
/// the path came and went before being read.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delta {
    Present(State),
    Deleted { last_known: Option<Stat> },
}

// <llm-prose>
/// Ticks when the store detected a path's creation and latest change.
///
/// - `created` updates when the path is first seen, returns after deletion, or changes
///   kind, but not when one file replaces another.
/// - `changed` can be newer than the deletion tick (see `Store::report_deleted_again`).
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct History {
    pub created: Tick,
    pub changed: Tick,
}

// <llm-prose>
/// Sequence number incremented on each sync so callers can ask what changed after a
/// point.
///
/// Each watch numbers its own syncs, so ticks from different watches can't be compared.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tick(pub u64);

// <llm-prose>
/// Controls whether a search includes paths with only a _doubt_.
///
/// A path has a doubt when it was recorded as changed only because its old state was racy
/// (from very recent timestamps or a setback of the system clock), so it might not have
/// changed.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doubts {
    Include,
    LeaveOut,
}

// <llm-prose>
/// Why the caller of `Store::put` read a path. Variants are ordered so that if two
/// reasons apply, the later one wins.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Evidence {
    // <llm-prose>
    /// Read only to check the path. `put` records a change only if the metadata or error
    /// differs, or the old state is racy (see `State`).
    // </llm-prose>
    Look,
    // <llm-prose>
    /// Names in a directory may have changed, and no event says which. `Names` is also
    /// used when the Windows change journal names a path as changed and it isn't known to
    /// be a directory (usually a single changed file). `put` records a change for the
    /// path, and any paths below it get `Look`.
    // </llm-prose>
    Names,
    // <llm-prose>
    /// The path may have changed despite identical metadata, so `put` records a change.
    // </llm-prose>
    Event,
}

impl Evidence {
    fn allows_unchanged(self, old: &State, new: &State) -> bool {
        match self {
            Self::Event | Self::Names => false,
            Self::Look => old.looks_like(new) && !old.is_racy(),
        }
    }
}

// <llm-prose>
/// Recorded state of an existing path.
///
/// `is_racy` is true when a later change could leave identical metadata, making the next
/// `Store::put` record a change even if the metadata matches. It is set for very recent
/// timestamps (see `Stat::is_racy_when_observed_at`) or after a system clock setback (see
/// `Store::distrust`).
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    // <llm-prose>
    /// Anything but a directory.
    // </llm-prose>
    Leaf { stat: Stat, is_racy: bool },
    // <llm-prose>
    /// A directory whose names could be read.
    // </llm-prose>
    Dir { stat: Stat, is_racy: bool },
    // <llm-prose>
    /// A directory whose names couldn't be read.
    // </llm-prose>
    UnreadableDir { stat: Stat, is_racy: bool, error: Errno },
    // <llm-prose>
    /// A listed path whose metadata couldn't be read.
    // </llm-prose>
    StatFailed(Errno),
}

impl State {
    // <llm-prose>
    /// Creates a `Leaf` state. Take `observed` from the system clock right before reading
    /// `stat`, or `is_racy` could wrongly be false.
    // </llm-prose>
    pub fn leaf(stat: Stat, observed: Timestamp) -> Self {
        Self::Leaf { stat, is_racy: stat.is_racy_when_observed_at(observed) }
    }

    pub fn dir(stat: Stat, observed: Timestamp) -> Self {
        Self::Dir { stat, is_racy: stat.is_racy_when_observed_at(observed) }
    }

    pub(crate) fn unreadable_dir(stat: Stat, observed: Timestamp, error: Errno) -> Self {
        let is_racy = stat.is_racy_when_observed_at(observed);
        Self::UnreadableDir { stat, is_racy, error }
    }

    pub fn stat(&self) -> Option<&Stat> {
        match self {
            Self::Leaf { stat, .. }
            | Self::Dir { stat, .. }
            | Self::UnreadableDir { stat, .. } => Some(stat),
            Self::StatFailed(_) => None,
        }
    }

    // <llm-prose>
    /// Returns the error if reading the path's metadata or names failed.
    // </llm-prose>
    pub fn error(&self) -> Option<Errno> {
        match self {
            Self::Leaf { .. } | Self::Dir { .. } => None,
            Self::UnreadableDir { error, .. } | Self::StatFailed(error) => Some(*error),
        }
    }

    pub fn is_dir(&self) -> bool {
        match self {
            Self::Dir { .. } | Self::UnreadableDir { .. } => true,
            Self::Leaf { .. } | Self::StatFailed(_) => false,
        }
    }

    // <llm-prose>
    // Two reads of an unchanged path can differ in `is_racy`, so this ignores it.
    // </llm-prose>
    pub(crate) fn looks_like(&self, other: &Self) -> bool {
        (self.stat(), self.error()) == (other.stat(), other.error())
    }

    pub(crate) fn differs_only_by_contents(&self, new: &Self) -> bool {
        match (self, new) {
            (Self::Dir { stat: old, .. }, Self::Dir { stat: new, .. }) => {
                let Stat { size, nlink, mtime, ctime, .. } = *new;
                Stat { size, nlink, mtime, ctime, ..*old } == *new
            }
            (
                Self::Leaf { .. }
                | Self::Dir { .. }
                | Self::UnreadableDir { .. }
                | Self::StatFailed(_),
                _,
            ) => false,
        }
    }

    // <llm-prose>
    // A failed read doesn't show the file was replaced, so we return false here and let
    // `Earlier::was_kind_unknown` track the uncertainty.
    // </llm-prose>
    fn has_other_kind_than(&self, other: &Self) -> bool {
        match (self.stat(), other.stat()) {
            (Some(stat), Some(other)) => stat.kind != other.kind,
            (None, _) | (_, None) => false,
        }
    }

    pub(crate) fn is_racy(&self) -> bool {
        match self {
            Self::Leaf { is_racy, .. }
            | Self::Dir { is_racy, .. }
            | Self::UnreadableDir { is_racy, .. } => *is_racy,
            Self::StatFailed(_) => false,
        }
    }

    fn present(&self) -> Present {
        match *self {
            Self::Leaf { is_racy, .. } => Present::Leaf { is_racy },
            Self::Dir { is_racy, .. } => Present::Dir { is_racy },
            Self::UnreadableDir { is_racy, .. } => Present::UnreadableDir { is_racy },
            Self::StatFailed(_) => Present::StatFailed,
        }
    }
}

// <llm-prose>
// Doubling could leave half of each block's name buffer unused, so we grow capacity by
// about an eighth.
// </llm-prose>
fn reserve<T>(vec: &mut Vec<T>, additional: usize) {
    if vec.capacity() - vec.len() < additional {
        vec.reserve_exact(additional.max(vec.len() / 8).max(64));
    }
}
