// SPDX-License-Identifier: MPL-2.0

use super::NodeId;
use std::{cmp::Ordering, slice, sync::Arc};

pub(super) const CHUNK_LEN: usize = if cfg!(test) { 4 } else { 512 };
const HALF_CHUNK: usize = CHUNK_LEN / 2;

// <llm-prose>
/// A copy-on-write sorted list of node IDs split into chunks.
///
/// The index doesn't store its sort key, so lookups and mutations take a comparator. Two
/// IDs must keep the same relative order while they're in the index.
///
/// No chunk is empty, and any two neighboring chunks together hold more than `HALF_CHUNK`
/// IDs.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub(super) struct NodeIndex {
    chunks: Arc<Vec<Chunk>>,
    len: usize,
}

impl NodeIndex {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn first(&self) -> Option<NodeId> {
        self.chunks.first().map(|chunk| chunk.first)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = NodeId> {
        self.chunks.iter().flat_map(|chunk| chunk.ids().iter().copied())
    }

    pub(super) fn find<F>(&self, mut cmp: F) -> Option<NodeId>
    where
        F: FnMut(NodeId) -> Ordering,
    {
        let position = self.first_where(|id| cmp(id) != Ordering::Less);
        self.get(position).filter(|id| cmp(*id) == Ordering::Equal)
    }

    pub(super) fn range<F>(&self, mut cmp: F) -> IndexRange<'_>
    where
        F: FnMut(NodeId) -> Ordering,
    {
        let start = self.first_where(|id| cmp(id) != Ordering::Less);
        let end = self.first_where_from(start, |id| cmp(id) == Ordering::Greater);
        IndexRange::new(&self.chunks, start, end)
    }

    pub(super) fn insert<F>(&mut self, id: NodeId, mut cmp: F) -> bool
    where
        F: FnMut(NodeId) -> Ordering,
    {
        let mut at = self.first_where(|other| cmp(other) != Ordering::Less);
        if self.get(at).is_some_and(|other| cmp(other) == Ordering::Equal) {
            return false;
        }
        self.len += 1;
        let chunks = Arc::make_mut(&mut self.chunks);
        if chunks.is_empty() {
            chunks.push(Chunk::new(&[id]));
            return true;
        }
        if chunks[at.chunk].len() == CHUNK_LEN {
            if at.offset == CHUNK_LEN {
                // <llm-prose>
                // Reusing the next chunk when it has room prevents descending inserts
                // between two chunks from creating a new chunk each time.
                // </llm-prose>
                at = Position { chunk: at.chunk + 1, offset: 0 };
                if chunks.get(at.chunk).is_none_or(|next| next.len() >= HALF_CHUNK) {
                    chunks.insert(at.chunk, Chunk::new(&[id]));
                    return true;
                }
            } else {
                let second_half = chunks[at.chunk].split_off_half();
                chunks.insert(at.chunk + 1, second_half);
                if at.offset > HALF_CHUNK {
                    at = Position { chunk: at.chunk + 1, offset: at.offset - HALF_CHUNK };
                }
            }
        }
        chunks[at.chunk].insert(at.offset, id);
        true
    }

    pub(super) fn remove<F>(&mut self, mut cmp: F) -> bool
    where
        F: FnMut(NodeId) -> Ordering,
    {
        let mut at = self.first_where(|id| cmp(id) != Ordering::Less);
        if self.get(at).is_none_or(|id| cmp(id) != Ordering::Equal) {
            return false;
        }
        self.len -= 1;
        let chunks = Arc::make_mut(&mut self.chunks);
        if at.offset == chunks[at.chunk].len() {
            at = Position { chunk: at.chunk + 1, offset: 0 };
        }
        if chunks[at.chunk].len() == 1 {
            chunks.remove(at.chunk);
            return true;
        }
        chunks[at.chunk].remove(at.offset);
        merge_with_next(chunks, at.chunk);
        if let Some(previous) = at.chunk.checked_sub(1) {
            merge_with_next(chunks, previous);
        }
        true
    }

    fn get(&self, position: Position) -> Option<NodeId> {
        let chunk = self.chunks.get(position.chunk)?;
        let next = || self.chunks.get(position.chunk + 1).map(|next| next.first);
        chunk.ids().get(position.offset).copied().or_else(next)
    }

