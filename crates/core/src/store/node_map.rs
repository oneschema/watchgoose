// SPDX-License-Identifier: MPL-2.0

use super::NodeId;
use std::{collections::BTreeMap, sync::Arc};

type Group<T> = BTreeMap<NodeId, T>;

// <llm-prose>
/// A sparse map for values few nodes have, split by ID group so mutating a clone copies
/// only that group's map.
// </llm-prose>
#[derive(Clone, Debug)]
pub(super) struct NodeMap<T> {
    groups: Arc<Vec<Option<Arc<Group<T>>>>>,
}

impl<T> NodeMap<T> {
    pub(super) fn get(&self, id: NodeId) -> Option<&T> {
        self.groups.get(id.group())?.as_ref()?.get(&id)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (NodeId, &T)> {
        let entries = self.groups.iter().flatten().flat_map(|group| group.iter());
        entries.map(|(id, value)| (*id, value))
    }

    #[cfg(test)]
    pub(super) fn group_count(&self) -> usize {
        self.groups.len()
    }

    pub(super) fn check_invariants(&self) {
        for (index, group) in self.groups.iter().enumerate() {
            let Some(group) = group else { continue };
            assert!(!group.is_empty(), "an empty group is dropped");
            let is_here = |id: &NodeId| id.group() == index;
            assert!(group.keys().all(is_here), "each ID is in its group");
        }
    }
}

impl<T: Clone> NodeMap<T> {
    pub(super) fn insert(&mut self, id: NodeId, value: T) {
        let index = id.group();
        let groups = Arc::make_mut(&mut self.groups);
        if groups.len() <= index {
            groups.resize(index + 1, None);
        }
        Arc::make_mut(groups[index].get_or_insert_default()).insert(id, value);
    }

    pub(super) fn set(&mut self, id: NodeId, value: Option<T>)
    where
        T: PartialEq,
    {
        if self.get(id) == value.as_ref() {
            return;
        }
        match value {
            Some(value) => self.insert(id, value),
            None => {
                self.remove(id);
            }
        }
    }

    pub(super) fn remove(&mut self, id: NodeId) -> Option<T> {
        // <llm-prose>
        // We check before `Arc::make_mut` so removing an absent ID avoids copying.
        // </llm-prose>
        self.get(id)?;
        let slot = &mut Arc::make_mut(&mut self.groups)[id.group()];
        let group = Arc::make_mut(slot.as_mut().expect("the value is in this group"));
        let value = group.remove(&id);
        if group.is_empty() {
            *slot = None;
        }
        value
    }
}

impl<T> Default for NodeMap<T> {
    fn default() -> Self {
        Self { groups: Arc::default() }
    }
}
