// SPDX-License-Identifier: MPL-2.0

use crate::{
    fs::{Body, EACCES, SimFs},
    world::World,
};
use std::collections::{BTreeMap, BTreeSet};
use watchgoose_core::{
    errno::Errno,
    path::RelPath,
    stat::{Ino, Stat, Timestamp},
    store::{State, Store},
};

// <llm-prose>
/// Comparable path state, leaving out `State` fields like `is_racy` that depend on when
/// gander looked.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Known { stat: Stat, listing_error: Option<Errno> },
    Failed(Errno),
}

impl Seen {
    pub(super) fn new(state: State) -> Self {
        match state {
            State::Leaf { stat, .. } | State::Dir { stat, .. } => {
                Self::Known { stat, listing_error: None }
            }
            State::UnreadableDir { stat, error, .. } => {
                Self::Known { stat, listing_error: Some(error) }
            }
            State::StatFailed(error) => Self::Failed(error),
        }
    }

    pub(super) fn stat(&self) -> Option<&Stat> {
        match self {
            Self::Known { stat, .. } => Some(stat),
            Self::Failed(_) => None,
        }
    }

    // <llm-prose>
    /// When a directory's `object` changes, everything below it may have changed too.
    // </llm-prose>
    pub(super) fn object(&self) -> Self {
        let time = Timestamp { secs: 0, nanos: 0 };
        match self {
            Self::Known { stat, listing_error } => Self::Known {
                stat: Stat { size: 0, nlink: 0, mtime: time, ctime: time, ..*stat },
                listing_error: *listing_error,
            },
            Self::Failed(error) => Self::Failed(*error),
        }
    }

    // <llm-prose>
    /// Gander doesn't report changes to an unopened directory's size, link count, mtime,
    /// or ctime, so callers can differ from the view in those fields.
    // </llm-prose>
    pub(super) fn reported_part(self, store: &Store, path: &RelPath) -> Self {
        let is_unopened_dir =
            store.unopened_at(path).as_ref() == Some(path) && !path.is_root();
        if is_unopened_dir { self.object() } else { self }
    }
}

pub(super) fn visible(store: &Store) -> BTreeMap<RelPath, Seen> {
    store.iter().map(|(path, state, _)| (path, Seen::new(state))).collect()
}

pub(super) fn everything(store: &Store) -> BTreeMap<RelPath, State> {
    let mut found = BTreeMap::new();
    let mut pending = vec![RelPath::root()];
    while let Some(path) = pending.pop() {
        pending.extend(store.names(&path).into_iter().flatten().map(|n| path.join(&n)));
        found.extend(store.get(&path).map(|state| (path, state)));
    }
    found
}

// <llm-prose>
/// Checks that the paths and IDs in `store` match `world`.
///
/// Call this only if nothing changed during or after the last sync and `store` hides no
/// paths.
// </llm-prose>
pub fn check_names(world: &World, store: &Store) -> Result<(), String> {
    let root = match world.root_ino() {
        Ok(root) if world.fs.entries(root).is_ok() && world.fs.is_readable(root) => root,
        Ok(_) | Err(_) => return Ok(()),
    };
    let id_of = |(path, seen): (RelPath, Seen)| (path, seen.stat().map(|stat| stat.id));
    let expected: BTreeMap<_, _> = walk(&world.fs, root).into_iter().map(id_of).collect();
    let actual: BTreeMap<_, _> = visible(store).into_iter().map(id_of).collect();
    if expected == actual {
        Ok(())
    } else {
        Err(format!("names: {expected:?}, but the view has {actual:?}"))
    }
}

pub(super) fn walk(fs: &SimFs, root: Ino) -> BTreeMap<RelPath, Seen> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(RelPath::root(), root)];
    while let Some((path, ino)) = pending.pop() {
        let inode = fs.inode(ino).expect("the walk follows live entries");
        let mut listing_error = None;
        if let Body::Dir { entries } = &inode.body {
            if !fs.is_readable(ino) {
                listing_error = Some(EACCES);
            } else if !fs.is_searchable(ino) {
                for (name, _) in entries {
                    found.insert(path.join(name), Seen::Failed(EACCES));
                }
            } else {
                for (name, child) in entries {
                    pending.push((path.join(name), *child));
                }
            }
        }
        found.insert(path, Seen::Known { stat: fs.stat_inode(ino), listing_error });
    }
    found
}

pub(super) fn diff(
    what: &str,
    left: &BTreeMap<RelPath, Seen>,
    right: &BTreeMap<RelPath, Seen>,
) -> String {
    let mut lines = format!("{what} differ:");
    let paths: BTreeSet<_> = left.keys().chain(right.keys()).collect();
    for path in paths {
        if left.get(path) != right.get(path) {
            lines += &format!(
                "\n  {path:?}: {:?}\n    vs {:?}",
                left.get(path),
                right.get(path)
            );
        }
    }
    lines
}
