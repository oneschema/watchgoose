// SPDX-License-Identifier: MPL-2.0

use crate::{
    command::records,
    id::{CommitId, ObjectId},
};
use gander::{FileKind, RelPath, Stat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    File { id: ObjectId, is_executable: bool },
    Symlink { id: ObjectId },
    Submodule { commit: CommitId },
    Dir,
}

impl Entry {
    pub(crate) fn is_submodule(self) -> bool {
        match self {
            Self::Submodule { .. } => true,
            Self::File { .. } | Self::Symlink { .. } | Self::Dir => false,
        }
    }

    pub(crate) fn kind(self) -> FileKind {
        match self {
            Self::File { .. } => FileKind::File,
            Self::Symlink { .. } => FileKind::Symlink,
            Self::Submodule { .. } | Self::Dir => FileKind::Dir,
        }
    }

    pub(crate) fn blob(self) -> Option<ObjectId> {
        match self {
            Self::File { id, .. } | Self::Symlink { id } => Some(id),
            Self::Submodule { .. } | Self::Dir => None,
        }
    }

    // <llm-prose>
    /// Like Git, we check only the owner-execute bit. Windows doesn't have that
    /// permission, so there we rely on the contents alone.
    // </llm-prose>
    pub(crate) fn can_be(self, stat: Option<&Stat>) -> bool {
        let Some(stat) = stat.filter(|stat| stat.kind == self.kind()) else {
            return false;
        };
        match self {
            Self::File { is_executable, .. } => {
                cfg!(windows) || is_executable == (stat.permissions.bits() & 0o100 != 0)
            }
            Self::Symlink { .. } | Self::Submodule { .. } | Self::Dir => true,
        }
    }
}

pub(crate) fn parse(listing: &[u8]) -> Option<Vec<(RelPath, Entry)>> {
    records(listing).map(parse_line).collect()
}

fn parse_line(line: &[u8]) -> Option<(RelPath, Entry)> {
    let tab = line.iter().position(|byte| *byte == b'\t')?;
    let path = RelPath::new(&line[tab + 1..]).ok()?;
    let mut words = str::from_utf8(&line[..tab]).ok()?.split(' ');
    let mode = words.next()?;
    let _kind = words.next()?;
    let id = ObjectId::parse(words.next()?)?;
    let entry = match mode {
        "120000" => Entry::Symlink { id },
        "160000" => Entry::Submodule { commit: CommitId(id) },
        "100755" => Entry::File { id, is_executable: true },
        mode if mode.starts_with("100") => Entry::File { id, is_executable: false },
        _ => return None,
    };
    Some((path, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gander::{DeviceId, FileId, Gid, Ino, Permissions, Timestamp, Uid};

    #[test]
    fn only_windows_ignores_the_executable_bit() {
        let time = Timestamp { secs: 0, nanos: 0 };
        let stat = |mode| Stat {
            kind: FileKind::File,
            id: FileId::from_unix(DeviceId(1), Ino(1)),
            size: 0,
            permissions: Permissions::new(mode),
            uid: Uid(0),
            gid: Gid(0),
            nlink: 1,
            mtime: time,
            ctime: time,
            birth: None,
        };
        let id = ObjectId::parse(&"1".repeat(40)).expect("the ID is valid");
        for is_executable in [false, true] {
            for (mode, has_bit) in [(0o666, false), (0o755, true), (0o611, false)] {
                let expected = cfg!(windows) || is_executable == has_bit;
                let entry = Entry::File { id, is_executable };
                assert_eq!(
                    entry.can_be(Some(&stat(mode))),
                    expected,
                    "{is_executable} {mode:o}"
                );
            }
        }
    }
}
