// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Uncovered paths and why they are uncovered.
//!
//! A path is _covered_ when events report every change to it apart from the known limits
//! in `docs/design.md`, and _uncovered_ otherwise.
// </llm-prose>

use crate::{errno::Errno, path::RelPath, platform::Scope};
use std::{
    array,
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

// <llm-prose>
/// Why a path is _uncovered_, meaning events don't report every change to it.
///
/// For every reason except `Unsettled`, `Unregistered`, and `UnreportedDeletes`, every
/// query with the default sync mode looks at the path so its result is right. Those three
/// reasons make up for defects in the system, so only _background checks_ (see
/// [`crate::platform`]) look at them (see [`looked_at_by`](Self::looked_at_by)), and a
/// query can miss a change until the next check.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Uncovered {
    // <llm-prose>
    /// Watching the path failed with this error. For example:
    ///
    /// - `ENOSPC` on Linux when `fs.inotify.max_user_watches` is reached.
    /// - `EAGAIN` on illumos when the event port is at or near `process.max-port-events`.
    // </llm-prose>
    Refused(Errno),
    // <llm-prose>
    /// The path is on a file system that can change without events (such as NFS or FUSE)
    /// or whose type watchy doesn't recognize. On macOS, this also applies to directories
    /// on a different volume than the cookie files.
    // </llm-prose>
    NoEvents,
    // <llm-prose>
    /// Watchy couldn't stat the path or list the directory.
    // </llm-prose>
    Unreadable,
    // <llm-prose>
    /// The file has several hard links, or had them while at this path. Events name only
    /// the link that the program used.
    // </llm-prose>
    SeveralLinks,
    // <llm-prose>
    /// This path is a mount point below the root, and events don't report every change to
    /// it. Only Linux uses this reason.
    // </llm-prose>
    MountPoint,
    // <llm-prose>
    /// Watchy doesn't treat the path as covered yet because a change in progress when
    /// watching starts may not generate an event. Only illumos uses this reason, and it
    /// can take a long time to go away or never go away.
    // </llm-prose>
    Unsettled,
    // <llm-prose>
    /// The directory isn't registered in a kqueue, which watchy uses because FSEvents
    /// misses some file removals. Only macOS uses this reason.
    // </llm-prose>
    Unregistered,
    // <llm-prose>
    /// Entries in the directory kept disappearing during one sync, so a later sync lists
    /// it.
    // </llm-prose>
    KeepsChanging,
    // <llm-prose>
    /// The directory is on a Windows volume that can delete a name without an event, such
    /// as ReFS while another file handle to the deleted file or directory itself is open.
    /// Only Windows uses this reason, for every directory on a non-NTFS file system.
    // </llm-prose>
    UnreportedDeletes,
}

impl Uncovered {
    pub(crate) fn scope(self) -> Scope {
        match self {
            Self::Refused(_)
            | Self::NoEvents
            | Self::SeveralLinks
            | Self::MountPoint
            | Self::Unsettled
            | Self::KeepsChanging => Scope::Shallow,
            // <llm-prose>
            // A stat is enough because the engine lists an `Unreadable` directory after a
            // successful stat, and an `Unregistered` one when its ctime changes.
            // </llm-prose>
            Self::Unreadable | Self::Unregistered => Scope::Stat,
            Self::UnreportedDeletes => Scope::Listing,
        }
    }

    pub fn looked_at_by(self) -> LookedAtBy {
        match self {
            Self::Refused(_)
            | Self::NoEvents
            | Self::Unreadable
            | Self::SeveralLinks
            | Self::MountPoint
            | Self::KeepsChanging => LookedAtBy::QueriesAndChecks,
            Self::Unsettled | Self::Unregistered | Self::UnreportedDeletes => {
                LookedAtBy::OnlyChecks
            }
        }
    }
}

// <llm-prose>
/// Which syncs look at an uncovered path to find changes without events.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LookedAtBy {
    // <llm-prose>
    /// Only background checks, so a query can miss a change until the next check.
    // </llm-prose>
    OnlyChecks,
    // <llm-prose>
    /// Background checks and every query with the default sync mode.
    // </llm-prose>
    QueriesAndChecks,
}

// <llm-prose>
// Each sync publishes a snapshot of the uncovered paths, so we hash them into groups and
// copy only the affected group on a later change.
// </llm-prose>
const GROUPS: usize = 64;

type Group = BTreeMap<RelPath, Uncovered>;

// <llm-prose>
/// Uncovered paths for one root, each with a single reason.
///
/// Not every file that can change without events is listed. For example, on Linux an NFS
/// directory is recorded, not its files.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct UncoveredPaths {
    groups: Arc<[Arc<Group>; GROUPS]>,
    counts: BTreeMap<Uncovered, usize>,
}

impl Default for UncoveredPaths {
    fn default() -> Self {
        let empty = Arc::new(Group::new());
        Self {
            groups: Arc::new(array::from_fn(|_| empty.clone())),
            counts: BTreeMap::new(),
        }
    }
}

