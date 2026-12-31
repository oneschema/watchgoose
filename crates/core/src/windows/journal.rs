// SPDX-License-Identifier: MPL-2.0

use super::WindowsSys;
use crate::{
    errno::{Errno, ErrnoKind, JOURNAL_STUCK},
    platform::{
        ChangedDirs, ChangedFiles, JournalLosses, JournalStep, JournalUse, ListedId,
    },
    stat::{DeviceId, FileId},
};
use std::{collections::BTreeMap, mem, time::Duration};

#[derive(Clone, Debug)]
pub(super) struct JournalReader {
    journal: Journal,
    has_lost_track: bool,
    pub(super) losses: JournalLosses,
}

impl JournalReader {
    pub(super) fn new() -> Self {
        Self {
            journal: Journal::NotNeeded,
            has_lost_track: false,
            losses: JournalLosses::default(),
        }
    }

    pub(super) fn start<S: WindowsSys>(&mut self, sys: &mut S) {
        self.has_lost_track = false;
        let pause = JOURNAL_RETRY_INTERVAL;
        self.journal = match sys.journal_state() {
            Ok(state) => Journal::from_state(state, pause),
            Err(error) => Journal::Unusable {
                step: JournalStep::Ask,
                error,
                asked_at: sys.uptime(),
                pause,
            },
        };
    }

    pub(super) fn stop(&mut self) {
        self.journal = Journal::NotNeeded;
    }

    // <llm-prose>
    /// Journal errors never fail the barrier, because events are an independent source.
    // </llm-prose>
    pub(super) fn ask<S: WindowsSys>(&mut self, sys: &mut S) {
        match self.journal {
            Journal::NotNeeded => {}
            Journal::Reading { id, next, pause_if_it_fails, .. } => {
                match sys.journal_state() {
                    Ok(state) => match state.gap(id, next) {
                        None => {
                            let target = state.next;
                            self.journal =
                                Journal::Reading { id, next, target, pause_if_it_fails };
                        }
                        Some(gap) => self.skip_gap(state, gap, pause_if_it_fails),
                    },
                    Err(error) => {
                        self.give_up(sys, JournalStep::Ask, error, pause_if_it_fails);
                    }
                }
            }
            Journal::Unusable { asked_at, pause, .. } => {
                // <llm-prose>
                // A failed journal can recover later (for example, if it's recreated), so
                // we retry it infrequently to keep repeated failures cheap.
                // </llm-prose>
                let now = sys.uptime();
                if now.saturating_sub(asked_at) >= pause {
                    self.retry(sys, now, pause);
                }
            }
        }
    }

    fn retry<S: WindowsSys>(&mut self, sys: &mut S, now: Duration, pause: Duration) {
        match Self::try_to_read(sys) {
            Ok(state) => {
                let longer = (pause * 2).min(LONGEST_JOURNAL_PAUSE);
                self.skip_gap(state, JournalGap::CameBack, longer);
            }
            Err((step, error)) => {
                self.journal = Journal::Unusable { step, error, asked_at: now, pause };
            }
        }
    }

    // <llm-prose>
    // A journal can report its state and still refuse reads, so we treat it as usable
    // again only once reading from its end succeeds too.
    // </llm-prose>
    fn try_to_read<S: WindowsSys>(
        sys: &mut S,
    ) -> Result<JournalState, (JournalStep, Errno)> {
        let state = sys.journal_state().map_err(|error| (JournalStep::Ask, error))?;
        sys.read_journal(state.id, state.next)
            .map_err(|error| (JournalStep::Read, error))?;
        Ok(state)
    }

    pub(super) fn has_unread(&self) -> bool {
        let has_unread = match self.journal {
            Journal::Reading { next, target, .. } => next < target,
            Journal::NotNeeded | Journal::Unusable { .. } => false,
        };
        self.has_lost_track || has_unread
    }

    pub(super) fn next_part<S: WindowsSys>(
        &mut self,
        sys: &mut S,
        dev: DeviceId,
    ) -> Option<ChangedDirs> {
        if mem::take(&mut self.has_lost_track) {
            return Some(ChangedDirs::All);
        }
        let Journal::Reading { id, next, target, pause_if_it_fails } = self.journal
        else {
            return None;
        };
        if next >= target {
            return None;
        }
        match Self::read_once(sys, id, next, dev) {
            Ok((dirs, next)) => {
                let pause_if_it_fails = JOURNAL_RETRY_INTERVAL;
                self.journal = Journal::Reading { id, next, target, pause_if_it_fails };
                Some(ChangedDirs::Ids(dirs))
            }
            Err(error) => {
                // <llm-prose>
                // Between `ask` and `read_once`, the journal can drop the record at our
                // position or be recreated. Checking its state again distinguishes such a
                // gap from a failure we should give up on.
                // </llm-prose>
                let state = sys.journal_state().ok();
                let gap = state.and_then(|state| Some((state, state.gap(id, next)?)));
                match gap {
                    Some((state, gap)) => {
                        self.skip_gap(state, gap, pause_if_it_fails);
                    }
                    None => {
                        self.give_up(sys, JournalStep::Read, error, pause_if_it_fails);
                    }
                }
                self.has_lost_track = false;
                Some(ChangedDirs::All)
            }
        }
    }