    fn first_where<F>(&self, mut is_reached: F) -> Position
    where
        F: FnMut(NodeId) -> bool,
    {
        let later = self.chunks.partition_point(|chunk| !is_reached(chunk.first));
        let Some(chunk) = later.checked_sub(1) else {
            return Position { chunk: 0, offset: 0 };
        };
        let offset = self.chunks[chunk].ids().partition_point(|id| !is_reached(*id));
        Position { chunk, offset }
    }

    // <llm-prose>
    /// Most ranges are short, so we search near `start` first. The result must lie at or
    /// after `start`.
    // </llm-prose>
    fn first_where_from<F>(&self, start: Position, mut is_reached: F) -> Position
    where
        F: FnMut(NodeId) -> bool,
    {
        let Some(chunk) = self.chunks.get(start.chunk) else { return start };
        let rest = &chunk.ids()[start.offset..];
        let mut step = 8;
        while step < rest.len() && !is_reached(rest[step]) {
            step *= 2;
        }
        if step < rest.len() {
            let len = rest[..step].partition_point(|id| !is_reached(*id));
            return Position { chunk: start.chunk, offset: start.offset + len };
        }
        self.first_where(is_reached)
    }

    #[cfg(test)]
    pub(super) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub(super) fn check_invariants(&self) {
        for chunk in self.chunks.iter() {
            assert_eq!(chunk.ids().first(), Some(&chunk.first), "no chunk is empty");
        }
        for pair in self.chunks.windows(2) {
            let len = pair[0].len() + pair[1].len();
            assert!(len > HALF_CHUNK, "neighbors with {len} IDs are merged");
        }
        assert_eq!(self.iter().count(), self.len, "IDs are counted");
    }
}

// <llm-prose>
/// `offset` can equal the chunk's length, which is equivalent to offset 0 of the next
/// chunk.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
struct Position {
    chunk: usize,
    offset: usize,
}

#[derive(Clone, Debug)]
struct Chunk {
    // <llm-prose>
    /// This duplicates the chunk's first ID so searches don't have to load every chunk.
    // </llm-prose>
    first: NodeId,
    ids: Arc<ChunkIds>,
}

impl Chunk {
    fn new(ids: &[NodeId]) -> Self {
        let mut slots = [NodeId::ROOT; CHUNK_LEN];
        slots[..ids.len()].copy_from_slice(ids);
        Self { first: ids[0], ids: Arc::new(ChunkIds { slots, len: ids.len() }) }
    }

    fn ids(&self) -> &[NodeId] {
        &self.ids.slots[..self.ids.len]
    }

    fn len(&self) -> usize {
        self.ids.len
    }

    fn insert(&mut self, offset: usize, id: NodeId) {
        let ids = Arc::make_mut(&mut self.ids);
        ids.slots.copy_within(offset..ids.len, offset + 1);
        ids.slots[offset] = id;
        ids.len += 1;
        self.first = ids.slots[0];
    }

    fn remove(&mut self, offset: usize) {
        assert!(self.len() > 1, "a chunk isn't left empty");
        let ids = Arc::make_mut(&mut self.ids);
        ids.slots.copy_within(offset + 1..ids.len, offset);
        ids.len -= 1;
        self.first = ids.slots[0];
    }

    fn split_off_half(&mut self) -> Self {
        let second_half = Self::new(&self.ids()[HALF_CHUNK..]);
        Arc::make_mut(&mut self.ids).len = HALF_CHUNK;
        second_half
    }

    fn append(&mut self, other: &Self) {
        let ids = Arc::make_mut(&mut self.ids);
        let len = ids.len + other.len();
        ids.slots[ids.len..len].copy_from_slice(other.ids());
        ids.len = len;
    }
}

#[derive(Clone, Debug)]
struct ChunkIds {
    slots: [NodeId; CHUNK_LEN],
    len: usize,
}

fn merge_with_next(chunks: &mut Vec<Chunk>, index: usize) {
    let is_small = chunks
        .get(index + 1)
        .is_some_and(|next| chunks[index].len() + next.len() <= HALF_CHUNK);
    if is_small {
        let next = chunks.remove(index + 1);
        chunks[index].append(&next);
    }
}

#[derive(Clone, Debug)]
pub(super) struct IndexRange<'a> {
    current: slice::Iter<'a, NodeId>,
    whole_chunks: slice::Iter<'a, Chunk>,
    last: slice::Iter<'a, NodeId>,
}

