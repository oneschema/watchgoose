// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! What the next result owes a caller, according to the simulated world.
//!
//! P1 applies only to paths unchanged during the sync, so the world also records a
//! [`Report`] for each change watchy has a sign of, and a result must list its path.
// </llm-prose>

use crate::hidden::Hidden;
use std::collections::BTreeSet;
use watchy_core::{path::RelPath, store::Store};

#[derive(Clone, Debug)]
pub(crate) struct Report {
    pub(crate) path: RelPath,
    pub(crate) sign: Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sign {
    // <llm-prose>
    /// Watchy must report this path even if nothing exists there anymore.
    // </llm-prose>
    Named,
    // <llm-prose>
    /// A directory above the path moved, so watchy reports the path only if it remembers
    /// it.
    // </llm-prose>
    Below,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Owed {
    due: Vec<Report>,
    // <llm-prose>
    /// Changes during event collection go here because the current sync may have missed
    /// them.
    // </llm-prose>
    due_later: Vec<Report>,
}

impl Owed {
    pub(crate) fn start_sync(
        &mut self,
        new: Vec<Report>,
        store: &Store,
        hidden: Option<&Hidden>,
    ) {
        let new = self.due_later.drain(..).chain(new).filter(|report| {
            !report.path.is_root()
                && hidden.is_none_or(|hidden| hidden.is_reported(&report.path))
        });
        self.due.extend(new.filter(|report| match report.sign {
            Sign::Named => true,
            Sign::Below => store.record(&report.path).is_some(),
        }));
    }

    pub(crate) fn events_collected(&mut self, new: Vec<Report>) {
        self.due_later.extend(new);
    }

    pub(crate) fn clear(&mut self) {
        self.due.clear();
        self.due_later.clear();
    }

    pub(crate) fn settle(&mut self, paths: &BTreeSet<RelPath>) {
        self.due.retain(|report| !paths.contains(&report.path));
        self.due_later.retain(|report| !paths.contains(&report.path));
    }

    pub(crate) fn overdue(&self, store: &Store) -> Option<&Report> {
        self.due.iter().find(|report| match report.sign {
            Sign::Named => true,
            // <llm-prose>
            // Watchy may have dropped the tombstone since then. A caller with a clock
            // older than that gets a fresh result.
            // </llm-prose>
            Sign::Below => store.record(&report.path).is_some(),
        })
    }
}
