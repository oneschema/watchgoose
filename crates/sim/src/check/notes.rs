// SPDX-License-Identifier: MPL-2.0

use crate::{check::Checker, fs::ino_of, path::SimPath, platform::SimPlatform};
use std::collections::BTreeMap;
use watchgoose_core::{
    engine::Difference,
    kqueue::NoteKind,
    path::{Name, RelPath},
    stat::{FileId, Ino, Stat},
    store::State,
    uncovered::Uncovered,
};

impl<P: SimPlatform> Checker<P> {
    pub(super) fn check_notes(&self) -> Result<(), String> {
        let mut world = self.world.borrow_mut();
        world.finish_change();
        let Some(kqueue) = world.kqueues.first() else { return Ok(()) };
        if let Some(path) = self.neglected_dirs().next() {
            return Err(format!("{path:?} isn't registered, but isn't uncovered either"));
        }
        let platform = &self.engine.platform().platform;
        let mut uncovered = self.engine.uncovered().iter();
        let miscounted = uncovered.find(|(path, reason)| {
            *reason == Uncovered::Unregistered && platform.reports_names(path)
        });
        if let Some((path, _)) = miscounted {
            return Err(format!("{path:?} is registered, but counts as unregistered"));
        }
        let look = |path: &RelPath| {
            let ino = world.fs.resolve(&SimPath::in_root(path)).ok()?;
            let entries = world.fs.entries(ino).ok()?;
            let id_of = |child: Ino| world.fs.stat_inode(child).id;
            let children =
                entries.iter().map(|(name, child)| (name.clone(), id_of(*child)));
            Some(RealDir { stat: world.fs.stat_inode(ino), children: children.collect() })
        };
        let note_for = |path: &RelPath| {
            let ino = ino_of(self.store.get(path)?.stat()?.id);
            kqueue.waiting_for(ino)
        };
        // <llm-prose>
        // A parent note or mount note (from any mount or unmount) makes gander only stat
        // `path`, and for `Difference::Names` the stat hasn't changed.
        // </llm-prose>
        let has_note = |path: &RelPath, difference| {
            let is_near = match difference {
                Difference::Identity | Difference::Metadata => {
                    kqueue.has_mount_note()
                        || path.parent().is_some_and(|dir| note_for(&dir).is_some())
                }
                Difference::Names => false,
            };
            let is_moved = |dir: RelPath| match note_for(&dir) {
                Some(NoteKind::Moved | NoteKind::Revoked) => true,
                Some(NoteKind::Changed) | None => false,
            };
            note_for(path).is_some() || is_near || path.ancestors().any(is_moved)
        };
        let differences = self.unlooked_differences(look);
        // <llm-prose>
        // A replaced root needs no note because every sync looks at it.
        // </llm-prose>
        let is_found = |path: &RelPath| {
            differences.get(path).is_some_and(|difference| {
                path.is_root() && *difference == Difference::Identity
                    || self.engine.will_find(path, *difference)
                    || has_note(path, *difference)
            })
        };
        // <llm-prose>
        // Gander rereads the whole subtree under a replaced directory.
        // </llm-prose>
        let is_covered = |path: &RelPath| {
            let mut above = path.ancestors();
            is_found(path)
                || above.any(|dir| {
                    differences.get(&dir) == Some(&Difference::Identity) && is_found(&dir)
                })
        };
        match differences.iter().find(|(path, _)| !is_covered(path)) {
            Some((path, difference)) => Err(format!(
                "{path:?} has changed ({difference:?}), and gander can't know"
            )),
            None => Ok(()),
        }
    }

    // <llm-prose>
    /// We skip paths where `look` finds no directory, because one of their ancestors
    /// differs too.
    // </llm-prose>
    fn unlooked_differences<F>(&self, look: F) -> BTreeMap<RelPath, Difference>
    where
        F: Fn(&RelPath) -> Option<RealDir>,
    {
        let platform = &self.engine.platform().platform;
        let is_dir =
            |path: &RelPath| self.store.get(path).is_some_and(|state| state.is_dir());
        let id_at = |path: &RelPath| self.store.get(path)?.stat().map(|stat| stat.id);
        let compare = |path: &RelPath, state: State| {
            let real = look(path)?;
            let stat = state.stat()?;
            if stat.id != real.stat.id {
                return Some(Difference::Identity);
            }
            if *stat != real.stat {
                return Some(Difference::Metadata);
            }
            let is_as_before = |name: &Name| {
                let child = path.join(name);
                let id = id_at(&child);
                // <llm-prose>
                // A new ID under the same name normally counts as `Difference::Names`
                // here, unless gander will find the new directory at `child` anyway.
                // </llm-prose>
                let is_found_there = || {
                    is_dir(&child)
                        && (!platform.reports_names(&child) || look(&child).is_some())
                };
                // <llm-prose>
                // If gander couldn't stat `child`, `id` is `None`, and checks retry it
                // because it's uncovered.
                // </llm-prose>
                real.children.get(name).is_some_and(|real| {
                    id.is_none_or(|id| id == *real) || is_found_there()
                })
            };
            let names: Vec<Name> = self.store.names(path)?.collect();
            let is_same =
                names.len() == real.children.len() && names.iter().all(is_as_before);
            (!is_same).then_some(Difference::Names)
        };
        let reported = self.store.dirs().filter(|(path, _)| platform.reports_names(path));
        reported
            .filter_map(|(path, state)| Some((path.clone(), compare(&path, state)?)))
            .collect()
    }

    // <llm-prose>
    /// Unregistered directories must be marked uncovered even if a pending hint points to
    /// them, or the published count of uncovered paths would be too low.
    // </llm-prose>
    fn neglected_dirs(&self) -> impl Iterator<Item = RelPath> {
        let platform = &self.engine.platform().platform;
        self.store
            .dirs()
            .map(|(path, _)| path)
            .filter(|path| !platform.reports_names(path) && !self.is_unopened(path))
            .filter(|path| self.engine.uncovered().get(path).is_none())
    }
}

#[derive(Clone, Debug)]
pub(super) struct RealDir {
    stat: Stat,
    children: BTreeMap<Name, FileId>,
}
