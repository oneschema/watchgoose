// SPDX-License-Identifier: MPL-2.0

use crate::{
    path::{Name, RelPath, SpellingKey},
    store::{NodeId, Store},
};
use std::collections::HashMap;

#[derive(Debug, Default)]
pub(super) struct SpellingIndex(HashMap<RelPath, HashMap<SpellingKey, Vec<Name>>>);

impl SpellingIndex {
    // <llm-prose>
    // `path` mustn't be the root.
    // </llm-prose>
    pub(super) fn find(&mut self, store: &Store, path: &RelPath) -> Spelled {
        let mut dirs = vec![NodeId::ROOT];
        let names: Vec<Name> = path.names().collect();
        for (index, name) in names.iter().enumerate() {
            let next: Vec<NodeId> =
                dirs.iter().flat_map(|dir| self.find_in(store, *dir, name)).collect();
            if next.is_empty() || index + 1 == names.len() {
                let rest_in = |dir: &NodeId| {
                    let rest = names[index..].iter();
                    rest.fold(store.path_of(*dir), |dir, name| dir.join(name))
                };
                return Spelled {
                    listed: next.iter().map(|id| store.path_of(*id)).collect(),
                    in_known_dirs: dirs.iter().map(rest_in).collect(),
                };
            }
            dirs = next;
        }
        unreachable!("the root is always listed")
    }

    pub(super) fn find_in(
        &mut self,
        store: &Store,
        dir: NodeId,
        name: &Name,
    ) -> Vec<NodeId> {
        // <llm-prose>
        // A volume that equates two spellings can hold only one of them per directory,
        // and on other volumes the exact name is the one meant.
        // </llm-prose>
        if let Some(exact) = store.listed_in(dir, name) {
            return vec![exact];
        }
        // <llm-prose>
        // `examine_dir` drops the directory's entry when names are added, and removed
        // names are filtered out below.
        // </llm-prose>
        let by_key = self.0.entry(store.path_of(dir)).or_insert_with(|| {
            let mut by_key: HashMap<SpellingKey, Vec<Name>> = HashMap::new();
            for name in store.names_in(dir) {
                by_key.entry(name.spelling_key()).or_default().push(name);
            }
            by_key
        });
        let matching = by_key.get(&name.spelling_key()).into_iter().flatten();
        matching.filter_map(|name| store.listed_in(dir, name)).collect()
    }

    pub(super) fn forget(&mut self, dir: &RelPath) {
        self.0.remove(dir);
    }
}

// <llm-prose>
/// Possible spellings of a path in the view. For example, FSEvents can report
/// `SRC/readme` when the view has `src/README`.
// </llm-prose>
#[derive(Debug)]
pub(super) struct Spelled {
    pub(super) listed: Vec<RelPath>,
    // <llm-prose>
    /// One path per matching directory, with its leading directories spelled as in the
    /// view and the rest unchanged, such as `src/readme`.
    // </llm-prose>
    pub(super) in_known_dirs: Vec<RelPath>,
}
