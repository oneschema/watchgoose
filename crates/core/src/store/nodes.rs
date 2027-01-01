// SPDX-License-Identifier: MPL-2.0

use super::{
    History, Tick, Visibility,
    imp::NODES_PER_GROUP,
    metadata::PackedStat,
    names::{NameSlice, Names},
};
use crate::path::Name;
use std::{array, mem, ops::Range, sync::Arc};

const MIN_GIVEN_BACK: usize = if cfg!(test) { 4 } else { 4_096 };

// <llm-prose>
/// A change copies the whole _block_ if a snapshot shares it, and the first change after
/// a snapshot also copies the block list.
// </llm-prose>
pub(super) const SLOTS_PER_BLOCK: usize = if cfg!(test) { 4 } else { 64 };

// <llm-prose>
/// Identifies a _node_, which holds what a `Store` records for one path.
///
/// Don't keep a `NodeId` across calls that remove paths or drop _tombstones_, such as
/// `Store::remove_next`, because the store can reuse the ID for another path.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(u32);

impl NodeId {
    pub(crate) const ROOT: Self = Self(0);
    pub(crate) const FIRST: Self = Self(0);
    pub(crate) const LAST: Self = Self(u32::MAX);

    pub(super) fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("one root has fewer than 2^32 paths"))
    }

    pub(super) fn index(self) -> usize {
        self.0 as usize
    }

    pub(super) fn group(self) -> usize {
        self.index() / NODES_PER_GROUP
    }

    fn block(self) -> usize {
        self.index() / SLOTS_PER_BLOCK
    }

    fn offset(self) -> usize {
        self.index() % SLOTS_PER_BLOCK
    }
}

#[derive(Clone, Debug)]
pub(super) struct Nodes {
    blocks: Arc<Vec<Arc<Block>>>,
    first_free: Option<NodeId>,
    free_count: usize,
    has_freed: bool,
    #[cfg(test)]
    searches: usize,
}

impl Nodes {
    pub(super) fn new(root: Visibility) -> Self {
        let mut nodes = Self {
            blocks: Arc::default(),
            first_free: None,
            free_count: 0,
            has_freed: false,
            #[cfg(test)]
            searches: 0,
        };
        let id = nodes.take_slot();
        assert_eq!(id, NodeId::ROOT, "the first slot is the root's");
        let root = Node::new(NodeId::ROOT, NameSlice::EMPTY, root);
        *nodes.slot_mut(id) = Slot::Used(root);
        nodes
    }

    pub(super) fn get(&self, id: NodeId) -> &Node {
        self.block(id).node(id)
    }

    pub(super) fn get_mut(&mut self, id: NodeId) -> &mut Node {
        match self.slot_mut(id) {
            Slot::Used(node) => node,
            Slot::Free { .. } => panic!("{id:?} is in use"),
        }
    }

    pub(super) fn parent(&self, id: NodeId) -> Option<NodeId> {
        (id != NodeId::ROOT).then(|| self.get(id).parent)
    }

    pub(super) fn name(&self, id: NodeId) -> &[u8] {
        self.key(id).name
    }