impl<'a> IndexRange<'a> {
    fn new(chunks: &'a [Chunk], start: Position, end: Position) -> Self {
        if start.chunk == end.chunk {
            let ids = chunks.get(start.chunk).map_or(&[][..], Chunk::ids);
            return Self {
                current: ids[start.offset..end.offset].iter(),
                whole_chunks: [].iter(),
                last: [].iter(),
            };
        }
        Self {
            current: chunks[start.chunk].ids()[start.offset..].iter(),
            whole_chunks: chunks[start.chunk + 1..end.chunk].iter(),
            last: chunks[end.chunk].ids()[..end.offset].iter(),
        }
    }
}

impl Iterator for IndexRange<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        loop {
            if let Some(id) = self.current.next() {
                return Some(*id);
            }
            match self.whole_chunks.next() {
                Some(chunk) => self.current = chunk.ids().iter(),
                None => return self.last.next().copied(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};
    use std::collections::BTreeSet;

    const MAX_ID: usize = 40;

    #[hegel::composite]
    fn ids(tc: &TestCase) -> NodeId {
        NodeId::from_index(tc.draw(gs::integers::<usize>().max_value(MAX_ID)))
    }

    #[hegel::test(test_cases = 5_000)]
    fn matches_a_sorted_set(tc: TestCase) {
        let mut index = NodeIndex::default();
        let mut set = BTreeSet::new();
        let mut snapshots = Vec::new();
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(100)) {
            let id = tc.draw(ids());
            match tc.draw(gs::integers::<u8>().max_value(9)) {
                0..=4 => {
                    let is_new = index.insert(id, |other| other.cmp(&id));
                    assert_eq!(is_new, set.insert(id));
                }
                5..=7 => {
                    let was_there = index.remove(|other| other.cmp(&id));
                    assert_eq!(was_there, set.remove(&id));
                }
                8 => {
                    let end = tc.draw(ids()).max(id);
                    let range = index.range(|other| {
                        if other < id {
                            Ordering::Less
                        } else if other < end {
                            Ordering::Equal
                        } else {
                            Ordering::Greater
                        }
                    });
                    assert!(range.eq(set.range(id..end).copied()), "{id:?}..{end:?}");
                }
                _ => snapshots.push((index.clone(), set.clone())),
            }
            assert_eq!(index.find(|other| other.cmp(&id)), set.get(&id).copied());
            check(&index, &set);
        }
        for (index, set) in &snapshots {
            check(index, set);
        }
    }

    fn check(index: &NodeIndex, set: &BTreeSet<NodeId>) {
        index.check_invariants();
        assert!(index.iter().eq(set.iter().copied()));
        assert_eq!(index.len(), set.len());
        assert_eq!(index.first(), set.first().copied());
    }

    const LEN: usize = 1_000;

    #[test]
    fn ascending_ids_fill_every_chunk() {
        let mut index = NodeIndex::default();
        for id in (0..LEN).map(NodeId::from_index) {
            assert!(index.insert(id, |other| other.cmp(&id)));
        }
        assert_eq!(index.chunk_count(), LEN.div_ceil(CHUNK_LEN));
    }

    #[test]
    fn neighboring_chunks_are_merged_in_any_order() {
        let ascending = Vec::from_iter((0..LEN).map(NodeId::from_index));
        let descending = Vec::from_iter(ascending.iter().rev().copied());
        let (odd, even): (Vec<NodeId>, Vec<NodeId>) =
            ascending.iter().partition(|id| id.index() % 2 == 1);
        let interleaved = [even, odd].concat();
        let orders = [&ascending, &descending, &interleaved];
        for inserted in orders {
            for removed in orders {
                let mut index = NodeIndex::default();
                for id in inserted {
                    assert!(index.insert(*id, |other| other.cmp(id)));
                    index.check_invariants();
                }
                for id in removed {
                    assert!(index.remove(|other| other.cmp(id)));
                    index.check_invariants();
                }
                assert_eq!(index.chunk_count(), 0);
            }
        }
    }
}
