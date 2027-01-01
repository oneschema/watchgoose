// SPDX-License-Identifier: MPL-2.0

use super::{
    NodeId, Store,
    imp::NODES_PER_GROUP,
    nodes::{LastKnown, Present, Section, Status},
};
use crate::stat::FileKind;
use std::collections::BTreeSet;

impl Store {
    // <llm-prose>
    /// Panics if the store is inconsistent, or if a listed path other than the root has
    /// no state.
    ///
    /// Call this only between syncs, because paths without a state are normal during a
    /// sync. It's meant for tests.
    // </llm-prose>
    pub fn check_invariants(&self) {
        self.check_consistency();
        for (id, node) in self.nodes.iter() {
            match node.status {
                Status::Present(_) | Status::Deleted(_) | Status::Structural => {}
                Status::Listed | Status::ListedAgain(_) => {
                    let path = self.path_of(id);
                    assert!(path.is_root(), "somebody looked at {path:?}");
                }
            }
        }
    }

    pub(super) fn check_consistency(&self) {
        self.nodes.check_invariants();
        self.by_name.check_invariants();
        self.tombstones.check_invariants();
        self.metadata.check_invariants();
        self.unreadable.check_invariants();
        self.deleted_at.check_invariants();
        self.earlier.check_invariants();
        self.doubts.check_invariants();
        let mut indexed = 0;
        let mut last = None;
        for id in self.by_name.iter() {
            let key = self.nodes.key(id);
            assert!(last < Some(key), "{key:?} is in order");
            last = Some(key);
            indexed += 1;
        }
        assert_eq!(indexed, self.nodes.iter().count() - 1, "all but the root are here");

        let mut reached = BTreeSet::new();
        let mut pending = vec![NodeId::ROOT];
        while let Some(id) = pending.pop() {
            assert!(reached.insert(id), "{id:?} has one parent");
            pending.extend(self.all_children(id));
        }

        let mut present_len = 0;
        let mut dirs_len = 0;
        let mut tombstones = BTreeSet::new();
        let mut unreadable = BTreeSet::new();
        let mut many_links = BTreeSet::new();
        let mut with_stat = BTreeSet::new();
        for (id, node) in self.nodes.iter() {
            let path = self.path_of(id);
            assert!(reached.contains(&id), "{path:?} is below the root");
            let found = match node.status.section() {
                Section::Listed => self.listed(&path),
                Section::Unlisted => self.find(self.nodes.key(id)),
            };
            assert_eq!(found, Some(id), "{path:?} is found");

            let has_stat = match node.status {
                Status::Present(present) => {
                    present_len += usize::from(!node.visibility.is_hidden());
                    match present {
                        Present::Leaf { .. } | Present::Dir { .. } => true,
                        Present::UnreadableDir { .. } => {
                            unreadable.insert(id);
                            true
                        }
                        Present::StatFailed => {
                            unreadable.insert(id);
                            false
                        }
                    }
                }
                Status::Deleted(last_known) | Status::ListedAgain(last_known) => {
                    tombstones.insert(self.nodes.tombstone_key(id));
                    match last_known {
                        LastKnown::Stat => true,
                        LastKnown::Nothing => false,
                    }
                }
                Status::Structural => {
                    let has_children = self.all_children(id).next().is_some();
                    assert!(has_children, "{path:?} is still needed");
                    false
                }
                Status::Listed => false,
            };
            if node.status.is_dir() {
                dirs_len += usize::from(!node.visibility.is_hidden());
            }
            if has_stat {
                with_stat.insert(id);
                if node.stat.has_many_links() {
                    many_links.insert(id);
                }
            }
            match node.status.present() {
                Some(Present::Dir { .. } | Present::UnreadableDir { .. }) => {
                    assert_eq!(
                        node.stat.kind(),
                        FileKind::Dir,
                        "{path:?} is a directory"
                    );
                }
                Some(Present::Leaf { .. }) => {
                    assert_ne!(node.stat.kind(), FileKind::Dir, "{path:?} is a leaf");
                }
                Some(Present::StatFailed) | None => {}
            }
            let has_history =
                node.status.present().is_some() || node.status.tombstone().is_some();
            if let Some(earlier) = self.earlier.get(id) {
                assert!(
                    has_history && !node.visibility.is_hidden(),
                    "{path:?} is reported"
                );
                assert!(
                    earlier.changed <= node.history.changed,
                    "{path:?} changed again"
                );
            }
            if let Some(heard) = self.doubts.get(id) {
                assert!(node.status.present().is_some(), "{path:?} exists");
                assert!(self.is_heard_of(id), "{path:?} is reported");
                assert!(*heard < node.history.changed, "{path:?} changed again");
            }
            if let Some(deleted_at) = self.deleted_at.get(id) {
                assert!(node.status.tombstone().is_some(), "{path:?} is deleted");
                assert!(
                    *deleted_at <= node.history.changed,
                    "{path:?} was deleted first"
                );
            }
            if node.visibility.is_hidden() {
                assert_eq!(node.status.tombstone(), None, "{path:?} has no tombstone");
            } else if has_history {
                let changed = node.history.changed;
                assert!(node.history.created <= changed, "{path:?} was created first");
                assert!(changed <= self.last_change, "{path:?} isn't newer");
                let newest = self.newest[id.group()];
                assert!(changed <= newest, "{path:?} is found by its tick");
            }
            if let Some(parent) = self.nodes.parent(id)
                && node.status.section() == Section::Listed
            {
                let is_readable = self.nodes.get(parent).status.is_readable_dir();
                assert!(is_readable, "{path:?} is in a readable directory");
            }
        }
        assert_eq!(present_len, self.present_len, "present paths are counted");
        assert_eq!(dirs_len, self.dirs_len, "directories are counted");
        let ordered = self.tombstones.iter().map(|id| self.nodes.tombstone_key(id));
        assert!(ordered.eq(tombstones), "tombstones are in order");
        let earlier = self.earlier.iter().map(|(id, _)| id);
        let doubts = self.doubts.iter().map(|(id, _)| id);
        let deleted = self.deleted_at.iter().map(|(id, _)| id);
        let mut kept = earlier.chain(doubts).chain(deleted);
        assert!(kept.all(|id| reached.contains(&id)), "freed nodes keep nothing");
        let errors = self.unreadable.iter().map(|(id, _)| id);
        assert!(errors.eq(unreadable), "errors are recorded");
        assert!(
            many_links.into_iter().eq(self.metadata.nodes_with_many_links()),
            "large link counts belong to a node"
        );
        assert!(
            self.metadata.nodes_with_high_inos().all(|id| with_stat.contains(&id)),
            "upper halves of file IDs belong to a node with metadata"
        );
        assert!(self.newest.len() <= self.nodes.slot_count().div_ceil(NODES_PER_GROUP));
        assert!(self.forgotten_at <= self.now());
        assert!(self.forgotten_through <= self.forgotten_at);
        assert!(self.last_change <= self.now());
        assert!(self.last_news <= self.now());
    }
}