    pub(super) fn key(&self, id: NodeId) -> Key<'_> {
        let block = self.block(id);
        let node = block.node(id);
        Key {
            parent: node.parent,
            section: node.status.section(),
            name: block.names.get(node.name),
        }
    }

    pub(super) fn tombstone_key(&self, id: NodeId) -> (Tick, NodeId) {
        (self.get(id).history.changed, id)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (NodeId, &Node)> {
        self.iter_blocks(0..self.blocks.len())
    }

    // <llm-prose>
    /// `blocks` can extend past the last block, and `Store::changed_nodes` relies on it.
    // </llm-prose>
    pub(super) fn iter_blocks(
        &self,
        blocks: Range<usize>,
    ) -> impl Iterator<Item = (NodeId, &Node)> {
        let end = blocks.end.min(self.blocks.len());
        let start = blocks.start.min(end);
        self.blocks[start..end].iter().zip(start..end).flat_map(|(block, index)| {
            let first = index * SLOTS_PER_BLOCK;
            block.slots.iter().enumerate().filter_map(move |(offset, slot)| match slot {
                Slot::Used(node) => Some((NodeId::from_index(first + offset), node)),
                Slot::Free { .. } => None,
            })
        })
    }

    pub(super) fn slot_count(&self) -> usize {
        self.blocks.len() * SLOTS_PER_BLOCK
    }

    // <llm-prose>
    /// `parent` must not already have a node for `name`, including a tombstone, or that
    /// path would get two nodes.
    // </llm-prose>
    pub(super) fn add(
        &mut self,
        parent: NodeId,
        name: &Name,
        visibility: Visibility,
    ) -> NodeId {
        let id = self.take_slot();
        let block = self.block_mut(id);
        let name = block.names.add(name);
        block.slots[id.offset()] = Slot::Used(Node::new(parent, name, visibility));
        id
    }

    pub(super) fn free(&mut self, id: NodeId) {
        let next = self.first_free.replace(id);
        self.free_count += 1;
        self.has_freed = true;
        let block = self.block_mut(id);
        let name = block.node(id).name;
        block.slots[id.offset()] = Slot::Free { next };
        block.release_name(name);
    }

    // <llm-prose>
    /// Truncating trailing empty blocks requires rebuilding the free list, so we do it
    /// only when that frees at least a quarter of all slots and at least
    /// `MIN_GIVEN_BACK`. Every sync calls this, and scanning blocks can read many slots,
    /// so we don't scan again until another `free`.
    // </llm-prose>
    pub(super) fn give_back_slots(&mut self) {
        let len = self.slot_count();
        if !mem::take(&mut self.has_freed) || self.free_count < len / 4 {
            return;
        }
        #[cfg(test)]
        {
            self.searches += 1;
        }
        let used_blocks = self
            .blocks
            .iter()
            .rposition(|block| block.has_nodes())
            .map_or(0, |last| last + 1);
        if len - used_blocks * SLOTS_PER_BLOCK < (len / 4).max(MIN_GIVEN_BACK) {
            return;
        }
        let blocks = Arc::make_mut(&mut self.blocks);
        blocks.truncate(used_blocks);
        blocks.shrink_to_fit();
        self.first_free = None;
        self.free_count = 0;
        for index in (0..self.slot_count()).rev() {
            let id = NodeId::from_index(index);
            if let Slot::Free { next } = *self.slot(id) {
                let new_next = self.first_free.replace(id);
                self.free_count += 1;
                // <llm-prose>
                // We update only changed links because `slot_mut` copies a shared block.
                // </llm-prose>
                if next != new_next {
                    *self.slot_mut(id) = Slot::Free { next: new_next };
                }
            }
        }
    }

    pub(super) fn check_invariants(&self) {
        let mut free = 0;
        let mut next = self.first_free;
        while let Some(id) = next {
            free += 1;
            assert!(free <= self.slot_count(), "the list of free slots ends");
            next = match self.slot(id) {
                Slot::Free { next } => *next,
                Slot::Used(_) => panic!("{id:?} is free"),
            };
        }
        assert_eq!(free, self.free_count, "free slots are counted");
        assert_eq!(self.iter().count() + free, self.slot_count(), "no slot is lost");
        for block in self.blocks.iter() {
            block.check_invariants();
        }
    }

    fn take_slot(&mut self) -> NodeId {
        let id = match self.first_free {
            Some(id) => id,
            None => self.add_block(),
        };
        self.first_free = match self.slot(id) {
            Slot::Free { next } => *next,
            Slot::Used(_) => panic!("{id:?} is free"),
        };
        self.free_count -= 1;
        id
    }

    fn add_block(&mut self) -> NodeId {
        let first = self.slot_count();
        let last = first + SLOTS_PER_BLOCK - 1;
        let slots = array::from_fn(|offset| {
            let index = first + offset;
            let next = (index < last).then(|| NodeId::from_index(index + 1));
            Slot::Free { next }
        });
        let block = Block { slots, names: Names::default() };
        Arc::make_mut(&mut self.blocks).push(Arc::new(block));
        self.free_count += SLOTS_PER_BLOCK;
        NodeId::from_index(first)
    }

    fn block(&self, id: NodeId) -> &Block {
        &self.blocks[id.block()]
    }

    fn block_mut(&mut self, id: NodeId) -> &mut Block {
        Arc::make_mut(&mut Arc::make_mut(&mut self.blocks)[id.block()])
    }

    fn slot(&self, id: NodeId) -> &Slot {
        &self.block(id).slots[id.offset()]
    }

    fn slot_mut(&mut self, id: NodeId) -> &mut Slot {
        &mut self.block_mut(id).slots[id.offset()]
    }
}

