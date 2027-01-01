// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::{Checker, seen::Seen},
    fs::{Place, ino_of},
    path::SimPath,
    platform::SimPlatform,
    world::System,
};
use std::collections::BTreeMap;
use watchgoose_core::{engine::SyncMode, path::RelPath, uncovered::Uncovered};

impl<P: SimPlatform> Checker<P> {
    // <llm-prose>
    /// Because gander rereads everything under a replaced directory, what matters for its
    /// descendants is whether the topmost replaced directory is covered.
    // </llm-prose>
    pub(super) fn is_left_to_check(
        &self,
        path: &RelPath,
        real: &BTreeMap<RelPath, Seen>,
        seen: &BTreeMap<RelPath, Seen>,
        mode: SyncMode,
    ) -> bool {
        if self.has_crawled() {
            return false;
        }
        let object = |tree: &BTreeMap<RelPath, Seen>, path: &RelPath| {
            tree.get(path).map(Seen::object)
        };
        let mut above: Vec<RelPath> = path.ancestors().collect();
        above.reverse();
        let replaced =
            above.into_iter().find(|dir| object(real, dir) != object(seen, dir));
        let first = replaced.as_ref().unwrap_or(path);
        let uncovered = |path: &RelPath| {
            let reason = self.engine.uncovered().get(path);
            reason.filter(|reason| !looks_at(mode, *reason))
        };
        // <llm-prose>
        // An inode number can be reused, in which case only the links tell the files
        // apart.
        // </llm-prose>
        let has_old_number = uncovered(first) == Some(Uncovered::SeveralLinks)
            && !self.has_had_links(first);
        let is_same_file = object(real, first) == object(seen, first) && !has_old_number;
        let reads_journal = self.windows.reads_journal();
        let dir = first.parent().and_then(|dir| uncovered(&dir));
        // <llm-prose>
        // With `Refused` or `NoEvents`, any change inside the directory can be missing.
        // The reasons in the second arm excuse only a different file at that name, not
        // stale contents or timestamps of the same file.
        // </llm-prose>
        let is_in_uncovered_dir = match dir {
            Some(Uncovered::Refused(_) | Uncovered::NoEvents) => true,
            Some(
                Uncovered::Unreadable
                | Uncovered::SeveralLinks
                | Uncovered::MountPoint
                | Uncovered::Unsettled
                | Uncovered::Unregistered
                | Uncovered::KeepsChanging,
            ) => !is_same_file,
            // <llm-prose>
            // With `UnreportedDeletes`, only deletions have no event, so only a deleted
            // name can be out of date. Because the journal records every deletion, gander
            // still finds the deletion while reading the journal.
            // </llm-prose>
            Some(Uncovered::UnreportedDeletes) => {
                !reads_journal && !real.contains_key(first)
            }
            None => false,
        };
        // <llm-prose>
        // With `UnreportedDeletes`, a deletion inside the directory updates its metadata
        // without an event, which excuses stale metadata on the same directory but not a
        // new directory at the path.
        // </llm-prose>
        let is_first_uncovered = match uncovered(first) {
            Some(Uncovered::UnreportedDeletes) => !reads_journal && is_same_file,
            // <llm-prose>
            // Gander also assigns `SeveralLinks` when a new file reuses the inode number
            // of an old file with several links. Writes to the new file still generate
            // events unless it is mounted there.
            // </llm-prose>
            Some(Uncovered::SeveralLinks) => {
                self.has_had_links(first) || self.is_mount_point(first)
            }
            Some(
                Uncovered::Refused(_)
                | Uncovered::NoEvents
                | Uncovered::Unreadable
                | Uncovered::MountPoint
                | Uncovered::Unsettled
                | Uncovered::Unregistered
                | Uncovered::KeepsChanging,
            ) => true,
            None => false,
        };
        is_first_uncovered || is_in_uncovered_dir
    }

    fn has_had_links(&self, path: &RelPath) -> bool {
        let world = self.world.borrow();
        let entry = world.fs.dirent(&SimPath::in_root(path)).ok();
        let file = entry.and_then(|entry| world.fs.object(entry.ino));
        file.is_some_and(|file| world.ever_linked.contains(&file))
    }

    fn is_mount_point(&self, path: &RelPath) -> bool {
        let world = self.world.borrow();
        let entry = world.fs.dirent(&SimPath::in_root(path));
        entry.is_ok_and(|entry| world.fs.is_mounted(&entry))
    }

