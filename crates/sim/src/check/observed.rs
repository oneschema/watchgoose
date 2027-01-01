// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::losses::{KernelState, Losses},
    fs::{EMFILE, ENOENT},
    world::SharedWorld,
};
use std::collections::{BTreeMap, BTreeSet};
use watchgoose_core::{
    clock::Moment,
    errno::Errno,
    full_crawls::FullCrawls,
    path::RelPath,
    platform::{
        Barrier, ChangedDirs, Coverage, Hint, JournalUse, ListError, Listed, Looked,
        LossReason, MountState, Platform, Scope, WatcherStats,
    },
    stat::FileKind,
    store::Evidence,
    uncovered::Uncovered,
};

#[derive(Clone, Debug)]
pub struct Observed<P> {
    world: SharedWorld,
    pub platform: P,
    // <llm-prose>
    /// Also includes hints from `note_mount`, because a replaced mount justifies reading
    /// everything below that path.
    // </llm-prose>
    pub(super) hints: Vec<Hint>,
    pub(super) statted: BTreeSet<RelPath>,
    pub listed: BTreeSet<RelPath>,
    // <llm-prose>
    /// `check_links` needs this because gander stores only one uncovered reason per path,
    /// so `Uncovered::Refused` replaces `Uncovered::SeveralLinks`.
    // </llm-prose>
    pub(super) refused: BTreeSet<RelPath>,
    // <llm-prose>
    /// Records `ChangedDirs::All` only when the simulated journal gave a reason for it.
    // </llm-prose>
    pub(super) changed_dirs: Vec<ChangedDirs>,
    journal_troubles_seen: u64,
    pub(super) short_named: BTreeSet<RelPath>,
    // <llm-prose>
    /// Long names of files already gone when gander statted their short names. Unless the
    /// journal names the file, gander can't tell which one the event referred to, which is a
    /// known limit.
    // </llm-prose>
    pub(super) gone_short_names: BTreeSet<RelPath>,
    was_journal_unusable: bool,
    pub(super) has_loss: bool,
    // <llm-prose>
    /// Paths where an injected `ENOENT` rightly made gander treat them as gone.
    // </llm-prose>
    pub(super) falsely_gone: BTreeSet<RelPath>,
    // <llm-prose>
    /// Maps a path to the error from the last time gander looked at it, but only if that
    /// error didn't come from the file system itself (it was injected, or is `EMFILE`
    /// from the file descriptor limit). Because an `Events` sync doesn't look at paths
    /// again, entries can stay from an earlier sync.
    // </llm-prose>
    pub(super) failed_looks: BTreeMap<RelPath, Errno>,
    pub(super) has_failed_at_root: bool,
    pub(super) losses: Losses,
    // <llm-prose>
    /// Paths of all hints the engine may still hold.
    // </llm-prose>
    pub(super) hinted: BTreeSet<RelPath>,
    // <llm-prose>
    /// Maximum directory count in the view when a sync that read the journal started. The
    /// engine can still hold a hint for each one.
    // </llm-prose>
    pub(super) dirs_in_journal: usize,
    pub(super) dirs_at_start: usize,
}

impl<P: Platform> Observed<P> {
    pub(super) fn new(world: SharedWorld, platform: P) -> Self {
        Self {
            world,
            platform,
            hints: Vec::new(),
            statted: BTreeSet::new(),
            listed: BTreeSet::new(),
            refused: BTreeSet::new(),
            changed_dirs: Vec::new(),
            journal_troubles_seen: 0,
            short_named: BTreeSet::new(),
            gone_short_names: BTreeSet::new(),
            was_journal_unusable: false,
            has_loss: false,
            falsely_gone: BTreeSet::new(),
            failed_looks: BTreeMap::new(),
            has_failed_at_root: false,
            losses: Losses::default(),
            hinted: BTreeSet::new(),
            dirs_in_journal: 0,
            dirs_at_start: 0,
        }
    }

    fn note_outcome<T>(
        &mut self,
        path: &RelPath,
        faults_before: usize,
        outcome: &Result<T, Errno>,
    ) {
        self.failed_looks.remove(path);
        let Err(error) = outcome else { return };
        // <llm-prose>
        // `EMFILE` can also come from hitting the open file descriptor limit.
        // </llm-prose>
        let world = self.world.borrow();
        let is_fault = *error == EMFILE || world.injected.len() > faults_before;
        if is_fault {
            self.failed_looks.insert(path.clone(), *error);
        }
        self.has_failed_at_root |= is_fault && path.is_root();
        if world.injected[faults_before..].contains(&ENOENT) {
            self.falsely_gone.insert(path.clone());
        }
    }

    fn note_journal_before_barrier(&mut self) {
        match self.platform.watcher_stats().journal {
            JournalUse::Unusable { .. } => self.was_journal_unusable = true,
            JournalUse::NotNeeded | JournalUse::Reading => {}
        }
    }

    fn long(&self, path: &RelPath) -> RelPath {
        if self.world.borrow().windows.short_names {
            crate::windows::without_short_names(path)
        } else {
            path.clone()
        }
    }

    fn note_barrier(
        &mut self,
        before: KernelState,
        barrier: Barrier,
        hints: &[Hint],
    ) -> Barrier {
        self.losses.note_barrier(&self.world.borrow(), before, barrier);
        self.hinted.extend(hints.iter().map(|hint| hint.path.clone()));
        let long =
            hints.iter().map(|hint| Hint { path: self.long(&hint.path), ..hint.clone() });
        let long: Vec<Hint> = long.collect();
        // <llm-prose>
        // To resolve a short name, gander lists its parent directory and stats the short
        // name there.
        // </llm-prose>
        for (hint, long) in hints.iter().zip(&long) {
            let mut real = long.path.clone();
            let mut given = hint.path.clone();
            while let (Some((real_dir, real_name)), Some((given_dir, given_name))) =
                (real.split_last(), given.split_last())
            {
                if real_name != given_name {
                    self.short_named.insert(real.clone());
                    self.short_named.insert(real_dir.clone());
                }
                (real, given) = (real_dir, given_dir);
            }
        }
        self.hints.extend(long);
        self.has_loss |= barrier.is_err_and(LossReason::loses_events);
        barrier
    }

