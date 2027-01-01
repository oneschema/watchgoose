// SPDX-License-Identifier: MPL-2.0

use crate::convert::{io_errno, lookup_errno};
use rustix::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{Mode, OFlags, openat},
};
use watchgoose_core::{errno::Errno, path::RelPath};

// <llm-prose>
/// `O_NOFOLLOW` applies only to the final component of a path, so we open one component
/// at a time.
///
/// When `path` is empty, this returns a duplicate of `root` and ignores `access`.
// </llm-prose>
pub(crate) fn open_dir(
    root: BorrowedFd<'_>,
    path: &RelPath,
    access: OFlags,
) -> Result<OwnedFd, Errno> {
    let flags = access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir: Option<OwnedFd> = None;
    for component in path.components() {
        let parent = dir.as_ref().map_or(root, AsFd::as_fd);
        dir =
            Some(openat(parent, component, flags, Mode::empty()).map_err(lookup_errno)?);
    }
    match dir {
        Some(dir) => Ok(dir),
        None => root.try_clone_to_owned().map_err(io_errno),
    }
}
