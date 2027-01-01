// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::{Checker, seen::everything},
    fs::ino_of,
    path::SimPath,
    platform::SimPlatform,
};
use watchgoose_core::{
    engine::Difference,
    path::RelPath,
    ports::AssociationId,
    stat::{FileKind, Stat},
};

impl<P: SimPlatform> Checker<P> {
    // <llm-prose>
    /// On illumos, an association counts only once it has settled, because an unsettled
    /// association may not report every change.
    // </llm-prose>
    pub(super) fn check_associations(&self) -> Result<(), String> {
        let mut world = self.world.borrow_mut();
        if !world.system.reports_every_link() {
            return Ok(());
        }
        // <llm-prose>
        // Events for a visible change may not be queued until its system call returns.
        // </llm-prose>
        world.finish_change();
        let will_look_at_everything =
            world.ports.has_mount_event() || world.ports.has_unseen_failures();
        // <llm-prose>
        // After the mount table changes, gander looks only at paths it has tried to
        // watch.
        // </llm-prose>
        let has_unseen_mounts = world.ports.has_unseen_mounts();
        let platform = &self.engine.platform().platform;
        for (path, state) in everything(&self.store) {
            let Some(Stat { id, kind, .. }) = state.stat().copied() else { continue };
            // <llm-prose>
            // The view check against the file system already catches deleted and replaced
            // files.
            // </llm-prose>
            let Ok(entry) = world.fs.dirent(&SimPath::in_root(&path)) else { continue };
            let is_same_file = world.fs.stat_inode(entry.ino).kind == kind;
            if entry.ino == ino_of(id)
                && is_same_file
                && !path.ancestors().any(|dir| self.is_replaced(&world, &dir))
                && !(kind == FileKind::Dir && self.is_unopened(&path))
                && !will_look_at_everything
                && !(has_unseen_mounts && platform.association_id(&path).is_some())
                && !self.engine.will_find(&path, Difference::Metadata)
                && !(self.is_settled(&path)
                    && world.ports.is_watched(&path, &entry, platform))
            {
                return Err(format!("{path:?} isn't watched, and gander can't know"));
            }
        }
        Ok(())
    }

    fn is_settled(&self, path: &RelPath) -> bool {
        self.engine.platform().platform.is_settled(path)
    }

    pub(super) fn root_association(&self) -> RootAssociation {
        let root = RelPath::root();
        let id = self.engine.platform().platform.association_id(&root);
        RootAssociation { id, is_settled: self.is_settled(&root) }
    }

    // <llm-prose>
    /// Without hints or uncovered paths, a sync stats the root once and nothing else.
    ///
    /// On illumos, trying to settle the root's association replaces it, causing 3 stats
    /// if it doesn't settle and 4 if it does.
    // </llm-prose>
    pub(super) fn expected_root_stats(&self, before: RootAssociation) -> Option<u64> {
        let after = self.root_association();
        if after.id == before.id {
            return Some(1);
        }
        let world = self.world.borrow();
        let was_there = before.id.and_then(|id| world.ports.removals.get(&id).copied());
        if before.is_settled || was_there != Some(after.is_settled) {
            return None;
        }
        Some(if after.is_settled { 4 } else { 3 })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RootAssociation {
    id: Option<AssociationId>,
    is_settled: bool,
}
