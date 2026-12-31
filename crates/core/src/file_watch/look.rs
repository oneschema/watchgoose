// SPDX-License-Identifier: MPL-2.0

use super::{DirectoryRule, EventRules, FileMistake, Rules, TargetState};
use crate::{
    errno::{Errno, ErrnoKind},
    path::Name,
    stat::{FileKind, Stat, Timestamp},
};

// <llm-prose>
/// An absolute path to watch, kept verbatim because `out/` and `out` mean different
/// things.
///
/// Its bytes use `OsStr::as_encoded_bytes` encoding.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilePath(Box<[u8]>);

impl FilePath {
    pub fn new(path: &[u8]) -> Self {
        Self(path.into())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    // <llm-prose>
    /// Splits off the final component: `/a/b/` gives `/a` and `b`.
    ///
    /// Returns `None` for `/` or when the final component is `..`.
    // </llm-prose>
    pub fn split_last(&self) -> Option<(Self, Name)> {
        let path = self.without_slash();
        let slash = path.iter().rposition(|byte| *byte == b'/')?;
        let name = Name::new(&path[slash + 1..]).ok()?;
        Some((Self::new(if slash == 0 { b"/" } else { &path[..slash] }), name))
    }

    fn needs_directory(&self) -> bool {
        self.without_slash().len() < self.0.len()
    }

    fn without_slash(&self) -> &[u8] {
        let mut path = &*self.0;
        while let Some(shorter) = path.strip_suffix(b"/").or(path.strip_suffix(b"/.")) {
            path = shorter;
        }
        path
    }
}

// <llm-prose>
/// Whether to follow a symlink at the end of a path. Earlier symlinks are always
/// followed.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastLink {
    Follow,
    Keep,
}

// <llm-prose>
/// System calls used by a look. These can block, for example on a network file system.
// </llm-prose>
pub trait FileSys {
    // <llm-prose>
    /// An open file, directory, or symlink. Clones refer to the same open object.
    // </llm-prose>
    type Object: Clone;

    fn now(&mut self) -> Timestamp;

    fn stat(&mut self, path: &FilePath, last: LastLink) -> Result<Stat, Errno>;

    fn open(
        &mut self,
        path: &FilePath,
        last: LastLink,
    ) -> Result<Opened<Self::Object>, Errno>;

    // <llm-prose>
    /// Stats `name` in the open directory `dir` without following a symlink at `name`.
    // </llm-prose>
    fn stat_in(&mut self, dir: &Self::Object, name: &Name) -> Result<Stat, Errno>;
}

#[derive(Clone, Debug)]
pub struct Opened<O> {
    pub object: O,
    pub stat: Stat,
    // <llm-prose>
    /// Whether the operating system reports every change to `object` (false on a network
    /// file system, for example).
    // </llm-prose>
    pub has_events: bool,
}

// <llm-prose>
/// The objects a look asks the queue owner to watch.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Wanted<O> {
    pub target: Option<Opened<O>>,
    pub link: Option<Opened<O>>,
    pub directory: Option<WantedName<O>>,
}

// <llm-prose>
/// An entry name and the deepest existing directory along the path to it.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct WantedName<O> {
    pub directory: Opened<O>,
    pub name: Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub state: TargetState,
    pub observed: Timestamp,
    // <llm-prose>
    /// Whether every watch required by `Rules` is active and was registered before
    /// `state` was read.
    // </llm-prose>
    pub is_covered: bool,
}

#[derive(Clone, Debug)]
pub struct LookPlan {
    pub(super) path: FilePath,
    pub(super) rules: Rules,
    pub(super) mistake: Option<FileMistake>,
}

impl LookPlan {
    // <llm-prose>
    /// Runs a look at the path. `watch` must forward each request to
    /// `FileWatches::register` and return `Registered::is_watched`.
    // </llm-prose>
    pub fn look<S, W>(&self, sys: &mut S, mut watch: W) -> Look
    where
        S: FileSys,
        W: FnMut(Wanted<S::Object>) -> bool,
    {
        let Some(events) = &self.rules.events else {
            let observed = sys.now();
            let state = TargetState::new(sys.stat(&self.path, LastLink::Follow));
            return Look { state, observed, is_covered: false };
        };
        let first = self.attempt(sys, events, &mut watch);
        if first.is_consistent {
            return first.look;
        }
        // <llm-prose>
        // We stop after one retry because a path like `/proc/self/fd/3` has a target that
        // can never be watched.
        // </llm-prose>
        let second = self.attempt(sys, events, &mut watch);
        Look { is_covered: second.look.is_covered && second.is_consistent, ..second.look }
    }

