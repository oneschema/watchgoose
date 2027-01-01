// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A model of Windows change notifications based on what we measured on NTFS and ReFS.
//!
//! The model may generate fewer events than Windows, but it shouldn't generate one that
//! Windows doesn't. Where NTFS and ReFS differ, it mostly reports only what both do. See
//! "Rename events" in `docs/design.md`, which also describes what it leaves out.
//!
//! We haven't measured closing a file after a write or renaming an open file, so those
//! events come from documentation alone.
// </llm-prose>

use crate::{
    dirs::{DirHandle, SimDirs},
    fs::{Dirent, EBADF, EIO, ENOENT, Effect, Op, SimFs},
    owed::{Report, Sign},
    path::SimPath,
    platform::SimPlatform,
    world::SharedWorld,
};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};
use watchgoose_core::{
    dirs::DirSys,
    errno::{Errno, ErrnoKind},
    path::{Name, RelPath},
    platform::FileSystem,
    stat::{Ino, Stat, Timestamp},
    windows::{
        Action, JournalBatch, JournalId, JournalRecord, JournalState, OpenedRoot, Packet,
        Usn, Windows, WindowsEntry, WindowsEvent, WindowsSys,
    },
};

// <llm-prose>
/// How the model reports a change in a directory that finishes after the directory is
/// renamed. When this happens, the rename _overtook_ the change, and Windows uses the old
/// directory path.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overtaking {
    Never,
    // <llm-prose>
    /// Matches ReFS and NTFS. There is no event if the old path was outside the watched
    /// directory.
    // </llm-prose>
    OldPath,
    // <llm-prose>
    /// NTFS does this in some cases.
    // </llm-prose>
    NoEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortened {
    LastName,
    FirstName,
}

const SHORT_SUFFIX: &[u8] = b"~1";

fn short_name(name: &Name) -> Name {
    let short = [name.as_bytes(), SHORT_SUFFIX].concat();
    Name::new(&short).expect("a name with a suffix is a name")
}

// <llm-prose>
/// No scenario gives a real file the `~1` suffix, so this strips it unconditionally.
// </llm-prose>
pub(crate) fn without_short_names(path: &RelPath) -> RelPath {
    let names = path.names().map(|name| long_name(&name).unwrap_or(name));
    names.fold(RelPath::root(), |path, name| path.join(&name))
}

fn long_name(short: &Name) -> Option<Name> {
    Name::new(short.as_bytes().strip_suffix(SHORT_SUFFIX)?).ok()
}

// <llm-prose>
/// Whether directory listings include file IDs.
///
/// On NTFS and ReFS, listings include the same file IDs as a stat. On other file systems,
/// gander doesn't ask for them.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListingIds {
    Right,
    Missing,
}

#[derive(Clone, Debug)]
pub struct WindowsKernel {
    held: Option<DirHandle>,
    is_recording: bool,
    pub deletes_stay_pending: bool,
    // <llm-prose>
    /// Whether a rename that only changes the case of a directory's name fails if there is
    /// no journal.
    ///
    /// On ReFS, such a rename can have no event, which is a known limit. The model never
    /// generates one on NTFS either, so only the journal always leads gander to the
    /// rename.
    // </llm-prose>
    pub refuses_case_renames_of_dirs: bool,
    // <llm-prose>
    /// Except on NTFS, deletions generate no `Removed` event. That is fewer events than
    /// ReFS generates, because the model doesn't track which files are open when deleted.
    // </llm-prose>
    pub file_system: FileSystem,
    pub journal: Option<SimJournal>,
    pub closes_move_times: bool,
    pub overtaking: Overtaking,
    // <llm-prose>
    /// Limits overtaking to renames from another directory that replace an existing name,
    /// except in the handle's own directory. This is for worlds whose journal can't be
    /// read, where gander finds that change through the directory's `Modified` event and
    /// listing file IDs.
    // </llm-prose>
    pub overtakes_only_replacements: bool,
    spares_change: bool,
    // <llm-prose>
    /// Whether every entry also has a short name that opens it, never appears in
    /// listings, and is used by some events.
    // </llm-prose>
    pub short_names: bool,
    changes_delivered: u64,
    modified: Vec<(RelPath, bool)>,
    shortened: Option<Shortened>,
    pub listing_ids: ListingIds,
    moved: Option<(Ino, Vec<RelPath>)>,
    has_used_old_paths: bool,
    failed_journal_calls: u64,
    written_while_open: BTreeSet<Ino>,
    // <llm-prose>
    /// Windows generates an event for a new hard link, so this tests what a background
    /// check finds without it.
    // </llm-prose>
    pub links_are_silent: bool,
    request: Request,
    gathered: VecDeque<WindowsEvent>,
    has_overflowed: bool,
    pub buffer_limit: usize,
}