impl UncoveredPaths {
    pub fn get(&self, path: &RelPath) -> Option<Uncovered> {
        if self.is_empty() {
            return None;
        }
        self.groups[Self::group_of(path)].get(path).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&RelPath, Uncovered)> {
        let paths = self.groups.iter().flat_map(|group| group.iter());
        paths.map(|(path, reason)| (path, *reason))
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    // <llm-prose>
    /// Returns the count of uncovered paths for each reason, including paths hidden with
    /// `Visibility::Hidden`.
    // </llm-prose>
    pub fn counts(&self) -> &BTreeMap<Uncovered, usize> {
        &self.counts
    }

    pub(crate) fn insert(&mut self, path: RelPath, reason: Uncovered) {
        if self.get(&path) == Some(reason) {
            return;
        }
        let old = self.group_mut(&path).insert(path, reason);
        *self.counts.entry(reason).or_default() += 1;
        self.uncount(old);
    }

    // <llm-prose>
    /// An existing reason is usually more specific about the cause, so we replace it only
    /// if the new reason is looked at by more syncs, or by the same syncs with a wider
    /// scope.
    // </llm-prose>
    pub(crate) fn insert_if_wider(&mut self, path: RelPath, reason: Uncovered) {
        let reach = |reason: Uncovered| (reason.looked_at_by(), reason.scope());
        if self.get(&path).is_none_or(|old| reach(old) < reach(reason)) {
            self.insert(path, reason);
        }
    }

    // <llm-prose>
    /// We don't replace `Refused` here because the user can often fix it, for example by
    /// raising a limit.
    // </llm-prose>
    pub(crate) fn note_several_links(&mut self, path: RelPath) {
        match self.get(&path) {
            Some(Uncovered::Refused(_)) => {}
            Some(
                Uncovered::NoEvents
                | Uncovered::Unreadable
                | Uncovered::SeveralLinks
                | Uncovered::MountPoint
                | Uncovered::Unsettled
                | Uncovered::Unregistered
                | Uncovered::KeepsChanging
                | Uncovered::UnreportedDeletes,
            )
            | None => self.insert(path, Uncovered::SeveralLinks),
        }
    }

    pub(crate) fn remove(&mut self, path: &RelPath) {
        if self.get(path).is_some() {
            let old = self.group_mut(path).remove(path);
            self.uncount(old);
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_all_groups(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.groups, &other.groups)
    }

    fn group_of(path: &RelPath) -> usize {
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        (hasher.finish() % GROUPS as u64) as usize
    }

    // <llm-prose>
    /// This clones a group shared with a snapshot, so call it only when the group will
    /// change.
    // </llm-prose>
    fn group_mut(&mut self, path: &RelPath) -> &mut Group {
        Arc::make_mut(&mut Arc::make_mut(&mut self.groups)[Self::group_of(path)])
    }

    fn uncount(&mut self, old: Option<Uncovered>) {
        let Some(old) = old else { return };
        let count = self.counts.get_mut(&old).expect("every path is counted");
        *count -= 1;
        if *count == 0 {
            self.counts.remove(&old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[test]
    fn a_reason_that_queries_look_at_isnt_hidden_by_another_one() {
        let dir = RelPath::new(b"d").expect("path is valid");
        for (old, new, kept) in [
            (Uncovered::Unsettled, Uncovered::KeepsChanging, Uncovered::KeepsChanging),
            (Uncovered::KeepsChanging, Uncovered::Unsettled, Uncovered::KeepsChanging),
            (Uncovered::NoEvents, Uncovered::Unregistered, Uncovered::NoEvents),
        ] {
            let mut paths = UncoveredPaths::default();
            paths.insert(dir.clone(), old);
            paths.insert_if_wider(dir.clone(), new);
            assert_eq!(paths.get(&dir), Some(kept), "{old:?}, then {new:?}");
        }
    }

    #[hegel::test]
    fn a_clone_keeps_its_paths_and_shares_the_groups_that_stay_the_same(tc: TestCase) {
        let reasons = [Uncovered::NoEvents, Uncovered::SeveralLinks];
        let mut paths = UncoveredPaths::default();
        let mut expected = BTreeMap::new();
        for _ in 0..tc.draw(gs::integers::<usize>().max_value(60)) {
            let name = format!("{}", tc.draw(gs::integers::<u8>().max_value(30)));
            let path = RelPath::new(name.as_bytes()).expect("path is valid");
            let before = paths.clone();
            let expected_before = expected.clone();
            let is_same = if tc.draw(gs::booleans()) {
                let reason = tc.draw(gs::sampled_from(reasons.to_vec()));
                paths.insert(path.clone(), reason);
                expected.insert(path, reason) == Some(reason)
            } else {
                paths.remove(&path);
                expected.remove(&path).is_none()
            };
            assert_eq!(paths.shares_all_groups(&before), is_same);
            let copied = before.groups.iter().zip(paths.groups.iter());
            let copied = copied.filter(|(old, new)| !Arc::ptr_eq(old, new)).count();
            assert_eq!(copied, usize::from(!is_same));
            for (paths, expected) in [(&before, &expected_before), (&paths, &expected)] {
                let found: BTreeMap<_, _> =
                    paths.iter().map(|(path, reason)| (path.clone(), reason)).collect();
                assert_eq!(found, *expected);
                assert_eq!(paths.counts().values().sum::<usize>(), expected.len());
            }
        }
    }
}
