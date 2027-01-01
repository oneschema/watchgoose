// SPDX-License-Identifier: MPL-2.0

use gander::{
    RelPath,
    view::{Doubts, Tick, View},
};
use std::collections::BTreeMap;

// <llm-prose>
/// Unsent paths that changed before an asserted state that drops changes began.
///
/// To drop changes made during an asserted state, a subscription advances its tick past
/// it. That would also skip earlier changes, so it saves their paths here first. Keeping
/// the state's start and end ticks wouldn't be enough, because watchgoose remembers only
/// the ticks of a path's last two changes.
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeldChanges {
    // <llm-prose>
    /// Changes through a path's tick have been sent or dropped, so `new` in a message
    /// checks whether the file was created after that tick.
    // </llm-prose>
    paths: BTreeMap<RelPath, Tick>,
    oldest: Option<Tick>,
}

impl HeldChanges {
    // <llm-prose>
    /// Saves paths that changed after `since`, up to and including `through`, to send
    /// later. `since` is the tick through which the subscription has sent or dropped
    /// changes, and `through` is when the asserted state began.
    ///
    /// A path whose last two changes are both newer than `through` is also saved, because
    /// watchgoose can't tell whether it changed earlier too. If watchgoose has forgotten
    /// a deletion newer than `since` or [`Self::oldest`], this clears the saved paths,
    /// and the client later receives a complete list.
    // </llm-prose>
    pub fn hold(
        &mut self,
        view: &View,
        since: Tick,
        through: Tick,
        directory_changes: bool,
    ) {
        let oldest = self.oldest.map_or(since, |oldest| oldest.min(since));
        if oldest < view.forgotten().through.tick {
            self.oldest = Some(oldest);
            self.paths.clear();
            return;
        }
        // <llm-prose>
        // This doesn't check `through`. If the root itself changed only after `through`,
        // the client gets at most one extra message.
        // </llm-prose>
        let mut is_needed =
            directory_changes && view.has_unnamed_root_changes_since(since);
        let changed = view
            .changed_after_tick(since, Doubts::Include)
            .filter(|(path, file)| {
                // <llm-prose>
                // A file with a doubt may have changed again. A later check could
                // announce it during the state, and the subscription could drop it.
                // </llm-prose>
                !path.is_root()
                    && (file.may_have_changed_between(since, through) || file.has_doubt())
            })
            .map(|(path, _)| path);
        for path in changed {
            is_needed = true;
            // <llm-prose>
            // Overwriting an earlier held tick with `since` could later report a file the
            // client has never seen with `new` set to `false`.
            // </llm-prose>
            self.paths.entry(path).or_insert(since);
        }
        if is_needed {
            self.oldest = Some(oldest);
        }
    }

    // <llm-prose>
    /// Returns the tick after which unsent changes are waiting, or `None` if none are.
    ///
    /// This can be `Some` even with no held paths: either the client needs a complete
    /// list, or the root itself changed and the client asked to hear about it.
    // </llm-prose>
    pub fn oldest(&self) -> Option<Tick> {
        self.oldest
    }

    pub fn contains(&self, path: &RelPath) -> bool {
        self.paths.contains_key(path)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&RelPath, Tick)> {
        self.paths.iter().map(|(path, since)| (path, *since))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::registry::testing::{TestRoot, block};
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    #[test]
    fn a_forgotten_deletion_means_that_a_complete_list_is_needed() {
        let test = TestRoot::new();
        let root = &test.root;
        let path = root.path().join("file");
        fs::write(&path, "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        fs::remove_file(&path).expect("file removed");
        block(root.sync_fully(None)).expect("the root can be read");
        block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");

        let view = root.view_for_test();
        let forgotten = view.forgotten().through.tick;
        let mut held = HeldChanges::default();
        held.hold(&view, forgotten, view.last_change(), false);
        assert_eq!(held.oldest(), None);
        let earlier = Tick(forgotten.0 - 1);
        held.hold(&view, earlier, view.last_change(), false);
        assert_eq!(held.oldest(), Some(earlier));
    }

    #[test]
    fn a_change_to_the_root_itself_only_counts_for_clients_that_ask_for_it() {
        let test = TestRoot::new();
        let root = &test.root;
        block(root.sync_fully(None)).expect("the root can be read");
        let since = root.latest_clock().tick;
        let permissions = fs::Permissions::from_mode(0o711);
        fs::set_permissions(root.path(), permissions).expect("mode set");
        block(root.sync_fully(None)).expect("the root can be read");

        let view = root.view_for_test();
        assert!(view.has_unnamed_root_changes_since(since));
        for (directory_changes, oldest) in [(false, None), (true, Some(since))] {
            let mut held = HeldChanges::default();
            held.hold(&view, since, view.last_change(), directory_changes);
            assert_eq!((held.oldest(), held.iter().count()), (oldest, 0));
        }
    }

    #[test]
    fn a_complete_list_replaces_all_held_paths() {
        let test = TestRoot::new();
        let root = &test.root;
        let path = root.path().join("file");
        let mut held = HeldChanges::default();
        let mut hold = |since: Tick| {
            let view = root.view_for_test();
            held.hold(&view, since, view.last_change(), false);
            (held.oldest(), held.iter().count())
        };
        fs::write(&path, "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        let (oldest, paths) = hold(Tick(1));
        assert_eq!(oldest, Some(Tick(1)));
        assert!(paths > 0);
        fs::remove_file(&path).expect("file removed");
        block(root.sync_fully(None)).expect("the root can be read");
        block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");
        let now = root.latest_clock().tick;
        assert_eq!(hold(now), (Some(Tick(1)), 0));
    }
}
