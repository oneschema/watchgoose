// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use crate::convert::errno;
#[cfg(unix)]
use rustix::io::Errno as RawErrno;
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use thiserror::Error;
use watchgoose_core::errno::Errno;

// <llm-prose>
/// Maximum number of memory blocks from closed roots' requests allowed on Windows before
/// no other root can be opened.
// </llm-prose>
pub const LOST_REQUEST_LIMIT: usize = 64;

// <llm-prose>
/// How much of a root the system should generate events for.
///
/// Only Windows has this choice. On Linux and illumos, each watch is for one directory,
/// and macOS always watches the whole tree.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventReach {
    Tree,
    Directory,
}

// <llm-prose>
/// The canonical path of a root.
///
/// Symlinks are resolved because gander looks up existing watches by this path and
/// compares it literally with paths from FSEvents and the mount table.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolvedRoot(PathBuf);

impl ResolvedRoot {
    pub fn new(path: &Path) -> Result<Self, OpenError> {
        let resolve = |source| OpenError::Resolve { path: path.to_owned(), source };
        let root = fs::canonicalize(path).map_err(resolve)?;
        if fs::metadata(&root).map_err(resolve)?.is_dir() {
            Ok(Self(root))
        } else {
            Err(OpenError::NotADirectory { path: root })
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Debug, Error)]
pub enum OpenError {
    #[error("can't resolve the root directory `{}`", path.display())]
    Resolve {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("can't watch `{}`, because it isn't a directory", path.display())]
    NotADirectory { path: PathBuf },
    #[error("can't start receiving file system events{}", how_to_fix(*source))]
    Events {
        #[source]
        source: Errno,
    },
    // <llm-prose>
    /// Returned only on Linux.
    // </llm-prose>
    #[error(
        "can't open `/proc/self/mountinfo`, which watchgoose needs to notice mounts; \
         make sure that `/proc` is mounted"
    )]
    MountTable {
        #[source]
        source: Errno,
    },
    // <llm-prose>
    /// Returned only on macOS.
    // </llm-prose>
    #[error(
        "can't make a directory for cookie files in `{}`; \
         set TMPDIR to a directory that can be written to",
        temporary_directory.display()
    )]
    CookieDirectory {
        temporary_directory: PathBuf,
        #[source]
        source: io::Error,
    },
    // <llm-prose>
    /// Returned only on macOS. `path` is the root or the directory for cookie files.
    // </llm-prose>
    #[error("can't watch `{}`, because FSEvents only accepts UTF-8 paths", path.display())]
    NotUtf8 { path: PathBuf },
    // <llm-prose>
    /// Returned only on Windows, for example for a root on a network share.
    // </llm-prose>
    #[error(
        "can't watch `{}`, because it isn't on a local drive with a letter; \
         watchgoose can't watch remote file systems on Windows",
        path.display()
    )]
    NotOnLocalDrive { path: PathBuf },
    // <llm-prose>
    /// Returned only on Windows, for example for a USB stick with FAT32 or exFAT.
    // </llm-prose>
    #[error(
        "can't watch `{}`, because the file system there ({file_system}) doesn't give files \
         the IDs that watchgoose needs; use a directory on a drive with NTFS or ReFS",
        path.display()
    )]
    NoFileIds { path: PathBuf, file_system: String },
}

#[cfg(unix)]
fn how_to_fix(error: Errno) -> &'static str {
    if error != errno(RawErrno::MFILE) {
        ""
    } else if cfg!(target_os = "linux") {
        "; raise the fs.inotify.max_user_instances sysctl, or the limit on open files"
    } else {
        "; raise the limit on open files"
    }
}

#[cfg(windows)]
fn how_to_fix(_error: Errno) -> &'static str {
    ""
}