    fn read_once<S: WindowsSys>(
        sys: &mut S,
        journal: JournalId,
        from: Usn,
        dev: DeviceId,
    ) -> Result<(BTreeMap<FileId, ChangedFiles>, Usn), Errno> {
        let batch = sys.read_journal(journal, from)?;
        // <llm-prose>
        // Without this check, a journal that doesn't advance would keep the engine
        // looping.
        // </llm-prose>
        if batch.next <= from {
            return Err(Errno::new(ErrnoKind::Other, JOURNAL_STUCK));
        }
        let mut dirs: BTreeMap<FileId, ChangedFiles> = BTreeMap::new();
        for record in batch.records {
            let ListedId { ino, ino_high } = record.parent;
            let parent = FileId { dev, ino, ino_high };
            dirs.entry(parent).or_insert_with(ChangedFiles::none).add(record.file);
        }
        Ok((dirs, batch.next))
    }

    // <llm-prose>
    /// We capture `state` before the engine looks at every file, so any change those
    /// looks miss has a record after the new position.
    // </llm-prose>
    fn skip_gap(
        &mut self,
        state: JournalState,
        gap: JournalGap,
        pause_if_it_fails: Duration,
    ) {
        self.journal = Journal::from_state(state, pause_if_it_fails);
        let losses = &mut self.losses;
        let count = match gap {
            JournalGap::MadeAgain => &mut losses.made_again,
            JournalGap::DroppedRecords => &mut losses.dropped_records,
            JournalGap::Behind => &mut losses.behind,
            JournalGap::CameBack => &mut losses.came_back,
        };
        *count += 1;
        self.has_lost_track = true;
    }

    fn give_up<S: WindowsSys>(
        &mut self,
        sys: &mut S,
        step: JournalStep,
        error: Errno,
        pause: Duration,
    ) {
        let asked_at = sys.uptime();
        self.journal = Journal::Unusable { step, error, asked_at, pause };
        self.losses.failed += 1;
        self.has_lost_track = true;
    }

    pub(super) fn usage(&self) -> JournalUse {
        match self.journal {
            Journal::NotNeeded => JournalUse::NotNeeded,
            Journal::Reading { .. } => JournalUse::Reading,
            Journal::Unusable { step, error, .. } => JournalUse::Unusable { step, error },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Journal {
    NotNeeded,
    // <llm-prose>
    /// - `next`: every record below this `Usn` has been read, or predates the last read
    ///   of the tree.
    /// - `target`: the journal's next `Usn` as of the last state check.
    /// - `pause_if_it_fails`: doubles when a journal comes back and fails before a single
    ///   read succeeds, because each such round looks at every file.
    // </llm-prose>
    Reading {
        id: JournalId,
        next: Usn,
        target: Usn,
        pause_if_it_fails: Duration,
    },
    Unusable {
        step: JournalStep,
        error: Errno,
        asked_at: Duration,
        pause: Duration,
    },
}

impl Journal {
    fn from_state(state: JournalState, pause_if_it_fails: Duration) -> Self {
        let JournalState { id, next, .. } = state;
        Self::Reading { id, next, target: next, pause_if_it_fails }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JournalGap {
    MadeAgain,
    DroppedRecords,
    Behind,
    CameBack,
}

// <llm-prose>
/// Identifier assigned to a volume's change journal at creation.
///
/// If a journal is deleted and recreated, it receives a new ID and restarts its record
/// numbering.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalId(pub u64);

// <llm-prose>
/// A record's position in a change journal (Windows' update sequence number). Later
/// records have higher values.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Usn(pub i64);

// <llm-prose>
/// State returned by `WindowsSys::journal_state`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalState {
    pub id: JournalId,
    // <llm-prose>
    /// The oldest record still in the journal.
    // </llm-prose>
    pub first: Usn,
    // <llm-prose>
    /// The `Usn` the next record will receive. Every existing record is below it.
    // </llm-prose>
    pub next: Usn,
}

impl JournalState {
    fn gap(&self, id: JournalId, position: Usn) -> Option<JournalGap> {
        if self.id != id {
            Some(JournalGap::MadeAgain)
        } else if self.first > position {
            Some(JournalGap::DroppedRecords)
        } else if self.next < position {
            Some(JournalGap::Behind)
        } else {
            None
        }
    }
}

// <llm-prose>
/// One batch returned by `WindowsSys::read_journal`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalBatch {
    // <llm-prose>
    /// Position for the next read. One read can stop before the journal ends.
    // </llm-prose>
    pub next: Usn,
    // <llm-prose>
    /// Every record read, regardless of reason.
    // </llm-prose>
    pub records: Vec<JournalRecord>,
}

// <llm-prose>
/// The parts of a change journal record watchy uses: the file and a parent directory.
///
/// Journal records don't include paths. For a name change, `parent` is the directory the
/// name is or was in. For a change to a file's contents or attributes, `parent` is the
/// directory of the file's first name, whichever name the program used (measured on NTFS
/// and ReFS).
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalRecord {
    pub file: ListedId,
    pub parent: ListedId,
}

pub(super) const LONGEST_JOURNAL_PAUSE: Duration = Duration::from_secs(16 * 60);

pub(super) const JOURNAL_RETRY_INTERVAL: Duration = Duration::from_secs(30);
