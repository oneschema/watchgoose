// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::Checker,
    client::{Client, Doubt, Duties, Found, Plan, Saved, Source},
    fs::Object,
    hidden::Hidden,
    platform::SimPlatform,
    world::{System, World},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    iter, mem,
};
use watchgoose_core::{
    path::RelPath,
    stat::Ino,
    store::{Doubts, Record},
};

#[derive(Clone, Debug, Default)]
pub struct Clients {
    pub plan: Plan,
    pub excused: usize,
    doubted_changes: usize,
    // <llm-prose>
    /// Paths of mounts and unmounts that gander didn't see while a client was walking. The
    /// client can still have a directory of the volume open, and read it later.
    // </llm-prose>
    unseen_mounts: BTreeSet<RelPath>,
}

impl<P: SimPlatform> Checker<P> {
    pub fn remove_clients(&mut self) {
        self.world.borrow_mut().clients.clear();
    }

    // <llm-prose>
    /// Switches clients to `Plan::Finish` and resumes them. Call this before the last
    /// round of a run.
    // </llm-prose>
    pub fn resume_clients(&mut self) {
        self.clients.plan = Plan::Finish;
        let mut world = self.world.borrow_mut();
        for client in &mut world.clients {
            client.resume();
        }
        world.run_clients();
    }

    // <llm-prose>
    /// Checks that each simulated client's state matches the file system.
    ///
    /// Call this after a round that had no changes and found every earlier change.
    // </llm-prose>
    pub fn check_clients(&mut self) -> Result<(), String> {
        let world = self.world.borrow();
        let Ok(root) = world.root_ino() else { return Ok(()) };
        if world.fs.entries(root).is_err() || !world.fs.is_readable(root) {
            return Ok(());
        }
        let mut disk = world.fs.live_paths_in_root();
        disk.retain(|path, _| {
            self.hidden.as_ref().is_none_or(|hidden| hidden.is_reported(path))
        });
        for client in &world.clients {
            let saved = client.saved();
            let is_closed = |dir: RelPath| {
                disk.get(&dir).is_some_and(|ino| {
                    world.fs.entries(*ino).is_ok()
                        && !(world.fs.is_readable(*ino) && world.fs.is_searchable(*ino))
                })
            };
            let is_unresolved = |path: &RelPath| {
                let mut failed = saved.unresolved.iter();
                failed.any(|failed| path.is_at_or_below(failed))
                    || path.ancestors().any(is_closed)
            };
            // <llm-prose>
            // Subscriptions hear about doubts only after the next check. A doubt on an
            // ancestor directory can be about a name inside it that came and went, which
            // only the client may have seen.
            // </llm-prose>
            let is_left_out = |path: &RelPath| match client.source.doubts() {
                Doubts::Include => false,
                Doubts::LeaveOut => iter::once(path.clone())
                    .chain(path.ancestors())
                    .filter_map(|path| self.store.record(&path))
                    .find(|record| record.exists())
                    .is_some_and(Record::has_doubt),
            };
            let paths: BTreeSet<&RelPath> =
                disk.keys().chain(saved.seen.keys()).collect();
            // <llm-prose>
            // The daemon never reports the root.
            // </llm-prose>
            for path in
                paths.into_iter().filter(|path| !path.is_root() && !is_unresolved(path))
            {
                let ino = disk.get(path).copied();
                let expected = ino.and_then(|ino| client.duties.find(&world.fs, ino));
                let actual = saved.seen.get(path);
                // <llm-prose>
                // An unopened directory can have out-of-date metadata.
                // </llm-prose>
                let is_unopened = self.is_unopened(path)
                    && [expected.as_ref(), actual]
                        .into_iter()
                        .all(|found| found.is_some_and(Found::is_dir));
                let expected = expected.as_ref();
                if expected == actual || is_unopened || is_left_out(path) {
                    continue;
                }
                if self.is_client_excused(&world, client, path, ino, expected, actual) {
                    self.clients.excused += 1;
                } else {
                    return Err(format!(
                        "client {:?}, {:?}: {path:?} is {expected:?}, but the client \
                         has {actual:?}",
                        client.duties, client.source
                    ));
                }
            }
        }
        Ok(())
    }

    fn is_client_excused(
        &self,
        world: &World,
        client: &Client,
        path: &RelPath,
        ino: Option<Ino>,
        on_disk: Option<&Found>,
        actual: Option<&Found>,
    ) -> bool {
        let saved = client.saved();
        let is_unnamed_and_unreported = match saved.doubts.get(path) {
            Some(Doubt::LooksTheSame) => return true,
            Some(Doubt::Unnamed) => !saved.reported.contains(path),
            None => false,
        };
        let is_unheard_copy = world.system.reports_every_link()
            && ino.is_some_and(|ino| {
                world.ports.is_unheard_copy(&world.fs, &world.fs.stat_inode(ino))
            });
        // <llm-prose>
        // The client may have looked while neither of the two volumes was there and seen
        // anything, such as the file they are mounted on. That is an excuse only if
        // gander has reported the path.
        // </llm-prose>
        if is_unheard_copy && saved.reported.contains(path) {
            return true;
        }
        // <llm-prose>
        // On illumos, `add_doubts` decides which clients a rollback excuses.
        // </llm-prose>
        let is_lost_write = |file: &Object| match world.system {
            System::Windows => world.look_alikes.contains(file),
            System::Linux | System::MacOs | System::Illumos => false,
        };
        match (on_disk, actual) {
            (
                Some(Found::Leaf { object, .. }),
                Some(Found::Leaf { object: seen, .. }),
            ) => {
                let has_unknown_change = object == seen
                    && (self.hidden_links.contains(object)
                        || self.held_writes.contains(object)
                        || is_lost_write(object));
                (object.ino == seen.ino && is_unheard_copy) || has_unknown_change
            }
            (None, Some(_)) => match client.duties {
                Duties::Both => false,
                Duties::WithoutListing | Duties::LikeJj => is_unnamed_and_unreported,
            },
            (Some(Found::Leaf { .. } | Found::Dir { .. }), _) | (None, None) => false,
        }
    }