    fn attempt<S, W>(&self, sys: &mut S, events: &EventRules, watch: &mut W) -> Attempt
    where
        S: FileSys,
        W: FnMut(Wanted<S::Object>) -> bool,
    {
        let early = FileMistake::StatsBeforeWatching
            .is_planted(self.mistake)
            .then(|| (sys.now(), sys.stat(&self.path, LastLink::Follow)));
        let target = sys.open(&self.path, LastLink::Follow);
        // <llm-prose>
        // A trailing slash, as in `link/`, makes the operating system follow `link` even
        // with `LastLink::Keep`.
        // </llm-prose>
        let last_name = FilePath::new(self.path.without_slash());
        let link = if events.watches_link {
            let last = sys.open(&last_name, LastLink::Keep).ok();
            last.filter(|last| last.stat.kind == FileKind::Symlink)
        } else {
            None
        };
        let needs_directory = match events.directory {
            DirectoryRule::Always => true,
            DirectoryRule::WhileMissing => target.is_err(),
        };
        let last = if needs_directory { self.last_directory(sys) } else { None };
        let target_id = target.as_ref().map(|target| target.stat.id).map_err(|e| *e);
        let link_id = link.as_ref().map(|link| link.stat.id);
        let missing = match (&target, &last) {
            (Err(error), Some(last)) if error.kind() == ErrnoKind::Gone => {
                Some(last.clone())
            }
            (Ok(_), _) | (Err(_), _) => None,
        };

        let mut is_covered =
            (last.is_some() || !needs_directory) && (target.is_ok() || missing.is_some());
        let directory = last.map(|last| last.wanted);
        is_covered &= watch(Wanted { target: target.ok(), link, directory });
        is_covered &= missing.is_none()
            || !FileMistake::DoubtsMissingFiles.is_planted(self.mistake);

        // <llm-prose>
        // Another process may have created the missing entry before its directory was
        // watched, generating no event. Re-statting the full path wouldn't catch that if
        // a deeper component is still missing.
        // </llm-prose>
        let mut has_appeared = false;
        if let Some(LastDirectory { wanted, is_last }) = missing
            && !FileMistake::SkipsMissingName.is_planted(self.mistake)
        {
            let wants_directory = !is_last || self.path.needs_directory();
            let found = sys.stat_in(&wanted.directory.object, &wanted.name);
            match found.map(|stat| stat.kind) {
                // <llm-prose>
                // Nothing watches a dangling symlink's target.
                // </llm-prose>
                Ok(FileKind::Symlink) => is_covered = false,
                Ok(kind) => has_appeared = kind == FileKind::Dir || !wants_directory,
                Err(error) => is_covered &= error.kind() == ErrnoKind::Gone,
            }
        }

        let (observed, stat) =
            early.unwrap_or_else(|| (sys.now(), sys.stat(&self.path, LastLink::Follow)));
        // <llm-prose>
        // If only the target's watch covers the path, and no symlink is there now, the target
        // itself has to be there. Otherwise, a symlink came and went during this look, and
        // nothing watches its name. (Without its slash, the path `/` is empty.)
        // </llm-prose>
        let relies_on_target =
            is_covered && !needs_directory && !last_name.as_bytes().is_empty();
        let is_link_same = !events.watches_link
            || match sys.stat(&last_name, LastLink::Keep) {
                Ok(last) if last.kind == FileKind::Symlink => link_id == Some(last.id),
                last => {
                    link_id.is_none()
                        && (!relies_on_target || last.map(|last| last.id) == target_id)
                }
            };
        let is_same = stat.map(|stat| stat.id) == target_id && is_link_same;
        Attempt {
            look: Look { state: TargetState::new(stat), observed, is_covered },
            is_consistent: is_same && !has_appeared,
        }
    }

    fn last_directory<S: FileSys>(
        &self,
        sys: &mut S,
    ) -> Option<LastDirectory<S::Object>> {
        let mut path = self.path.clone();
        let mut is_last = true;
        loop {
            match path.split_last() {
                Some((parent, name)) => match sys.open(&parent, LastLink::Follow) {
                    Ok(directory) if directory.stat.kind == FileKind::Dir => {
                        let wanted = WantedName { directory, name };
                        return Some(LastDirectory { wanted, is_last });
                    }
                    Ok(_) | Err(_) => path = parent,
                },
                // <llm-prose>
                // `/a/..` has no entry name to watch, so we step back to `/a`, which must
                // be a directory.
                // </llm-prose>
                None => {
                    let end = path.without_slash().strip_suffix(b"/..")?;
                    path = FilePath::new(end);
                }
            }
            is_last = false;
        }
    }
}

struct Attempt {
    look: Look,
    is_consistent: bool,
}

#[derive(Clone, Debug)]
struct LastDirectory<O> {
    wanted: WantedName<O>,
    is_last: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_name_is_split_off() {
        let split = |path: &str| {
            let split = FilePath::new(path.as_bytes()).split_last();
            split.map(|(parent, name)| {
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
                (text(parent.as_bytes()), text(name.as_bytes()))
            })
        };
        for (path, parent, name) in [
            ("/a", "/", "a"),
            ("/a/b", "/a", "b"),
            ("/a/b/", "/a", "b"),
            ("/a/b/.//", "/a", "b"),
            ("/a/../b", "/a/..", "b"),
        ] {
            let expected = Some((parent.to_owned(), name.to_owned()));
            assert_eq!(split(path), expected, "{path}");
        }
        for path in ["/", "//", "/.", "/a/..", "/a/../"] {
            assert_eq!(split(path), None, "{path}");
        }
    }

    #[test]
    fn a_slash_at_the_end_needs_a_directory() {
        for (path, needs_directory) in
            [("/a", false), ("/a/", true), ("/a/.", true), ("/a.", false)]
        {
            let path = FilePath::new(path.as_bytes());
            assert_eq!(path.needs_directory(), needs_directory, "{path:?}");
        }
    }
}