#[derive(Clone, Debug)]
struct Block {
    slots: [Slot; SLOTS_PER_BLOCK],
    names: Names,
}

impl Block {
    fn node(&self, id: NodeId) -> &Node {
        match &self.slots[id.offset()] {
            Slot::Used(node) => node,
            Slot::Free { .. } => panic!("{id:?} is in use"),
        }
    }

    fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.slots.iter().filter_map(|slot| match slot {
            Slot::Used(node) => Some(node),
            Slot::Free { .. } => None,
        })
    }

    fn has_nodes(&self) -> bool {
        self.nodes().next().is_some()
    }

    fn release_name(&mut self, name: NameSlice) {
        self.names.release(name);
        if self.names.has_many_gaps() {
            self.names.compact(self.slots.iter_mut().filter_map(|slot| match slot {
                Slot::Used(node) => Some(&mut node.name),
                Slot::Free { .. } => None,
            }));
        }
    }

    fn check_invariants(&self) {
        let name_bytes: usize = self.nodes().map(|node| node.name.len()).sum();
        assert_eq!(name_bytes, self.names.used_len(), "gaps are counted");
        assert!(!self.names.has_many_gaps(), "names are compacted");
    }
}

#[derive(Clone, Debug)]
enum Slot {
    Used(Node),
    Free { next: Option<NodeId> },
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    parent: NodeId,
    name: NameSlice,
    pub(super) status: Status,
    // <llm-prose>
    /// Holds the path's metadata, or its last metadata before deletion for a tombstone.
    ///
    /// This is valid only when `status` is `Present` (other than `Present::StatFailed`)
    /// or has `LastKnown::Stat`.
    // </llm-prose>
    pub(super) stat: PackedStat,
    pub(super) history: History,
    // <llm-prose>
    /// This must stay fixed after creation, because `Store` keeps data such as
    /// `present_len` that depends on it.
    // </llm-prose>
    pub(super) visibility: Visibility,
}

impl Node {
    fn new(parent: NodeId, name: NameSlice, visibility: Visibility) -> Self {
        Self {
            parent,
            name,
            status: Status::Listed,
            stat: PackedStat::UNUSED,
            history: History { created: Tick(0), changed: Tick(0) },
            visibility,
        }
    }

    pub(super) fn is_reportable(&self) -> bool {
        let is_recorded =
            self.status.tombstone().is_some() || self.status.present().is_some();
        is_recorded && !self.visibility.is_hidden()
    }
}

