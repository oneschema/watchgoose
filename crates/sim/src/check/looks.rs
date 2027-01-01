// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::{
        Checker,
        observed::Observed,
        seen::{Seen, everything},
    },
    hidden::Hidden,
    platform::SimPlatform,
};
use std::collections::{BTreeMap, BTreeSet};
use watchgoose_core::{
    engine::SyncMode,
    path::RelPath,
    platform::{ChangedDirs, Scope},
    stat::{FileId, FileKind},
    store::{Evidence, State},
};

impl<P: SimPlatform> Checker<P> {
    pub(super) fn needs_reasons_to_look(&self, mode: SyncMode) -> bool {
        let is_ordinary = match mode {
            SyncMode::Normal | SyncMode::Events => self.engine.lost_events().is_none(),
            SyncMode::EventsOnly => true,
            SyncMode::Check | SyncMode::Crawl => false,
        };
        is_ordinary
            && !self.store.is_empty()
            && !self.engine.has_pending()
            && !self.world.borrow().has_faults()
    }

    // <llm-prose>
    /// A sync's work should grow with its hints and uncovered paths, not with the size of
    /// the tree.
    // </llm-prose>
    pub(super) fn check_looks(
        &self,
        before: &BTreeMap<RelPath, State>,
        own_looks: &BTreeSet<RelPath>,
        stats: u64,
        expected_stats: Option<u64>,
    ) -> Result<(), String> {
        if self.has_crawled() {
            return Ok(());
        }
        let Observed { hints, statted, listed, changed_dirs, short_named, .. } =
            self.engine.platform();
        let is_changed_dir = |path: &RelPath| {
            let id = before.get(path).and_then(|state| state.stat().map(|stat| stat.id));
            changed_dirs.iter().any(|dirs| match dirs {
                ChangedDirs::Ids(ids) => id.is_some_and(|id| ids.contains_key(&id)),
                ChangedDirs::All => true,
            })
        };
        let after = everything(&self.store);
        let seen_in = |tree: &BTreeMap<RelPath, State>, path: &RelPath| {
            tree.get(path).copied().map(Seen::new)
        };
        let has_changed = |path: &RelPath| seen_in(before, path) != seen_in(&after, path);
        // <llm-prose>
        // On a case-insensitive volume, a hint can name `README` when the view holds
        // `readme`. Because gander doesn't know whether a volume is case-sensitive, it
        // may look at either.
        // </llm-prose>
        let key = RelPath::spelling_key;
        let is_read_in_full = |path: &RelPath| {
            let is_replaced = |path: &RelPath| {
                let object = |seen: Option<Seen>| seen.map(|seen| seen.object());
                object(seen_in(before, path)) != object(seen_in(&after, path))
            };
            is_replaced(path)
                || path.ancestors().any(|dir| is_replaced(&dir))
                || hints.iter().any(|hint| {
                    (hint.scope >= Scope::Subtree || hint.evidence == Evidence::Event)
                        && key(path).starts_with(&key(&hint.path))
                })
        };
        let may_list = |path: &RelPath| {
            // <llm-prose>
            // Gander lists directories to find added or removed paths, so a reason to
            // look at a path missing from the old or new view allows listing its
            // ancestors.
            // </llm-prose>
            let decides_about = |other: &RelPath| {
                let is_known = before.contains_key(other) && after.contains_key(other);
                !is_known && key(other).starts_with(&key(path))
            };
            has_changed(path)
                || own_looks.iter().any(|own| key(own) == key(path))
                || is_read_in_full(path)
                || is_changed_dir(path)
                || short_named.contains(path)
                || hints.iter().any(|hint| {
                    (hint.path == *path && hint.scope >= Scope::Listing)
                        || decides_about(&hint.path)
                })
                || before
                    .keys()
                    .any(|other| statted.contains(other) && decides_about(other))
        };
        let stats_of = |path: &RelPath| {
            let states = [before.get(path), after.get(path)].into_iter().flatten();
            states.filter_map(|state| state.stat().copied())
        };
        // <llm-prose>
        // Adding or deleting a hard link changes the metadata of all the file's names,
        // while the event names only one.
        // </llm-prose>
        let relinked: BTreeSet<FileId> = before
            .keys()
            .chain(after.keys())
            .filter(|path| has_changed(path) || is_read_in_full(path))
            .flat_map(stats_of)
            .filter(|stat| stat.kind != FileKind::Dir && stat.nlink > 1)
            .map(|stat| stat.id)
            .collect();
        let may_stat = |path: &RelPath| {
            path.is_root()
                || path.parent().is_some_and(|dir| listed.contains(&dir))
                || hints.iter().any(|hint| key(&hint.path) == key(path))
                || may_list(path)
                || stats_of(path).any(|stat| relinked.contains(&stat.id))
        };
        let may_retry = |path: &RelPath| {
            let old = before.get(path);
            old.is_some_and(|state| state.error().is_some()) && may_stat(path)
        };
        let has_no_reason = |path: &&RelPath| !may_list(path) && !may_retry(path);
        if let Some(path) = listed.iter().find(has_no_reason) {
            return Err(format!(
                "{path:?} was listed for no reason. The hints: {hints:?}"
            ));
        }
        if let Some(path) = statted.iter().find(|path| !may_stat(path)) {
            return Err(format!(
                "{path:?} was statted for no reason. The hints: {hints:?}"
            ));
        }
        let is_quiet = hints.is_empty()
            && !has_changed(&RelPath::root())
            && own_looks.is_empty()
            && !before.keys().any(is_changed_dir);
        if is_quiet && expected_stats != Some(stats) {
            return Err(format!(
                "a sync without hints made {stats} stats, not {expected_stats:?} (`None` \
                 means that the root's association was replaced for no reason, or is \
                 wrong about whether the root has settled)"
            ));
        }
        Ok(())
    }

    pub(super) fn check_unopened(&self) -> Result<(), String> {
        let hidden =
            self.hidden.as_ref().filter(|hidden| hidden.visibility.hides_contents());
        let Some(Hidden { path: top, .. }) = hidden else { return Ok(()) };
        let Observed { statted, listed, .. } = self.engine.platform();
        let below = statted.iter().filter(|path| *path != top);
        match listed.iter().chain(below).find(|path| path.is_at_or_below(top)) {
            Some(path) => Err(format!("gander has looked at {path:?}, which is hidden")),
            None => Ok(()),
        }
    }
}
