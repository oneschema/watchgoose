// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::{
        Checker,
        coverage::looks_at,
        seen::{everything, walk},
    },
    fs::{SimFs, ino_of},
    platform::SimPlatform,
    world::Touched,
};
use std::{collections::BTreeSet, mem};
use watchgoose_core::{
    engine::SyncMode,
    path::RelPath,
    stat::{FileId, FileKind, Ino, Stat},
    store::State,
    uncovered::Uncovered,
};

impl<P: SimPlatform> Checker<P> {
    pub(super) fn find_hidden_links(&mut self) {
        let mut world = self.world.borrow_mut();
        let linked = mem::take(&mut world.linked);
        self.returned_links.retain(|file, _| world.fs.exists(*file));
        for (path, before) in &self.known_links {
            let file = world.fs.object_of(before).filter(|file| linked.contains(file));
            if let Some(file) = file
                && self.sees_link_count(path, before.id, before.nlink)
            {
                self.returned_links.insert(file, (path.clone(), before.nlink));
            }
        }
        self.held_writes = world.unreported_writes();
        self.windows.late_times.append(&mut world.late_times);
        let uncovered = self.engine.uncovered().iter();
        self.known_links = uncovered
            .filter(|(_, reason)| *reason == Uncovered::SeveralLinks)
            .filter_map(|(path, _)| Some((path.clone(), *self.store.get(path)?.stat()?)))
            .collect();
        if world.system.reports_every_link() {
            return;
        }
        self.hidden_links.extend(linked);
        self.hidden_links.retain(|file| world.fs.exists(*file));
        self.discoverable.clear();
        if self.hidden_links.is_empty() {
            return;
        }
        if let Ok(root) = world.root_ino() {
            for (path, seen) in walk(&world.fs, root) {
                let file = seen.stat().and_then(|stat| world.fs.object_of(stat));
                if let Some(file) = file {
                    self.discoverable.entry(file).or_default().push(path);
                }
            }
        }
    }

    // <llm-prose>
    /// Deleting a file's other hard links doesn't make it covered again, because a
    /// program may still have it open through a deleted name.
    // </llm-prose>
    pub(super) fn check_links(&self, touched: &Touched) -> Result<(), String> {
        for (path, Stat { id, .. }) in &self.known_links {
            let id_now = match self.store.get(path) {
                Some(State::Leaf { stat, .. }) => Some(stat.id),
                Some(
                    State::Dir { .. }
                    | State::UnreadableDir { .. }
                    | State::StatFailed(_),
                )
                | None => None,
            };
            if id_now == Some(*id)
                && !touched.contains(path)
                && self.engine.uncovered().get(path) != Some(Uncovered::SeveralLinks)
                && !self.engine.platform().refused.contains(path)
            {
                return Err(format!(
                    "gander has forgotten that {path:?} had several links"
                ));
            }
        }
        Ok(())
    }

    // <llm-prose>
    // Called after a sync. Gander had to find a file's hard links if the sync could see
    // at least two names for it inside the root beforehand and it didn't change during
    // the sync.
    // </llm-prose>
    pub(super) fn reveal_links(&mut self, touched: &Touched, mode: SyncMode) {
        if self.hidden_links.is_empty() {
            return;
        }
        let world = self.world.borrow();
        let is_noticed = |path: &RelPath| {
            let is_unseen = self.hidden.as_ref().is_some_and(|hidden| {
                hidden.visibility.hides_contents()
                    && *path != hidden.path
                    && path.is_at_or_below(&hidden.path)
            });
            let state = self.store.get(path);
            !is_unseen
                && state.is_some_and(|state| state.stat().is_some())
                && path.ancestors().all(|dir| {
                    let state = self.store.get(&dir);
                    state.is_some_and(|state| state.error().is_none())
                        && self
                            .engine
                            .uncovered()
                            .get(&dir)
                            .is_none_or(|reason| looks_at(mode, reason))
                })
        };
        let known: BTreeSet<Ino> = everything(&self.store)
            .values()
            .filter_map(State::stat)
            .filter(|stat| stat.kind != FileKind::Dir && stat.nlink > 1)
            .map(|stat| ino_of(stat.id))
            .collect();
        self.hidden_links.retain(|file| {
            let settled_names = self.discoverable.get(file).map_or(0, |paths| {
                paths
                    .iter()
                    .filter(|path| !touched.contains(path) && is_noticed(path))
                    .count()
            });
            let had_a_chance = settled_names > 1 && !touched.objects.contains(file);
            world.fs.exists(*file) && !had_a_chance && !known.contains(&file.ino)
        });
    }

    fn sees_link_count(&self, path: &RelPath, id: FileId, nlink: u64) -> bool {
        let stat = self.store.get(path).and_then(|state| state.stat().copied());
        stat.is_some_and(|stat| (stat.id, stat.nlink) == (id, nlink))
    }

    pub(super) fn has_returned_link(&self, fs: &SimFs, stat: &Stat) -> bool {
        let returned = fs.object_of(stat).and_then(|file| self.returned_links.get(&file));
        returned.is_some_and(|(path, nlink)| self.sees_link_count(path, stat.id, *nlink))
    }

    pub(super) fn is_hidden_link(&self, fs: &SimFs, stat: &Stat) -> bool {
        fs.object_of(stat).is_some_and(|file| self.hidden_links.contains(&file))
    }
}
