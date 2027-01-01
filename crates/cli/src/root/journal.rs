// SPDX-License-Identifier: MPL-2.0

use gander::{
    Errno,
    stats::{JournalLosses, JournalStep, JournalUse, WatcherStats},
};
use std::path::{Component, Path};

#[derive(Debug, Default)]
pub(super) struct JournalLog {
    is_unusable: bool,
    losses: JournalLosses,
}

impl JournalLog {
    pub(super) fn note(&mut self, stats: &WatcherStats) -> Vec<JournalNews> {
        let mut news = Vec::new();
        if let Some(windows) = stats.windows {
            let before = self.losses;
            self.losses = windows.journal_losses;
            // <llm-prose>
            // `stats.journal` already reports `failed` and `came_back`.
            // </llm-prose>
            let JournalLosses {
                made_again,
                dropped_records,
                behind,
                failed: _,
                came_back: _,
            } = self.losses;
            news.extend(
                [
                    (made_again, before.made_again, "it was deleted and created again"),
                    (
                        dropped_records,
                        before.dropped_records,
                        "it has dropped records that watchgoose hadn't read yet",
                    ),
                    (behind, before.behind, "it has gone back to an earlier position"),
                ]
                .into_iter()
                .filter(|(now, before, _)| now > before)
                .map(|(_, _, reason)| JournalNews::Lost(reason)),
            );
        }
        match stats.journal {
            JournalUse::Unusable { step, error } if !self.is_unusable => {
                self.is_unusable = true;
                news.push(JournalNews::Unusable { step, error });
            }
            JournalUse::Reading if self.is_unusable => {
                self.is_unusable = false;
                news.push(JournalNews::WorksAgain);
            }
            // <llm-prose>
            // `NotNeeded` also occurs when the root temporarily can't be opened, so we
            // keep `is_unusable` set in case the journal is still unusable when the root
            // comes back.
            // </llm-prose>
            JournalUse::Unusable { .. } | JournalUse::Reading | JournalUse::NotNeeded => {
            }
        }
        news
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JournalNews {
    Unusable { step: JournalStep, error: Errno },
    WorksAgain,
    Lost(&'static str),
}

pub(super) fn describe_unusable(root: &Path, step: JournalStep, error: Errno) -> String {
    // <llm-prose>
    /// Win32's `ERROR_JOURNAL_NOT_ACTIVE`.
    // </llm-prose>
    const NO_JOURNAL: i32 = 1179;

    let volume = match root.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().display().to_string(),
        Some(
            Component::RootDir
            | Component::CurDir
            | Component::ParentDir
            | Component::Normal(_),
        )
        | None => "the volume".to_owned(),
    };
    let advice = if error.raw() == NO_JOURNAL {
        format!(
            "To turn it on, run `fsutil usn createjournal m=33554432 a=8388608 {volume}` as \
             administrator"
        )
    } else {
        "Watchgoose keeps trying to use it".to_owned()
    };
    format!(
        "the change journal of {volume} {}: {error}. A change can be missed if its directory is \
         renamed at the same moment. {advice}",
        match step {
            JournalStep::Ask => "isn't available",
            JournalStep::Read => "can't be read",
        }
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gander::{
        ErrnoKind,
        stats::{FileSystem, WindowsStats},
    };

    const NO_JOURNAL: Errno = Errno::new(ErrnoKind::Other, 1179);
    const DENIED: Errno = Errno::new(ErrnoKind::Denied, 5);

    fn stats(journal: JournalUse, journal_losses: JournalLosses) -> WatcherStats {
        let windows = WindowsStats {
            file_system: FileSystem::Ntfs,
            listings_without_ids: false,
            journal_losses,
        };
        WatcherStats { journal, windows: Some(windows), ..WatcherStats::default() }
    }

    #[test]
    fn a_journal_that_stays_unusable_is_reported_once() {
        let mut log = JournalLog::default();
        let mut note = |journal| log.note(&stats(journal, JournalLosses::default()));
        let unusable = |step, error| JournalUse::Unusable { step, error };
        let missing = unusable(JournalStep::Ask, NO_JOURNAL);
        let denied = unusable(JournalStep::Read, DENIED);

        assert_eq!(note(JournalUse::Reading), []);
        let news = JournalNews::Unusable { step: JournalStep::Ask, error: NO_JOURNAL };
        assert_eq!(note(missing), [news]);
        for journal in [missing, denied, JournalUse::NotNeeded, missing] {
            assert_eq!(note(journal), [], "{journal:?}");
        }
        assert_eq!(note(JournalUse::Reading), [JournalNews::WorksAgain]);
        assert_eq!(note(JournalUse::Reading), []);
        let news = JournalNews::Unusable { step: JournalStep::Read, error: DENIED };
        assert_eq!(note(denied), [news]);
    }

    #[test]
    fn each_new_loss_is_reported_once() {
        let mut log = JournalLog::default();
        let mut note = |losses| log.note(&stats(JournalUse::Reading, losses));
        assert_eq!(note(JournalLosses::default()), []);
        let made_again = JournalLosses { made_again: 1, ..JournalLosses::default() };
        let dropped = JournalLosses { dropped_records: 2, ..made_again };
        let behind = JournalLosses { behind: 1, ..dropped };
        let reasons = [
            "it was deleted and created again",
            "it has dropped records that watchgoose hadn't read yet",
            "it has gone back to an earlier position",
        ];
        for (losses, reason) in [made_again, dropped, behind].into_iter().zip(reasons) {
            assert_eq!(note(losses), [JournalNews::Lost(reason)]);
            assert_eq!(note(losses), []);
        }
        let more = JournalLosses {
            made_again: 2,
            dropped_records: 3,
            behind: 2,
            ..JournalLosses::default()
        };
        assert_eq!(note(more), reasons.map(JournalNews::Lost));
        assert_eq!(note(JournalLosses { failed: 1, came_back: 1, ..more }), []);
    }

    #[test]
    fn a_system_without_journals_has_no_news() {
        assert_eq!(JournalLog::default().note(&WatcherStats::default()), []);
    }

    #[test]
    fn the_advice_depends_on_the_error() {
        let root = Path::new("/root");
        let missing = describe_unusable(root, JournalStep::Ask, NO_JOURNAL);
        assert!(missing.contains("fsutil usn createjournal"), "{missing}");
        let denied = describe_unusable(root, JournalStep::Read, DENIED);
        assert!(denied.contains("can't be read"), "{denied}");
        assert!(!denied.contains("fsutil"), "{denied}");
    }
}
