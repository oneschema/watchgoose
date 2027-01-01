// SPDX-License-Identifier: MPL-2.0

use super::{Engine, EngineMistake, sync::Pass};
use crate::{
    path::{Name, RelPath},
    platform::{ChangedDirs, ChangedFiles, Listed, Platform, Scope},
    stat::{FileId, FileKind},
    store::{DirsVersion, Evidence, NodeId, Store},
};
use std::collections::{BTreeMap, BTreeSet};

impl<P: Platform> Engine<P> {
    pub(super) fn peek_changed_dirs(&mut self, store: &Store) -> bool {
        // <llm-prose>
        // Building `dir_ids` scans the whole view, so we leave that to the sync. The
        // platform holds onto its changes until then.
        // </llm-prose>
        let keeps_old_ids =
            self.changed_dirs.dir_ids.is_some() && self.makes(EngineMistake::KeepsDirIds);
        if !self.changed_dirs.has_current_ids(store) && !keeps_old_ids {
            return true;
        }
        self.changed_dirs.take_parts(&mut self.platform, self.limits.changed_ids)
    }

    // <llm-prose>
    /// Call this before the sync reads the tree, while `store` still holds the view from
    /// the last sync.
    // </llm-prose>
    pub(super) fn note_changed_dirs(&mut self, store: &Store) {
        if self.platform.has_changed_dirs() {
            self.changed_dirs.refresh(store);
            self.changed_dirs.take_parts(&mut self.platform, self.limits.changed_ids);
        }
        let most =
            if self.makes(EngineMistake::HintsOneChangedDir) { 1 } else { usize::MAX };
        for path in self.changed_dirs.paths(store).into_iter().take(most) {
            self.pending.add(path, Scope::Listing, Evidence::Look);
        }
        self.limit_hints(store);
    }

    // <llm-prose>
    /// Files the platform reported as changed here count as changed. For a directory
    /// among them, we read only its own state, not everything below it.
    // </llm-prose>
    pub(super) fn add_changed_files(
        &self,
        pass: &mut Pass<P::Root>,
        store: &Store,
        path: &RelPath,
        node: NodeId,
        listed: &Listed,
        scope: Scope,
    ) -> Scope {
        if !pass.used_changes.insert(path.clone()) {
            return scope;
        }
        for name in self.changed_files(&pass.changes, listed) {
            let is_dir = store
                .listed_in(node, name)
                .and_then(|child| store.state(child))
                .and_then(|state| state.stat().map(|stat| stat.kind == FileKind::Dir));
            let (scope, evidence) = match is_dir {
                Some(true) if self.makes(EngineMistake::RecordsSkipDirs) => continue,
                Some(true) => (Scope::Stat, Evidence::Look),
                Some(false) | None => (Scope::Listing, Evidence::Names),
            };
            pass.work.add(path.join(name), scope, evidence);
        }
        if pass.changes.has_lost_track && !self.makes(EngineMistake::ListsAfterLoss) {
            scope.max(Scope::Shallow)
        } else {
            scope
        }
    }

