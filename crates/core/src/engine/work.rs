// SPDX-License-Identifier: MPL-2.0

use crate::{
    path::RelPath,
    platform::{Hint, Scope},
    store::{Evidence, Store},
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub(super) struct WorkList(pub(super) BTreeMap<RelPath, Work>);

impl WorkList {
    pub(super) fn add_hints<I: IntoIterator<Item = Hint>>(
        &mut self,
        hints: I,
        store: &Store,
    ) {
        // <llm-prose>
        // FSEvents reports events inside unopened directories, such as thousands of files
        // in a build directory, so we collapse them into one hint for that directory.
        // </llm-prose>
        let mut last_opened = None;
        for Hint { path, scope, evidence } in hints {
            let dir = path.parent();
            let is_opened = dir == last_opened || last_opened.as_ref() == Some(&path);
            if !is_opened {
                if let Some(unopened) = store.unopened_above(&path) {
                    self.add(unopened, Scope::Listing, Evidence::Look);
                    continue;
                }
                last_opened = dir;
            }
            self.add(path, scope, evidence);
        }
    }

    pub(super) fn append(&mut self, other: Self) {
        for (path, Work { scope, evidence }) in other.0 {
            self.add(path, scope, evidence);
        }
    }

    // <llm-prose>
    // Merging `Stat` with `Listing` means a directory whose metadata changed won't have
    // its children statted. That is safe because with events, a changed file has its own
    // event, and without events, `examine_dir` stats the children.
    // </llm-prose>
    pub(super) fn add(&mut self, path: RelPath, scope: Scope, evidence: Evidence) {
        let work = Work { scope, evidence };
        self.0.entry(path).and_modify(|old| old.merge(work)).or_insert(work);
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Work {
    pub(super) scope: Scope,
    pub(super) evidence: Evidence,
}

impl Work {
    pub(super) fn merge(&mut self, other: Self) {
        self.scope = self.scope.max(other.scope);
        self.evidence = self.evidence.max(other.evidence);
    }

    pub(super) fn covers(self, other: Self) -> bool {
        other.scope <= self.scope && other.evidence <= self.evidence
    }
}