    pub(super) fn check_reasons_fit_system(&self) -> Result<(), String> {
        let world = self.world.borrow();
        for (path, reason) in self.engine.uncovered().iter() {
            let is_possible = match reason {
                Uncovered::Unsettled => world.system == System::Illumos,
                Uncovered::Unregistered => world.system == System::MacOs,
                Uncovered::UnreportedDeletes => {
                    world.system == System::Windows
                        && !world.windows.file_system.reports_every_delete()
                }
                // <llm-prose>
                // The mount table records paths, whereas a stat goes through an open
                // directory that may have been moved before something was mounted in it.
                // </llm-prose>
                Uncovered::MountPoint => {
                    let place = path.split_last().and_then(|(dir, name)| {
                        let dir = ino_of(self.store.get(&dir)?.stat()?.id);
                        Some(Place { dir, name })
                    });
                    world.ever_mounted_paths.contains(path)
                        || place.is_some_and(|place| world.ever_mounted.contains(&place))
                }
                Uncovered::Refused(_)
                | Uncovered::NoEvents
                | Uncovered::Unreadable
                | Uncovered::SeveralLinks
                | Uncovered::KeepsChanging => true,
            };
            if !is_possible {
                return Err(format!("{path:?} can't be uncovered because of {reason:?}"));
            }
        }
        Ok(())
    }

    // <llm-prose>
    /// Checks on illumos that every association has settled.
    ///
    /// Call this only if nothing keeps one from settling, such as a full event port.
    /// Without a root, no sync works and nothing settles.
    // </llm-prose>
    pub fn check_settled(&self) -> Result<(), String> {
        if !self.world.borrow().has_readable_root() {
            return Ok(());
        }
        let mut uncovered = self.engine.uncovered().iter();
        match uncovered.find(|(_, reason)| *reason == Uncovered::Unsettled) {
            Some((path, _)) => Err(format!("{path:?} never settles")),
            None => Ok(()),
        }
    }

    // <llm-prose>
    /// Verifies the uncovered reasons this sync looked at, because a spurious reason
    /// would make every query slower.
    // </llm-prose>
    pub(super) fn check_reasons(&self, mode: SyncMode) -> Result<(), String> {
        let world = self.world.borrow();
        let reasons = self.engine.uncovered().iter();
        for (path, reason) in reasons.filter(|(_, reason)| looks_at(mode, *reason)) {
            let Ok(entry) = world.fs.dirent(&SimPath::in_root(path)) else { continue };
            let is_true = match reason {
                Uncovered::Refused(_) => {
                    !world.inotify.is_watched_as(entry.ino, path)
                        && self.engine.platform().platform.association_id(path).is_none()
                }
                Uncovered::NoEvents => {
                    let inode = world.fs.inode(entry.ino);
                    let volume = inode.expect("the entry was just read").mount.id;
                    world.fs.is_remote(entry.ino) || world.has_no_cookies(volume)
                }
                Uncovered::Unreadable => {
                    self.store.get(path).is_some_and(|state| state.error().is_some())
                }
                // <llm-prose>
                // Inode numbers can be reused, and gander can't tell.
                // </llm-prose>
                Uncovered::SeveralLinks => {
                    world.ever_linked.iter().any(|file| file.ino == entry.ino)
                }
                Uncovered::UnreportedDeletes => {
                    !world.windows.file_system.reports_every_delete()
                        && world.fs.entries(entry.ino).is_ok()
                }
                Uncovered::MountPoint
                | Uncovered::Unsettled
                | Uncovered::Unregistered
                | Uncovered::KeepsChanging => true,
            };
            if !is_true {
                return Err(format!(
                    "{path:?} is uncovered, but not because of {reason:?}"
                ));
            }
        }
        Ok(())
    }
}

// <llm-prose>
/// Reports whether a sync in `mode` looks at paths uncovered for `reason`.
///
/// This duplicates the engine's own rule on purpose, so a mistake in the engine shows up.
// </llm-prose>
pub fn looks_at(mode: SyncMode, reason: Uncovered) -> bool {
    match mode {
        SyncMode::Normal => match reason {
            Uncovered::Refused(_)
            | Uncovered::NoEvents
            | Uncovered::Unreadable
            | Uncovered::SeveralLinks
            | Uncovered::MountPoint
            | Uncovered::KeepsChanging => true,
            Uncovered::Unsettled
            | Uncovered::Unregistered
            | Uncovered::UnreportedDeletes => false,
        },
        SyncMode::Check | SyncMode::Crawl => true,
        SyncMode::Events | SyncMode::EventsOnly => false,
    }
}
