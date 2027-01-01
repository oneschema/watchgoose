// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! What the next result owes a caller, according to the simulated world.
//!
//! P1 applies only to paths unchanged during the sync, so the world also records a
//! [`Report`] for each change gander has a sign of, and a result must list its path.
// </llm-prose>

use crate::{
    fsevents::EventNumber,
    hidden::Hidden,
    world::{NameChange, World},
};
use std::collections::BTreeSet;
use watchgoose_core::{path::RelPath, ports::AssociationId, store::Store};

#[derive(Clone, Debug)]
pub(crate) struct Report {
    pub(crate) path: RelPath,
    pub(crate) sign: Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sign {
    // <llm-prose>
    /// Gander must report this path even if nothing exists there anymore.
    // </llm-prose>
    Named,
    NamedBy(EventNumber),
    Modified,
    // <llm-prose>
    /// A short name can lead nowhere if a name in the path changes during the sync, and
    /// then the next result must list the path.
    // </llm-prose>
    ByShortName,
    Association(AssociationId),
    // <llm-prose>
    /// Gander removed the association before reading the event, leaving the path
    /// uncovered until a background check looks at it.
    // </llm-prose>
    ThrownAway(AssociationId),
    // <llm-prose>
    /// Only the Windows volume's change journal has this change. The path must be in the
    /// view.
    // </llm-prose>
    InJournal,
    // <llm-prose>
    /// A directory above the path moved, so gander reports the path only if it remembers
    /// it.
    // </llm-prose>
    Below(Option<EventNumber>),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Owed {
    due: Vec<Report>,
    // <llm-prose>
    /// Changes during event collection go here because the current sync may have missed
    /// them.
    // </llm-prose>
    due_later: Vec<Report>,
    undelivered: BTreeSet<EventNumber>,
    name_changes_before: usize,
}

impl Owed {
    // <llm-prose>
    /// When a path's event was thrown away and the path is as before, gander sees no change
    /// there, so nothing is owed.
    // </llm-prose>
    pub(crate) fn forget_undone(&mut self, world: &World) {
        let as_before = world.as_before();
        let is_undone = |report: &Report| match report.sign {
            Sign::ThrownAway(id) => {
                as_before.contains(&report.path)
                    || world.ports.was_about_volume(&world.fs, id)
            }
            Sign::Named
            | Sign::NamedBy(_)
            | Sign::Modified
            | Sign::ByShortName
            | Sign::Association(_)
            | Sign::InJournal
            | Sign::Below(_) => false,
        };
        self.due.retain(|report| !is_undone(report));
        self.due_later.retain(|report| !is_undone(report));
    }

    pub(crate) fn start_sync(
        &mut self,
        new: Vec<Report>,
        name_changes_before: usize,
        store: &Store,
        hidden: Option<&Hidden>,
    ) {
        self.name_changes_before = name_changes_before;
        let new = self.due_later.drain(..).chain(new).filter(|report| {
            !report.path.is_root()
                && hidden.is_none_or(|hidden| hidden.is_reported(&report.path))
        });
        self.due.extend(new.filter(|report| match report.sign {
            Sign::Named | Sign::NamedBy(_) => true,
            Sign::Modified | Sign::ByShortName => {
                let is_unopened = store.unopened_at(&report.path);
                store.get(&report.path).is_some() && is_unopened.is_none()
            }
            Sign::Association(_) | Sign::ThrownAway(_) | Sign::InJournal => {
                store.get(&report.path).is_some()
            }
            Sign::Below(_) => store.record(&report.path).is_some(),
        }));
    }

    pub(crate) fn events_collected(
        &mut self,
        new: Vec<Report>,
        undelivered: BTreeSet<EventNumber>,
    ) {
        self.due_later.extend(new);
        self.undelivered = undelivered;
    }

    // <llm-prose>
    /// The result of the sync that is running may be the only one to list a `ThrownAway`
    /// or `InJournal` change, if nothing that names the file is left after gander looks
    /// at it. Those reports go into `due_later` so the current sync's result can still
    /// settle them, and only the other reports are returned for the next sync.
    // </llm-prose>
    pub(crate) fn files_read(
        &mut self,
        mut new: Vec<Report>,
        thrown_away: &BTreeSet<AssociationId>,
        world: &World,
    ) -> Vec<Report> {
        for report in self.due_later.iter_mut().chain(&mut new) {
            if let Sign::Association(id) = report.sign
                && thrown_away.contains(&id)
            {
                report.sign = Sign::ThrownAway(id);
            }
        }
        self.due_later.extend(new.extract_if(.., |report| match report.sign {
            Sign::ThrownAway(_) | Sign::InJournal => true,
            Sign::Named
            | Sign::NamedBy(_)
            | Sign::Modified
            | Sign::ByShortName
            | Sign::Association(_)
            | Sign::Below(_) => false,
        }));
        self.forget_undone(world);
        new
    }

    // <llm-prose>
    /// Removes all `InJournal` reports and returns their paths.
    ///
    /// Call this if gander lost track of the journal. Gander then looks at every file and
    /// only reports those whose metadata changed.
    // </llm-prose>
    pub(crate) fn forget_journal(&mut self) -> Vec<RelPath> {
        let is_in_journal = |report: &mut Report| report.sign == Sign::InJournal;
        let due = self.due.extract_if(.., is_in_journal);
        let due_later = self.due_later.extract_if(.., is_in_journal);
        due.chain(due_later).map(|report| report.path).collect()
    }

    pub(crate) fn clear(&mut self) {
        self.due.clear();
        self.due_later.clear();
    }

    pub(crate) fn settle(&mut self, paths: &BTreeSet<RelPath>) {
        self.due.retain(|report| !paths.contains(&report.path));
        self.due_later.retain(|report| !paths.contains(&report.path));
    }

    pub(crate) fn overdue(
        &self,
        store: &Store,
        name_changes: &[NameChange],
        reads_journal: bool,
        looks_at_uncovered: bool,
    ) -> Option<&Report> {
        let is_delivered = |event: EventNumber| !self.undelivered.contains(&event);
        self.due.iter().find(|report| match report.sign {
            Sign::Named | Sign::Modified | Sign::Association(_) => true,
            Sign::NamedBy(event) => is_delivered(event),
            Sign::ByShortName => {
                let mut during = name_changes[self.name_changes_before..].iter();
                !during.any(|change| report.path.is_at_or_below(&change.path))
            }
            Sign::InJournal => reads_journal,
            Sign::ThrownAway(_) => looks_at_uncovered,
            // <llm-prose>
            // Gander may have dropped the tombstone since then. A caller with a clock
            // older than that gets a fresh result.
            // </llm-prose>
            Sign::Below(event) => {
                event.is_none_or(is_delivered) && store.record(&report.path).is_some()
            }
        })
    }
}