    pub(super) fn forget_looks(&mut self) {
        self.hints.clear();
        self.statted.clear();
        self.listed.clear();
        self.refused.clear();
        self.changed_dirs.clear();
        self.short_named.clear();
        self.gone_short_names.clear();
        self.falsely_gone.clear();
        self.has_failed_at_root = false;
    }

    fn note_mount(&mut self, path: &RelPath, mount: MountState) {
        match mount {
            MountState::Same => {}
            MountState::Replaced => self.hints.push(Hint {
                path: path.clone(),
                scope: Scope::Subtree,
                evidence: Evidence::Event,
            }),
        }
    }
}

impl<P: Platform> Platform for Observed<P> {
    type Root = P::Root;

    fn moment(&mut self) -> Moment {
        self.platform.moment()
    }

    fn open_root(&mut self) -> Result<P::Root, Errno> {
        let faults_before = self.world.borrow().injected.len();
        let root = self.platform.open_root();
        self.note_outcome(&RelPath::root(), faults_before, &root);
        self.losses.note_root(&root);
        root
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.note_journal_before_barrier();
        let before = KernelState::new(&self.world.borrow());
        let barrier = self.platform.barrier(hints);
        self.note_barrier(before, barrier, hints)
    }

    fn collect_hints(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        self.note_journal_before_barrier();
        let before = KernelState::new(&self.world.borrow());
        let barrier = self.platform.collect_hints(hints);
        self.note_barrier(before, barrier, hints)
    }

    fn stat(&mut self, root: &mut P::Root, path: &RelPath) -> Result<Looked, Errno> {
        let long = self.long(path);
        self.statted.insert(long.clone());
        let faults_before = self.world.borrow().injected.len();
        let looked = self.platform.stat(root, path);
        let has_fault = self.world.borrow().injected.len() > faults_before;
        let is_gone = looked.as_ref().is_err_and(|error| *error == ENOENT);
        if long != *path && is_gone && !has_fault {
            self.gone_short_names.insert(long);
        }
        self.note_outcome(path, faults_before, &looked);
        let looked = looked?;
        if looked.stat.kind != FileKind::Dir {
            // <llm-prose>
            // Any previous inotify watch on a directory at `path` no longer points here.
            // </llm-prose>
            self.world.borrow_mut().inotify.watched_as.remove(path);
        }
        self.note_mount(path, looked.mount);
        if let Coverage::Uncovered(Uncovered::Refused(_)) = looked.coverage {
            self.refused.insert(path.clone());
        }
        Ok(looked)
    }

    fn can_miss_new_root(&self) -> bool {
        self.platform.can_miss_new_root()
    }

    fn list(
        &mut self,
        root: &mut P::Root,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        self.listed.insert(path.clone());
        self.world.borrow_mut().inotify.listing = Some(path.clone());
        let faults_before = self.world.borrow().injected.len();
        let listed = self.platform.list(root, path, full_crawls);
        let outcome = match listed {
            Err(ListError::Failed(error)) => Err(error),
            Ok(_) | Err(ListError::NeedsFullCrawls) => Ok(()),
        };
        self.note_outcome(path, faults_before, &outcome);
        self.world.borrow_mut().inotify.listing = None;
        let listed = listed?;
        self.note_mount(path, listed.mount);
        Ok(listed)
    }

    fn has_unlisted_names(&self) -> bool {
        self.platform.has_unlisted_names()
    }

    fn has_changed_dirs(&self) -> bool {
        self.platform.has_changed_dirs()
    }

    fn next_changed_dirs(&mut self) -> Option<ChangedDirs> {
        let dirs = self.platform.next_changed_dirs()?;
        // <llm-prose>
        // Otherwise, a platform that returns `ChangedDirs::All` needlessly would get
        // every path excused.
        // </llm-prose>
        let reason = match &dirs {
            ChangedDirs::All => {
                let troubles = self.world.borrow().windows.journal_troubles();
                let seen = std::mem::replace(&mut self.journal_troubles_seen, troubles);
                // <llm-prose>
                // A recovered journal also justifies `ChangedDirs::All`, because nothing
                // read it while it was unusable.
                // </llm-prose>
                let was_unusable =
                    std::mem::replace(&mut self.was_journal_unusable, false);
                if troubles > seen || was_unusable {
                    ChangedDirs::All
                } else {
                    ChangedDirs::none()
                }
            }
            ChangedDirs::Ids(_) => dirs.clone(),
        };
        self.changed_dirs.push(reason);
        self.dirs_in_journal = self.dirs_in_journal.max(self.dirs_at_start);
        Some(dirs)
    }

    fn take_own_hints(&mut self, hints: &mut Vec<Hint>) {
        self.platform.take_own_hints(hints);
        self.hints.extend_from_slice(hints);
        self.hinted.extend(hints.iter().map(|hint| hint.path.clone()));
    }

    fn forget(&mut self, path: &RelPath) {
        self.platform.forget(path);
        self.world.borrow_mut().inotify.watched_as.remove(path);
    }

    fn stop_watching(&mut self, path: &RelPath) {
        self.platform.stop_watching(path);
        self.world.borrow_mut().inotify.watched_as.remove(path);
    }

    fn watcher_stats(&self) -> WatcherStats {
        self.platform.watcher_stats()
    }
}
