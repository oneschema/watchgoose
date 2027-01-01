// SPDX-License-Identifier: MPL-2.0

use super::{Engine, RootUnavailable, sync::Pass, work::Work};
use crate::{
    errno::ErrnoKind,
    path::{Name, RelPath},
    platform::{Listed, ListedId, Platform, Scope},
    store::{Evidence, NodeId, Store},
};
use std::collections::{BTreeMap, BTreeSet};

impl<P: Platform> Engine<P> {
    // <llm-prose>
    // The view lacks `path`, and one of its names may not appear in any listing, such as
    // a short name on Windows.
    // </llm-prose>
    pub(super) fn examine_unlisted(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &mut Store,
        path: RelPath,
        work: Work,
    ) -> Result<(), RootUnavailable> {
        let mut dir = RelPath::root();
        let mut names = path.names();
        let (unlisted, name) = loop {
            let name = names.next().expect("the view lacks a name of the path");
            let next = dir.join(&name);
            if pass.find(store, &next).is_none() {
                break (next, name);
            }
            dir = next;
        };
        let rest = names.fold(RelPath::root(), |rest, name| rest.join(&name));
        let every_name = (dir.clone(), rest.clone());
        let given = pass.unlisted.every_name.get(&every_name);
        if given.is_some_and(|given| given.covers(work)) {
            return Ok(());
        }
        let pass_on = |pass: &mut Pass<P::Root>, real: &[RelPath]| {
            for real in real {
                pass.work.add(real.join_path(&rest), work.scope, work.evidence);
            }
        };
        // <llm-prose>
        // We reuse a cached alias only while the view still has its real names.
        // Otherwise, two names changing during the sync could bounce a hint back and
        // forth forever.
        // </llm-prose>
        if let Some(real) = pass.unlisted.aliases.get(&unlisted).cloned()
            && real.iter().all(|real| pass.find(store, real).is_some())
        {
            pass_on(pass, &real);
            return Ok(());
        }
        if !pass.listed.contains(&dir) {
            // <llm-prose>
            // `dir` sorts before `path`, so it is listed before `path` runs again. We
            // retry `path` only once so an unlistable directory can't loop forever. If
            // `dir` is the root, this sync fails, so we save the hint for the next one.
            // </llm-prose>
            let is_root = dir.is_root();
            pass.work.add(dir, Scope::Listing, Evidence::Look);
            if pass.unlisted.retried.insert(path.clone()) {
                pass.work.add(path, work.scope, work.evidence);
            } else if is_root {
                self.pending.add(path, work.scope, work.evidence);
            }
            return Ok(());
        }
        let node = pass.find(store, &dir).expect("the view has the directory");
        let Some(real) = self.real_names(pass, store, node, &dir, &name) else {
            // <llm-prose>
            // Either the directory's listing already handled this, or the removal has an
            // event for the next sync.
            // </llm-prose>
            pass.unlisted.aliases.insert(unlisted, Vec::new());
            return Ok(());
        };
        let view_has_all = real.iter().all(|real| pass.find(store, real).is_some());
        if !view_has_all {
            // <llm-prose>
            // The directory changed after we listed it, so we list it again.
            // `MOST_RELISTS` prevents a program that repeatedly renames files there from
            // keeping the sync busy.
            // </llm-prose>
            let relists = pass.unlisted.relists.entry(dir.clone()).or_default();
            if *relists < MOST_RELISTS {
                *relists += 1;
                pass.work.add(dir, Scope::Listing, Evidence::Look);
                pass.work.add(path, work.scope, work.evidence);
                return Ok(());
            }
        }
        if real.is_empty() || !view_has_all {
            // <llm-prose>
            // Any child of `dir` can be the real name, so each gets the hint.
            // `every_name` caches that so later matching hints don't repeat this work.
            // </llm-prose>
            let given = pass.unlisted.every_name.entry(every_name).or_insert(work);
            given.merge(work);
            let given = *given;
            for child in store.children(node) {
                let below = store.path_of(child).join_path(&rest);
                pass.work.add(below, given.scope, given.evidence);
            }
            pass.work.add(dir, Scope::Listing, Evidence::Look);
            return Ok(());
        }
        pass_on(pass, &real);
        pass.unlisted.aliases.insert(unlisted, real);
        Ok(())
    }

    // <llm-prose>
    // Finds the file that `name` leads to in `dir` (even if `name` itself isn't in any
    // listing) and returns the paths in `dir` under which that same file is listed. There
    // can be several, such as hard links. An empty list means a file is there whose
    // listed names can't be found, and `None` means nothing is there.
    // </llm-prose>
    fn real_names(
        &mut self,
        pass: &mut Pass<P::Root>,
        store: &Store,
        node: NodeId,
        dir: &RelPath,
        name: &Name,
    ) -> Option<Vec<RelPath>> {
        let looked = self.platform.stat(&mut pass.root, &dir.join(name));
        self.note_own_hints(store);
        let id = match looked {
            Ok(looked) => ListedId::of(looked.stat.id),
            Err(error) if error.kind() == ErrnoKind::Gone => return None,
            Err(_) => return Some(Vec::new()),
        };
        let listed = self.platform.list(&mut pass.root, dir, self.full_crawls);
        self.note_own_hints(store);
        let Ok(Listed { ids, .. }) = listed else { return Some(Vec::new()) };
        if !ids.is_empty() {
            let same = ids.iter().filter(|(_, listed)| **listed == id);
            return Some(same.map(|(name, _)| dir.join(name)).collect());
        }
        // <llm-prose>
        // Matching `SpellingKey`s are only candidates, because `f~1` can be one file's
        // short name while another file is named `f~①`.
        // </llm-prose>
        let mut real = Vec::new();
        for candidate in pass.spellings.find_in(store, node, name) {
            let candidate = store.path_of(candidate);
            let looked = self.platform.stat(&mut pass.root, &candidate);
            self.note_own_hints(store);
            if looked.is_ok_and(|looked| ListedId::of(looked.stat.id) == id) {
                real.push(candidate);
            }
        }
        Some(real)
    }
}

#[derive(Debug, Default)]
pub(super) struct UnlistedNames {
    retried: BTreeSet<RelPath>,
    relists: BTreeMap<RelPath, u32>,
    every_name: BTreeMap<(RelPath, RelPath), Work>,
    aliases: BTreeMap<RelPath, Vec<RelPath>>,
}

const MOST_RELISTS: u32 = 3;