    // <llm-prose>
    /// More records must never hide a file that a record named, so if the IDs were
    /// dropped or the listing has none, we return every name.
    // </llm-prose>
    fn changed_files<'a>(
        &self,
        changes: &KeptChanges,
        listed: &'a Listed,
    ) -> Vec<&'a Name> {
        let every_name = || listed.names.iter().collect();
        match changes.dirs.get(&listed.stat.id) {
            None => Vec::new(),
            Some(ChangedFiles::Many) if self.makes(EngineMistake::ListsManyFiles) => {
                Vec::new()
            }
            Some(ChangedFiles::Many) => every_name(),
            Some(ChangedFiles::Ids(named))
                if !named.is_empty()
                    && listed.ids.is_empty()
                    && !self.makes(EngineMistake::NeedsListedIds) =>
            {
                every_name()
            }
            Some(ChangedFiles::Ids(_)) if self.makes(EngineMistake::RecordsOnlyList) => {
                Vec::new()
            }
            Some(ChangedFiles::Ids(named)) => {
                let named = listed.ids.iter().filter(|(_, id)| named.contains(id));
                named.map(|(name, _)| name).collect()
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChangedDirsInView {
    // <llm-prose>
    /// The IDs and `NodeId`s stay current while the store keeps this
    /// `Store::dirs_version`. Two directories can share a `FileId`, for example when a
    /// mount point appears twice, so we store pairs instead of a map.
    // </llm-prose>
    pub(super) dir_ids: Option<(DirsVersion, BTreeSet<(FileId, NodeId)>)>,
    pub(super) kept: KeptChanges,
}

impl ChangedDirsInView {
    fn has_current_ids(&self, store: &Store) -> bool {
        self.dir_ids.as_ref().is_some_and(|(version, _)| *version == store.dirs_version())
    }

    pub(super) fn refresh(&mut self, store: &Store) {
        if !self.has_current_ids(store) {
            self.dir_ids = Some((store.dirs_version(), store.dir_nodes().collect()));
        }
    }

    // <llm-prose>
    /// `dir_ids` must be current before calling this.
    ///
    /// We can drop a directory that isn't in `dir_ids` because, if it is new, its
    /// creation has a record under its parent, and so on up to a directory in the view.
    /// Listing that directory leads to everything below it.
    // </llm-prose>
    fn take_parts<P: Platform>(&mut self, platform: &mut P, most_ids: usize) -> bool {
        let mut has_ours = false;
        while let Some(mut part) = platform.next_changed_dirs() {
            has_ours |= match &mut part {
                ChangedDirs::Ids(dirs) => {
                    dirs.retain(|dir, _| self.nodes_with_id(*dir).next().is_some());
                    !dirs.is_empty()
                }
                ChangedDirs::All => true,
            };
            self.kept.add(part, most_ids);
        }
        has_ours
    }

    fn paths(&mut self, store: &Store) -> Vec<RelPath> {
        if self.kept.has_lost_track {
            // <llm-prose>
            // A file's content change may have had an event with a wrong path, so
            // `examine_dir` must look at every file.
            // </llm-prose>
            store.dirs().map(|(path, _)| path).collect()
        } else if self.kept.dirs.is_empty() {
            Vec::new()
        } else {
            self.refresh(store);
            let nodes = self.kept.dirs.keys().flat_map(|id| self.nodes_with_id(*id));
            nodes.map(|node| store.path_of(node)).collect()
        }
    }

    fn nodes_with_id(&self, id: FileId) -> impl Iterator<Item = NodeId> {
        let (_, dir_ids) = self.dir_ids.as_ref().expect("the caller made the set");
        dir_ids.range((id, NodeId::FIRST)..=(id, NodeId::LAST)).map(|(_, node)| *node)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct KeptChanges {
    pub(super) dirs: BTreeMap<FileId, ChangedFiles>,
    pub(super) id_count: usize,
    pub(super) has_lost_track: bool,
}

impl KeptChanges {
    // <llm-prose>
    /// Each ID takes 16 bytes, and a build can write many files before the next sync
    /// succeeds. If adding a directory's IDs takes the total over `most_ids`, that
    /// directory drops all of its IDs and becomes `ChangedFiles::Many`, so the sync looks
    /// at every file in it.
    // </llm-prose>
    pub(super) fn add(&mut self, part: ChangedDirs, most_ids: usize) {
        let dirs = match part {
            ChangedDirs::Ids(dirs) => dirs,
            ChangedDirs::All => {
                self.has_lost_track = true;
                return;
            }
        };
        for (dir, files) in dirs {
            let kept = self.dirs.entry(dir).or_insert_with(ChangedFiles::none);
            let before = kept.ids();
            kept.merge(files);
            self.id_count = self.id_count - before + kept.ids();
            if self.id_count > most_ids {
                self.id_count -= kept.ids();
                *kept = ChangedFiles::Many;
            }
        }
    }

    pub(super) fn append(&mut self, other: Self, most_ids: usize) {
        self.has_lost_track |= other.has_lost_track;
        self.add(ChangedDirs::Ids(other.dirs), most_ids);
    }
}
