// SPDX-License-Identifier: MPL-2.0

use gander::{
    FileKind, Stat,
    view::{File, Latest, Past, Stamp, Tick},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub state: Latest,
    pub created: Stamp,
    pub changed: Stamp,
}

impl From<File<'_>> for Version {
    fn from(file: File<'_>) -> Self {
        Self { state: file.state(), created: file.created(), changed: file.changed() }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Found<'a> {
    InView(File<'a>),
    Copied(&'a Version),
}

impl<'a> From<File<'a>> for Found<'a> {
    fn from(file: File<'a>) -> Self {
        Self::InView(file)
    }
}

impl Found<'_> {
    pub fn has_doubt(self) -> bool {
        match self {
            Self::InView(file) => file.has_doubt(),
            Self::Copied(_) => false,
        }
    }

    pub fn exists(self) -> bool {
        match self {
            Self::InView(file) => file.exists(),
            Self::Copied(version) => match version.state {
                Latest::Present(_) => true,
                Latest::Deleted { .. } => false,
            },
        }
    }

    // <llm-prose>
    /// Returns the file's metadata, or the last metadata it had if deleted. Returns
    /// `None` if the metadata couldn't be read.
    // </llm-prose>
    pub fn stat(self) -> Option<Stat> {
        match self {
            Self::InView(file) => file.stat(),
            Self::Copied(version) => match version.state {
                Latest::Present(state) => state.stat().copied(),
                Latest::Deleted { last_known } => last_known,
            },
        }
    }

    pub fn kind(self) -> Option<FileKind> {
        match self {
            Self::InView(file) => file.kind(),
            Self::Copied(_) => self.stat().map(|stat| stat.kind),
        }
    }

    pub fn created(self) -> Stamp {
        match self {
            Self::InView(file) => file.created(),
            Self::Copied(version) => version.created,
        }
    }

    pub fn changed(self) -> Stamp {
        match self {
            Self::InView(file) => file.changed(),
            Self::Copied(version) => version.changed,
        }
    }

    pub fn at(self, tick: Tick) -> Past {
        match self {
            Self::InView(file) => file.at(tick),
            // <llm-prose>
            // A `Version` keeps no history, so something may have existed at `tick`.
            // Searches call `at` only on `InView` files.
            // </llm-prose>
            Self::Copied(_) => Past::Unknown { kind: self.kind() },
        }
    }

    pub fn to_version(self) -> Version {
        match self {
            Self::InView(file) => file.into(),
            Self::Copied(version) => *version,
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use gander::{
        DeviceId, FileId, Gid, Ino, PathState, Permissions, Timestamp, Uid,
        view::{Tick, UnixTime},
    };

    pub(crate) fn empty_version(kind: FileKind) -> Version {
        let seen = Stamp { tick: Tick(1), found_by: UnixTime(1) };
        let state = Latest::Present(PathState::Known { stat: empty_stat(kind) });
        Version { state, created: seen, changed: seen }
    }

    pub(crate) fn empty_stat(kind: FileKind) -> Stat {
        let time = Timestamp { secs: 0, nanos: 0 };
        Stat {
            kind,
            id: FileId::from_unix(DeviceId(1), Ino(1)),
            size: 0,
            permissions: Permissions::new(0o644),
            uid: Uid(0),
            gid: Gid(0),
            nlink: 1,
            mtime: time,
            ctime: time,
            birth: None,
        }
    }
}
