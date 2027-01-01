// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Detects whether a program and the daemon see different files in a directory.
// </llm-prose>

use crate::error::Error;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};
use watchgoose_core::{errno::Errno, path::RelPath, stat::FileId, store::Visibility};
pub use watchgoose_sys::mount_points_below;
use watchgoose_sys::stat_path;

// <llm-prose>
/// `ERROR_FILE_NOT_FOUND` on Windows is also 2.
// </llm-prose>
const ENOENT: Errno = Errno::from_unix(2);

// <llm-prose>
/// Returns the `FileId` of `/`. Two processes with different IDs see different file
/// systems, for example when one runs in a container.
///
/// On Windows, this returns `None`. A WSL program sees different files, but it can't open
/// the daemon's named pipe, so there is nothing to compare.
// </llm-prose>
#[cfg(unix)]
pub fn root_directory() -> io::Result<Option<FileId>> {
    Ok(stat_path(Path::new("/"))?.map(|stat| stat.id))
}

#[cfg(windows)]
pub fn root_directory() -> io::Result<Option<FileId>> {
    Ok(None)
}

// <llm-prose>
/// What the daemon sees at a watched directory and at each mount point below it.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenRoot {
    pub directory: FileId,
    pub mounts: Vec<SeenPath>,
}

impl SeenRoot {
    // <llm-prose>
    /// Stats `root`, the program's `mounts`, and this process's own mount points below
    /// `root`.
    // </llm-prose>
    pub fn look_at(root: &Path, mut mounts: BTreeSet<RelPath>) -> Result<Self, Error> {
        let stat = stat_path(root).map_err(|error| Error::cant_watch(root, &error))?;
        let stat = stat.ok_or_else(|| Error::cant_watch(root, &ENOENT))?;
        let ours = mount_points_below(root);
        mounts.extend(ours.map_err(|error| Error::cant_watch(root, &error))?);
        let mounts = mounts.into_iter().map(|path| SeenPath::look_at(root, path));
        Ok(Self { directory: stat.id, mounts: mounts.collect() })
    }

    pub(crate) fn first_difference<F>(self, root: &Path, visibility: F) -> Option<PathBuf>
    where
        F: Fn(&RelPath) -> Visibility,
    {
        let Self { directory, mounts } = self;
        let directory = SeenPath { path: RelPath::root(), id: Some(directory) };
        let is_visible = |seen: &SeenPath| match visibility(&seen.path) {
            Visibility::Reported | Visibility::Hidden | Visibility::ContentsHidden => {
                true
            }
            Visibility::HiddenWithContents => false,
        };
        let mounts = mounts.into_iter().filter(is_visible);
        let mut seen = [directory].into_iter().chain(mounts);
        let differs =
            |seen: &SeenPath| SeenPath::look_at(root, seen.path.clone()) != *seen;
        seen.find(differs).map(|seen| root.join(seen.path.to_path_buf()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenPath {
    pub path: RelPath,
    // <llm-prose>
    /// `None` if the path is missing or can't be read.
    // </llm-prose>
    pub id: Option<FileId>,
}

impl SeenPath {
    pub(crate) fn look_at(root: &Path, path: RelPath) -> Self {
        let stat = stat_path(&root.join(path.to_path_buf()));
        Self { path, id: stat.ok().flatten().map(|stat| stat.id) }
    }
}
