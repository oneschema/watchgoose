// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::seen::Seen,
    fs::{Object, SimFs},
};
use std::collections::BTreeMap;
use watchgoose_core::{
    platform::JournalUse,
    stat::{FileKind, Stat, Timestamp},
};

#[derive(Clone, Debug)]
pub(super) struct WindowsExcuses {
    // <llm-prose>
    /// Journal state at two points: before the last sync began, and after it collected
    /// its events.
    // </llm-prose>
    pub(super) journal: [JournalUse; 2],
    // <llm-prose>
    /// Timestamps ReFS wrote to directories since the last check without an event or
    /// usable journal record. The excuse holds only while the directory still has that
    /// exact timestamp.
    // </llm-prose>
    pub(super) late_times: BTreeMap<Object, Timestamp>,
}

impl WindowsExcuses {
    pub(super) fn new() -> Self {
        Self { journal: [JournalUse::NotNeeded; 2], late_times: BTreeMap::new() }
    }

    // <llm-prose>
    /// Checking only after the barrier would excuse a platform that gives up without
    /// looking at everything, and a journal that recovers later helps only the next sync.
    // </llm-prose>
    pub(super) fn reads_journal(&self) -> bool {
        self.journal.iter().any(|journal| match journal {
            JournalUse::Reading => true,
            JournalUse::NotNeeded | JournalUse::Unusable { .. } => false,
        })
    }

    pub(super) fn has_only_late_times(
        &self,
        fs: &SimFs,
        expected: &Seen,
        actual: &Seen,
    ) -> bool {
        let (
            Seen::Known { stat, listing_error },
            Seen::Known { stat: seen, listing_error: seen_error },
        ) = (expected, actual)
        else {
            return false;
        };
        let late_time = fs.object_of(stat).and_then(|dir| self.late_times.get(&dir));
        let with_real_times = Stat { mtime: stat.mtime, ctime: stat.ctime, ..*seen };
        stat.kind == FileKind::Dir
            && late_time == Some(&stat.mtime)
            && with_real_times == *stat
            && listing_error == seen_error
    }
}