impl Default for WindowsKernel {
    fn default() -> Self {
        Self {
            held: None,
            is_recording: false,
            deletes_stay_pending: false,
            refuses_case_renames_of_dirs: false,
            file_system: FileSystem::Ntfs,
            journal: None,
            closes_move_times: false,
            overtaking: Overtaking::Never,
            overtakes_only_replacements: false,
            spares_change: false,
            short_names: false,
            changes_delivered: 0,
            modified: Vec::new(),
            shortened: None,
            listing_ids: ListingIds::Right,
            moved: None,
            has_used_old_paths: false,
            failed_journal_calls: 0,
            written_while_open: BTreeSet::new(),
            links_are_silent: false,
            request: Request::NotStarted,
            gathered: VecDeque::new(),
            has_overflowed: false,
            buffer_limit: usize::MAX,
        }
    }
}

impl WindowsKernel {
    pub(crate) fn journal_troubles(&self) -> u64 {
        self.failed_journal_calls
            + self.journal.as_ref().map_or(0, |journal| journal.losses)
    }

    // <llm-prose>
    /// Without this, dropping the old world in `World::restore` would lower the new
    /// world's file descriptor counts.
    // </llm-prose>
    pub(crate) fn close_handle(&mut self) {
        self.held = None;
    }

    pub(crate) fn hears(&self, fs: &SimFs, root: Option<Ino>) -> bool {
        let watched = self.watched(fs);
        watched.is_some() && watched == root
    }

    pub(crate) fn names_change(
        &self,
        fs: &SimFs,
        root: Option<Ino>,
        effect: &Effect,
        entry: &Dirent,
        path: &RelPath,
    ) -> bool {
        // <llm-prose>
        // An event with a short name doesn't identify the long name.
        // </llm-prose>
        let is_unheard = !self.hears(fs, root)
            || self.overtakes(fs, effect)
            || self.next_shortened().is_some();
        let is_unreported = match effect {
            Effect::Linked(_) => self.links_are_silent,
            Effect::Removed { .. } => !self.file_system.reports_every_delete(),
            // <llm-prose>
            // These renames generate no `Added` or `RenamedNew` event for `to`.
            // </llm-prose>
            Effect::Renamed { from, to, replaced } => {
                let only_changes_case = from.dir == to.dir
                    && from.name.spelling_key() == to.name.spelling_key();
                let replaces_same_spelling = replaced
                    .as_ref()
                    .is_some_and(|replaced| replaced.entry.name == to.name);
                entry == to && (only_changes_case || replaces_same_spelling)
            }
            Effect::Created(_)
            | Effect::Exchanged { .. }
            | Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => false,
        };
        // <llm-prose>
        // A Windows directory handle generates no events for its own directory, even when
        // a rename brings it back to the root's path.
        // </llm-prose>
        !is_unheard && !is_unreported && !path.is_root()
    }

    pub(crate) fn reports(
        &self,
        fs: &SimFs,
        effect: &Effect,
        root: Option<Ino>,
    ) -> Vec<Report> {
        let mut reports = Vec::new();
        if self.hears(fs, root) {
            reports.extend(self.modified.iter().map(|(path, is_short)| {
                let sign = if *is_short { Sign::ByShortName } else { Sign::Modified };
                Report { path: path.clone(), sign }
            }));
        }
        if self.journal.is_some()
            && let Effect::Written(entry) | Effect::AttributesChanged(entry) = effect
        {
            // <llm-prose>
            // A journal record has only the directory of the file's first name.
            // </llm-prose>
            let has_one_name = fs.stat_inode(entry.ino).nlink == 1;
            let paths = if has_one_name { fs.paths_of(entry.ino) } else { Vec::new() };
            let paths = paths.into_iter().filter_map(|path| path.relative_to_root());
            reports.extend(paths.map(|path| Report { path, sign: Sign::InJournal }));
        }
        reports
    }