// <llm-prose>
/// The sort key for `Store::by_name`. Keeping these fields in this order groups each
/// directory's nodes together with its _listed_ ones first.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key<'a> {
    pub(super) parent: NodeId,
    pub(super) section: Section,
    pub(super) name: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Section {
    Listed,
    Unlisted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    // <llm-prose>
    /// This path isn't listed and has no tombstone, but we keep it because a path below
    /// it has a tombstone.
    // </llm-prose>
    Structural,
    // <llm-prose>
    /// A _tombstone_. The file may still exist, because paths below a directory that
    /// becomes unreadable are also removed.
    // </llm-prose>
    Deleted(LastKnown),
    // <llm-prose>
    /// `Store::list` added this name, but `Store::put` hasn't recorded a state yet. The
    /// root starts out in this status too.
    // </llm-prose>
    Listed,
    // <llm-prose>
    /// A `Listed` path that also has a tombstone, which `Store::put` drops.
    // </llm-prose>
    ListedAgain(LastKnown),
    Present(Present),
}

impl Status {
    pub(super) fn section(self) -> Section {
        match self {
            Self::Structural | Self::Deleted(_) => Section::Unlisted,
            Self::Listed | Self::ListedAgain(_) | Self::Present(_) => Section::Listed,
        }
    }

    pub(super) fn tombstone(self) -> Option<LastKnown> {
        match self {
            Self::Deleted(last_known) | Self::ListedAgain(last_known) => Some(last_known),
            Self::Structural | Self::Listed | Self::Present(_) => None,
        }
    }

    pub(super) fn present(self) -> Option<Present> {
        match self {
            Self::Present(present) => Some(present),
            Self::Structural | Self::Deleted(_) | Self::Listed | Self::ListedAgain(_) => {
                None
            }
        }
    }

    pub(super) fn is_dir(self) -> bool {
        match self {
            Self::Present(Present::Dir { .. } | Present::UnreadableDir { .. }) => true,
            Self::Present(Present::Leaf { .. } | Present::StatFailed)
            | Self::Structural
            | Self::Deleted(_)
            | Self::Listed
            | Self::ListedAgain(_) => false,
        }
    }

    pub(super) fn is_readable_dir(self) -> bool {
        match self {
            Self::Present(Present::Dir { .. }) => true,
            Self::Present(
                Present::Leaf { .. }
                | Present::UnreadableDir { .. }
                | Present::StatFailed,
            )
            | Self::Structural
            | Self::Deleted(_)
            | Self::Listed
            | Self::ListedAgain(_) => false,
        }
    }
}

// <llm-prose>
/// A tombstone gets `Nothing` if the last `Store::put` recorded `State::StatFailed`, even
/// when an earlier read succeeded.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LastKnown {
    Stat,
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Present {
    Leaf { is_racy: bool },
    Dir { is_racy: bool },
    UnreadableDir { is_racy: bool },
    StatFailed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_small() {
        let expected = if cfg!(windows) { 96 } else { 88 };
        assert_eq!(size_of::<Slot>(), expected);
    }

    #[test]
    fn slots_are_searched_only_after_one_was_freed() {
        let mut nodes = Nodes::new(Visibility::Reported);
        let mut add = |index: usize| {
            let name = Name::new(index.to_string().as_bytes()).expect("name is valid");
            nodes.add(NodeId::ROOT, &name, Visibility::Reported)
        };
        let ids: Vec<NodeId> = (0..40).map(&mut add).collect();
        for id in ids[..20].iter().chain(&ids[32..]) {
            nodes.free(*id);
        }
        let has_nodes: Vec<bool> =
            nodes.blocks.iter().map(|block| block.has_nodes()).collect();
        assert!(has_nodes.ends_with(&[true, false, false]), "{has_nodes:?}");
        let slots = nodes.slot_count();
        for _ in 0..3 {
            nodes.give_back_slots();
            assert_eq!(nodes.searches, 1);
        }
        assert_eq!(nodes.slot_count(), slots, "two blocks aren't enough");
        for id in &ids[20..32] {
            nodes.free(*id);
        }
        nodes.give_back_slots();
        assert_eq!(nodes.searches, 2);
        assert!(nodes.slot_count() < slots / 2, "the empty blocks are given back");
        nodes.check_invariants();
    }
}