    pub(super) fn add_doubts(&mut self) {
        let mut world = self.world.borrow_mut();
        let world = &mut *world;
        let new = &world.name_changes[self.clients.doubted_changes..];
        self.clients.doubted_changes = world.name_changes.len();
        let has_names = match world.system {
            System::Linux | System::MacOs | System::Windows => true,
            System::Illumos => false,
        };
        let mut has_name: BTreeMap<&RelPath, bool> = BTreeMap::new();
        for change in new {
            has_name.insert(&change.path, false);
            if has_names && change.has_event {
                has_name.insert(&change.path_in_event, true);
            }
            has_name.extend(change.contents.iter().map(|path| (path, false)));
        }
        // <llm-prose>
        // Moving a directory away and back on illumos generates an event only for the
        // first move, so its contents are unheard only if no change at its path had an
        // event.
        // </llm-prose>
        let heard = new.iter().filter(|change| change.has_event);
        let heard: BTreeSet<&RelPath> = heard.map(|change| &change.path).collect();
        let unheard = new.iter().filter(|change| !heard.contains(&change.path));
        let unheard: BTreeSet<&RelPath> =
            unheard.flat_map(|change| &change.contents).collect();
        let mount_changes = mem::take(&mut world.new_mount_changes);
        let mut mounted = mem::take(&mut self.clients.unseen_mounts);
        mounted.append(&mut world.inotify.unseen_mounts);
        let rolled_back = &world.rolled_back;
        let has_unnamed_change =
            !(rolled_back.is_empty() && unheard.is_empty() && mounted.is_empty());
        let disk = if has_unnamed_change {
            world.fs.live_paths_in_root()
        } else {
            BTreeMap::new()
        };
        let was_other = |path: &RelPath| {
            // <llm-prose>
            // A path missing from a rolled-back directory may have been created and
            // deleted before the rollback.
            // </llm-prose>
            rolled_back.contains(path)
                || !disk.contains_key(path)
                    && path.parent().is_some_and(|dir| rolled_back.contains(&dir))
                || unheard.contains(path)
                || mounted.iter().any(|mounted| path.is_at_or_below(mounted))
        };
        let looks_the_same = |path: &RelPath| {
            let in_view = self.store.get(path).and_then(|state| state.stat().copied());
            let on_disk = disk.get(path).map(|ino| world.fs.stat_inode(*ino));
            let has_only_hidden_link = on_disk.is_some_and(|on_disk| {
                self.is_hidden_link(&world.fs, &on_disk)
                    && in_view.is_some_and(|in_view| in_view.id == on_disk.id)
            });
            // <llm-prose>
            // Gander doesn't report the other metadata of an unopened directory.
            // </llm-prose>
            let is_same_unopened = self.is_unopened(path)
                && in_view.zip(on_disk).is_some_and(|(in_view, on_disk)| {
                    (in_view.id, in_view.kind) == (on_disk.id, on_disk.kind)
                });
            in_view == on_disk || has_only_hidden_link || is_same_unopened
        };
        for client in &mut world.clients {
            let duties = client.duties;
            for Saved { seen, doubts, .. } in client.states() {
                for (path, has_name) in &has_name {
                    if !has_name {
                        doubts.entry((*path).clone()).or_insert(Doubt::Unnamed);
                    } else if doubts.get(*path) == Some(&Doubt::Unnamed) {
                        doubts.remove(*path);
                    }
                }
                for path in seen.keys() {
                    if path.ancestors().any(|dir| mount_changes.contains(&dir)) {
                        doubts.entry(path.clone()).or_insert(Doubt::Unnamed);
                    }
                }
                if !has_unnamed_change {
                    continue;
                }
                for path in disk.keys().chain(seen.keys()) {
                    let found = || duties.find(&world.fs, *disk.get(path)?);
                    // <llm-prose>
                    // When the view differs from disk, gander must report the path, so
                    // the client gets no excuse.
                    // </llm-prose>
                    if was_other(path)
                        && looks_the_same(path)
                        && found().as_ref() != seen.get(path)
                    {
                        doubts.insert(path.clone(), Doubt::LooksTheSame);
                    }
                }
            }
        }
        if world.clients.iter().any(Client::is_busy) {
            self.clients.unseen_mounts = mounted;
        }
    }
}

pub(super) fn clients(hidden: Option<&Hidden>) -> Vec<Client> {
    [
        (Duties::Both, Source::Queries),
        (Duties::Both, Source::Subscription),
        (Duties::WithoutListing, Source::Queries),
        (Duties::LikeJj, Source::Queries),
    ]
    .map(|(duties, source)| Client::new(duties, source, hidden.cloned()))
    .into()
}