    fn overtakes(&self, fs: &SimFs, effect: &Effect) -> bool {
        let Some((moved, _)) = &self.moved else { return false };
        if self.spares(fs, effect) {
            return false;
        }
        let is_in_moved = |entry: &Dirent| entry.dir == *moved;
        match effect {
            Effect::Created(entry)
            | Effect::Linked(entry)
            | Effect::Removed { entry, .. } => is_in_moved(entry),
            Effect::Renamed { from, to, .. } => is_in_moved(from) || is_in_moved(to),
            Effect::Exchanged { a, b } => is_in_moved(a) || is_in_moved(b),
            Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => false,
        }
    }

    fn spares(&self, fs: &SimFs, effect: &Effect) -> bool {
        let Some((moved, _)) = &self.moved else { return false };
        let has_dir_event = Some(*moved) != self.watched(fs);
        let is_replacement_from_elsewhere =
            if let Effect::Renamed { from, to, replaced: Some(replaced) } = effect {
                // <llm-prose>
                // Replacing a different spelling generates no `Modified` event on the
                // directory in this model, so nothing leads gander to list it.
                // </llm-prose>
                from.dir != *moved && replaced.entry.name == to.name
            } else {
                false
            };
        self.overtakes_only_replacements
            && !(is_replacement_from_elsewhere && has_dir_event)
    }

    fn watched(&self, fs: &SimFs) -> Option<Ino> {
        let held = self.held.as_ref().filter(|_| self.is_recording);
        held.and_then(|handle| handle.live_ino(fs))
    }

    pub(crate) fn has_pending_delete(&self, fs: &SimFs) -> bool {
        self.deletes_stay_pending && self.has_deleted_root(fs)
    }

    pub(crate) fn refuses_rename(&self, fs: &SimFs, op: &Op) -> bool {
        let Op::Rename(from, to) = op else { return false };
        let is_same_dir = fs
            .resolve(from)
            .is_ok_and(|ino| fs.resolve(to) == Ok(ino) && fs.entries(ino).is_ok());
        self.refuses_case_renames_of_dirs && self.journal.is_none() && is_same_dir
    }

    pub(crate) fn has_deleted_root(&self, fs: &SimFs) -> bool {
        self.held.as_ref().is_some_and(|handle| handle.live_ino(fs).is_none())
    }

    // <llm-prose>
    /// Event paths are relative to the handle's directory, even when that directory isn't
    /// at the root's path.
    // </llm-prose>
    fn below_handle(&self, fs: &SimFs, path: &SimPath) -> Vec<RelPath> {
        let Some(watched) = self.watched(fs) else { return Vec::new() };
        let handles = fs.paths_of(watched);
        handles.iter().filter_map(|handle| path.relative_to(handle)).collect()
    }

    // <llm-prose>
    /// A file that has had a second hard link generates no event on close, because the
    /// model doesn't know which name the program used.
    // </llm-prose>
    pub(crate) fn deliver(&mut self, fs: &SimFs, effect: &Effect, has_had_links: bool) {
        self.modified.clear();
        self.spares_change = self.spares(fs, effect);
        self.shortened = self.next_shortened();
        self.changes_delivered += 1;
        self.record_in_journal(fs, effect);
        match effect {
            Effect::Linked(_) if self.links_are_silent => {}
            Effect::Created(entry) | Effect::Linked(entry) => {
                self.push(fs, Action::Added, entry);
            }
            Effect::Removed { entry, .. } => {
                if self.file_system.reports_every_delete() {
                    self.push(fs, Action::Removed, entry);
                }
            }
            // <llm-prose>
            // We omit `Removed` for the replaced name, because NTFS doesn't always
            // generate it, and `Modified` for the new name, which only ReFS generates.
            // </llm-prose>
            Effect::Renamed { from, to, replaced: Some(replaced) }
                if replaced.entry.name != to.name =>
            {
                if from.dir == to.dir {
                    self.push(fs, Action::RenamedOld, from);
                    self.push(fs, Action::RenamedNew, to);
                } else {
                    self.push(fs, Action::Removed, from);
                    self.push(fs, Action::Added, to);
                }
            }
            // <llm-prose>
            // NTFS and ReFS differ on the events for the new name. The model follows ReFS
            // and generates only `Modified` for it.
            // </llm-prose>
            Effect::Renamed { from, to, replaced: Some(_) } => {
                self.push(fs, Action::Removed, from);
                // <llm-prose>
                // The directory's `Modified` event uses its current path, even when the
                // entry's event uses an old path.
                // </llm-prose>
                let parents: Vec<RelPath> =
                    self.real_paths(fs, to).iter().filter_map(RelPath::parent).collect();
                // <llm-prose>
                // The new name can be the handle's own directory, which has no events.
                // </llm-prose>
                for path in self.paths(fs, to) {
                    if path.parent().is_some() {
                        self.push_path(Action::Modified, path);
                    }
                }
                for parent in parents {
                    self.push_path(Action::Modified, parent);
                }
            }
            // <llm-prose>
            // When a rename changes only the case of a directory's name, ReFS can report
            // nothing until the next event below the root, which is a known limit.
            // </llm-prose>
            Effect::Renamed { from, to, replaced: None } if from.dir == to.dir => {
                let only_changes_case =
                    from.name.spelling_key() == to.name.spelling_key();
                let is_dir = fs.entries(to.ino).is_ok();
                match (only_changes_case, is_dir) {
                    (true, true) => {}
                    (true, false) => {
                        self.push(fs, Action::RenamedOld, from);
                        self.push(fs, Action::Modified, to);
                    }
                    (false, _) => {
                        self.push(fs, Action::RenamedOld, from);
                        self.push(fs, Action::RenamedNew, to);
                    }
                }
            }
            Effect::Renamed { from, to, replaced: None } => {
                self.push(fs, Action::Removed, from);
                self.push(fs, Action::Added, to);
            }
            // <llm-prose>
            // Windows can't exchange two names, so no Windows scenario does.
            // </llm-prose>
            Effect::Exchanged { a, b } => {
                self.push(fs, Action::Removed, a);
                self.push(fs, Action::Removed, b);
            }
            Effect::Written(entry) | Effect::AttributesChanged(entry) => {
                self.push(fs, Action::Modified, entry);
            }
            // <llm-prose>
            // Windows reports a write when the file is closed or flushed.
            // </llm-prose>
            Effect::WrittenWhileOpen(_) | Effect::WrittenWithoutName(_) => {}
            Effect::ClosedAfterWrite(ino) => {
                let paths = if has_had_links { Vec::new() } else { fs.paths_of(*ino) };
                for path in paths {
                    for path in self.below_handle(fs, &path) {
                        self.push_path(Action::Modified, path);
                    }
                }
            }
            // <llm-prose>
            // ReFS reports nothing when a deleted file's last handle is closed, even
            // though a directory's timestamps change then.
            // </llm-prose>
            Effect::ClosedAfterDelete(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => {}
        }
        self.remember_move(fs, effect);
    }

    fn record_in_journal(&mut self, fs: &SimFs, effect: &Effect) {
        // <llm-prose>
        // Journal records store file IDs rather than paths, so renaming a directory can't
        // make them wrong.
        // </llm-prose>
        let Some(journal) = &mut self.journal else { return };
        let record = |file: Ino, parent: Ino| JournalRecord {
            file: fs.listed_id(file),
            parent: fs.listed_id(parent),
        };
        let name = |entry: &Dirent| record(entry.ino, entry.dir);
        // <llm-prose>
        // Content and attribute records use the directory of one of the file's names,
        // which isn't always the name the program used.
        // </llm-prose>
        let any_name = |ino: Ino| fs.first_parent(ino).map(|dir| record(ino, dir));
        let records: Vec<JournalRecord> = match effect {
            Effect::Created(entry)
            | Effect::Linked(entry)
            | Effect::Removed { entry, .. } => vec![name(entry)],
            Effect::Renamed { from, to, replaced } => {
                let replaced = replaced.iter().map(|replaced| name(&replaced.entry));
                replaced.chain([name(from), name(to)]).collect()
            }
            Effect::Exchanged { a, b } => vec![name(a), name(b)],
            Effect::Written(entry) | Effect::AttributesChanged(entry) => {
                any_name(entry.ino).into_iter().collect()
            }
            // <llm-prose>
            // Only the first write through an open handle and the close get journal
            // records.
            // </llm-prose>
            Effect::WrittenWhileOpen(Dirent { ino, .. })
            | Effect::WrittenWithoutName(ino) => {
                let is_first = self.written_while_open.insert(*ino);
                any_name(*ino).filter(|_| is_first).into_iter().collect()
            }
            Effect::ClosedAfterWrite(ino) => {
                self.written_while_open.remove(ino);
                any_name(*ino).into_iter().collect()
            }
            // <llm-prose>
            // For `ClosedAfterDelete`, ReFS writes a record without a parent, which
            // gander has no use for.
            // </llm-prose>
            Effect::ClosedAfterDelete(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => Vec::new(),
        };
        for record in records {
            journal.push(record);
        }
    }

    fn remember_move(&mut self, fs: &SimFs, effect: &Effect) {
        // <llm-prose>
        // Only one change is overtaken per rename. `deliver` calls this after the
        // rename's own events, so only later changes get the old paths.
        // </llm-prose>
        if self.has_used_old_paths {
            self.moved = None;
            self.has_used_old_paths = false;
        }
        if let Effect::Renamed { from, to, .. } = effect
            && fs.entries(to.ino).is_ok()
        {
            self.moved = match self.overtaking {
                Overtaking::Never => None,
                Overtaking::OldPath | Overtaking::NoEvent => {
                    Some((to.ino, self.real_paths(fs, from)))
                }
            };
        }
    }

    fn push(&mut self, fs: &SimFs, action: Action, entry: &Dirent) {
        for path in self.paths(fs, entry) {
            self.push_path(action, path);
        }
    }

    fn paths(&mut self, fs: &SimFs, entry: &Dirent) -> Vec<RelPath> {
        match &self.moved {
            Some((dir, old)) if *dir == entry.dir && !self.spares_change => {
                self.has_used_old_paths = true;
                match self.overtaking {
                    Overtaking::OldPath => {
                        old.iter().map(|path| path.join(&entry.name)).collect()
                    }
                    Overtaking::NoEvent | Overtaking::Never => Vec::new(),
                }
            }
            Some(_) | None => self.real_paths(fs, entry),
        }
    }

    fn real_paths(&self, fs: &SimFs, entry: &Dirent) -> Vec<RelPath> {
        let full = fs.paths_of_name(entry.dir, &entry.name);
        full.iter().flat_map(|path| self.below_handle(fs, path)).collect()
    }

    fn next_shortened(&self) -> Option<Shortened> {
        match (self.short_names, self.changes_delivered % 4) {
            (true, 1) => Some(Shortened::LastName),
            (true, 3) => Some(Shortened::FirstName),
            (true | false, _) => None,
        }
    }

    fn with_short_names(&self, path: RelPath) -> RelPath {
        let mut names: Vec<Name> = path.names().collect();
        let shortened = match self.shortened {
            Some(Shortened::LastName) => names.len() - 1,
            Some(Shortened::FirstName) => 0,
            None => return path,
        };
        names[shortened] = short_name(&names[shortened]);
        names.iter().fold(RelPath::root(), |path, name| path.join(name))
    }

    fn push_path(&mut self, action: Action, path: RelPath) {
        if path.is_root() {
            return;
        }
        match action {
            Action::Modified => {
                self.modified.push((path.clone(), self.shortened.is_some()))
            }
            Action::Added | Action::Removed | Action::RenamedOld | Action::RenamedNew => {
            }
        }
        let path = self.with_short_names(path);
        let event = WindowsEvent { action, path };
        if self.request == Request::Waiting {
            self.request = Request::Completed(vec![event]);
        } else if self.gathered.len() < self.buffer_limit {
            self.gathered.push_back(event);
        } else {
            self.gathered.clear();
            self.has_overflowed = true;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    NotStarted,
    Waiting,
    Completed(Vec<WindowsEvent>),
    Lost,
}

#[derive(Clone, Copy, Debug)]
pub struct JournalLimits {
    pub capacity: usize,
    pub batch: usize,
    // <llm-prose>
    /// Recreates the journal after this many records, alternating between restarting
    /// `Usn` at 0 and continuing from the previous value.
    // </llm-prose>
    pub remade_after: Option<usize>,
}

impl Default for JournalLimits {
    fn default() -> Self {
        Self { capacity: usize::MAX, batch: usize::MAX, remade_after: None }
    }
}

// <llm-prose>
/// A model of the volume's change journal.
///
/// NTFS and ReFS write a record before the changing call returns, even if the event has a
/// wrong path or isn't generated.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct SimJournal {
    id: JournalId,
    capacity: usize,
    batch: usize,
    remade_after: Option<usize>,
    written: usize,
    first: Usn,
    next: Usn,
    pub refuses_reads: bool,
    losses: u64,
    records: VecDeque<(Usn, JournalRecord)>,
}

impl SimJournal {
    // <llm-prose>
    // A recreated journal restarts at 0, so starting here puts it behind readers of the
    // first one.
    // </llm-prose>
    const START: Usn = Usn(1000);

    pub fn new(limits: JournalLimits) -> Self {
        let JournalLimits { capacity, batch, remade_after } = limits;
        Self {
            id: JournalId(1),
            capacity,
            batch,
            remade_after,
            written: 0,
            first: Self::START,
            next: Self::START,
            refuses_reads: false,
            losses: 0,
            records: VecDeque::new(),
        }
    }

    pub fn set_batch(&mut self, batch: usize) {
        self.batch = batch;
    }

    // <llm-prose>
    /// Recreates the journal with a new ID.
    ///
    /// With `at_old_numbers`, `Usn` continues where the old journal ended, so only the
    /// journal ID shows the change.
    // </llm-prose>
    pub fn make_again(&mut self, at_old_numbers: bool) {
        self.id = JournalId(self.id.0 + 1);
        self.records.clear();
        self.losses += 1;
        if !at_old_numbers {
            self.next = Usn(0);
        }
        self.first = self.next;
    }

    fn push(&mut self, record: JournalRecord) {
        self.written += 1;
        if let Some(rounds) = self.remade_after
            && self.written.is_multiple_of(rounds)
        {
            self.make_again((self.written / rounds).is_multiple_of(2));
        }
        self.records.push_back((self.next, record));
        self.next = Usn(self.next.0 + 1);
        if self.records.len() > self.capacity {
            self.records.pop_front();
            self.losses += 1;
        }
        self.first = self.records.front().map_or(self.next, |(usn, _)| *usn);
    }

    fn read(&self, id: JournalId, from: Usn) -> Result<JournalBatch, Errno> {
        if id != self.id {
            return Err(INVALID_PARAMETER);
        }
        if self.refuses_reads {
            return Err(ACCESS_DENIED);
        }
        if from < self.first {
            return Err(JOURNAL_ENTRY_DELETED);
        }
        let mut unread = self.records.iter().filter(|(usn, _)| *usn >= from);
        let read: Vec<_> = unread.by_ref().take(self.batch).collect();
        let next = match (read.last(), unread.next()) {
            (Some((last, _)), Some(_)) => Usn(last.0 + 1),
            (Some(_), None) | (None, _) => self.next,
        };
        let records = read.into_iter().map(|(_, record)| *record).collect();
        Ok(JournalBatch { next, records })
    }
}

// <llm-prose>
// These are Win32's error codes for no journal, an old journal ID, a dropped record, and
// a refused read.
// </llm-prose>
const JOURNAL_NOT_ACTIVE: Errno = Errno::new(ErrnoKind::Other, 1179);
const INVALID_PARAMETER: Errno = Errno::new(ErrnoKind::Other, 87);
const JOURNAL_ENTRY_DELETED: Errno = Errno::new(ErrnoKind::Other, 1181);
const ACCESS_DENIED: Errno = Errno::new(ErrnoKind::Other, 5);

const DELETE_PENDING: Errno = Errno::new(ErrnoKind::Busy, 303);

#[derive(Clone, Debug)]
pub struct SimWindows {
    world: SharedWorld,
    dirs: SimDirs,
}

impl SimWindows {
    pub fn new(world: SharedWorld) -> Self {
        let dirs = SimDirs::new(world.clone());
        Self { world, dirs }
    }

    fn long_path(&self, root: &DirHandle, path: &RelPath) -> RelPath {
        let world = self.world.borrow();
        if !world.windows.short_names {
            return path.clone();
        }
        let mut dir = root.live_ino(&world.fs);
        let mut long = RelPath::root();
        for name in path.names() {
            let in_dir = |name: &Name| world.fs.lookup_in(dir?, name.as_bytes()).ok();
            let name = match (in_dir(&name), long_name(&name)) {
                (None, Some(long_name)) if in_dir(&long_name).is_some() => long_name,
                (Some(_) | None, Some(_) | None) => name,
            };
            dir = in_dir(&name);
            long = long.join(&name);
        }
        long
    }

    fn note_journal_call<T>(&mut self, result: &Result<T, Errno>) {
        if result.is_err() {
            self.world.borrow_mut().windows.failed_journal_calls += 1;
        }
    }

    fn live_root(&self) -> Result<DirHandle, Errno> {
        let world = self.world.borrow();
        let root = world.windows.held.clone().ok_or(EBADF)?;
        if world.windows.has_pending_delete(&world.fs) {
            return Err(DELETE_PENDING);
        }
        root.live_ino(&world.fs).ok_or(ENOENT)?;
        Ok(root)
    }
}

impl WindowsSys for SimWindows {
    fn now(&mut self) -> Timestamp {
        self.dirs.now()
    }

    fn uptime(&mut self) -> Duration {
        self.dirs.uptime()
    }

    fn stat_root_path(&mut self) -> Result<Stat, Errno> {
        let opened = self.dirs.open_root();
        let world = self.world.borrow();
        // <llm-prose>
        // If something is at the root's path, the deleted directory was somewhere else.
        // </llm-prose>
        let is_missing = world.root_ino().is_err();
        if is_missing && world.windows.has_pending_delete(&world.fs) {
            return Err(DELETE_PENDING);
        }
        drop(world);
        Ok(self.dirs.stat_dir(&opened?)?.stat)
    }

    fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
        let is_closed = self.world.borrow().windows.held.is_none();
        assert!(is_closed, "the caller closes the old handle first");
        let handle = self.dirs.open_root()?;
        // <llm-prose>
        // This doesn't stat the tree, because the real code gets the ID from the handle,
        // and only in a sync that opens it.
        // </llm-prose>
        let id = handle.stat(&self.world.borrow().fs).id;
        let mut world = self.world.borrow_mut();
        world.windows.held = Some(handle);
        Ok(OpenedRoot { id, file_system: world.windows.file_system })
    }

    fn close_handles(&mut self) {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // Closing the handle discards its unread events. If another directory is now at
        // the root's path, no report is owed for the old one.
        // </llm-prose>
        if !world.windows.hears(&world.fs, world.root_ino().ok()) {
            world.reports.clear();
        }
        // <llm-prose>
        // Volume settings, the journal, and remembered renames outlive the handle.
        // </llm-prose>
        let kernel = &mut world.windows;
        kernel.held = None;
        kernel.is_recording = false;
        kernel.request = Request::NotStarted;
        kernel.gathered.clear();
        kernel.has_overflowed = false;
    }

    fn start_request(&mut self) -> Result<(), Errno> {
        self.world.borrow_mut().enter_call(format_args!("start a request"))?;
        self.live_root()?;
        let mut world = self.world.borrow_mut();
        let kernel = &mut world.windows;
        if kernel.request != Request::NotStarted {
            return Ok(());
        }
        kernel.is_recording = true;
        if std::mem::take(&mut kernel.has_overflowed) {
            kernel.request = Request::Lost;
        } else if kernel.gathered.is_empty() {
            kernel.request = Request::Waiting;
        } else {
            kernel.request = Request::Completed(kernel.gathered.drain(..).collect());
        }
        Ok(())
    }

    fn take_packet(&mut self) -> Option<Packet> {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // An injected error simulates the outstanding request failing with that error.
        // </llm-prose>
        let entered = world.enter_call(format_args!("take a packet"));
        let request = std::mem::replace(&mut world.windows.request, Request::NotStarted);
        match (request, entered) {
            (Request::NotStarted, _) => None,
            (_, Err(error)) => Some(Packet::Failed(error)),
            (Request::Lost, Ok(())) => {
                world.overflows_read += 1;
                Some(Packet::Lost)
            }
            (Request::Completed(events), Ok(())) => Some(Packet::Events(events)),
            (Request::Waiting, Ok(())) => {
                let root = world.windows.held.as_ref()?;
                if root.live_ino(&world.fs).is_none() {
                    return Some(Packet::Failed(ENOENT));
                }
                world.windows.request = Request::Waiting;
                None
            }
        }
    }

    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
        let root = self.live_root()?;
        let long = &self.long_path(&root, path);
        let found = match long.split_last() {
            None => self.dirs.stat_dir(&root),
            Some((parent, name)) => self
                .dirs
                .open_parent(&root, &parent)
                .and_then(|parent| self.dirs.stat_in(&parent, &name)),
        };
        // <llm-prose>
        // Tests can inject "not found" for an existing file, which a real system doesn't
        // return. No listing has a short name, so for one, gander can treat that only as
        // an I/O error.
        // </llm-prose>
        let has_short_name = long != path;
        match found {
            Err(error) if has_short_name && error.kind() == ErrnoKind::Gone => {
                let world = self.world.borrow();
                let is_there = root
                    .live_ino(&world.fs)
                    .is_some_and(|root| world.fs.resolve_from(root, long).is_ok());
                Err(if is_there { EIO } else { error })
            }
            Err(error) => Err(error),
            Ok(found) => Ok(found.stat),
        }
    }

    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
        let root = self.live_root()?;
        let dir = self.dirs.open_dir(&root, path)?;
        let stat = self.dirs.stat_dir(&dir)?.stat;
        let mut reader = self.dirs.start_reading(&dir)?;
        let listing_ids = self.world.borrow().windows.listing_ids;
        let mut entries = Vec::new();
        while let Some(batch) = self.dirs.read_dir(&mut reader)? {
            // <llm-prose>
            // Each entry keeps its file ID even if the file is replaced or deleted later
            // in the listing.
            // </llm-prose>
            let id = match listing_ids {
                ListingIds::Right => {
                    reader.last.map(|ino| self.world.borrow().fs.listed_id(ino))
                }
                ListingIds::Missing => None,
            };
            entries.extend(
                batch.into_iter().map(|entry| WindowsEntry { name: entry.name, id }),
            );
        }
        Ok((stat, entries))
    }

    fn journal_state(&mut self) -> Result<JournalState, Errno> {
        let state = (|| {
            self.world.borrow_mut().enter_call(format_args!("ask the journal"))?;
            self.live_root()?;
            let world = self.world.borrow();
            let journal = world.windows.journal.as_ref().ok_or(JOURNAL_NOT_ACTIVE)?;
            Ok(JournalState { id: journal.id, first: journal.first, next: journal.next })
        })();
        self.note_journal_call(&state);
        state
    }

    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno> {
        let batch = (|| {
            self.world
                .borrow_mut()
                .enter_call(format_args!("read the journal from {from:?}"))?;
            self.live_root()?;
            let world = self.world.borrow();
            world.windows.journal.as_ref().ok_or(JOURNAL_NOT_ACTIVE)?.read(journal, from)
        })();
        self.note_journal_call(&batch);
        batch
    }
}

impl<S: WindowsSys> SimPlatform for Windows<S> {}
