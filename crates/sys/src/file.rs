// SPDX-License-Identifier: MPL-2.0

use crate::convert;
use rustix::{
    fs::{AtFlags, CWD, Mode, OFlags, open, statat},
    io::Errno as RawErrno,
};
use std::{fs::File, io, path::Path};
use watchgoose_core::stat::Stat;

// <llm-prose>
/// Opens `path` for reading, expecting a regular file.
///
/// Returns `Ok(None)` if nothing is at `path` or the entry can't be opened as a file,
/// such as a symlink. Callers still have to check that it is the right file.
// </llm-prose>
pub fn open_file(path: &Path) -> io::Result<Option<File>> {
    // <llm-prose>
    // `O_NONBLOCK` prevents blocking for a writer if `path` is a FIFO.
    // </llm-prose>
    let flags = OFlags::RDONLY
        | OFlags::NOFOLLOW
        | OFlags::NONBLOCK
        | OFlags::NOCTTY
        | OFlags::CLOEXEC;
    let opened = open(path, flags, Mode::empty()).map_err(io::Error::from);
    Ok(none_if_replaced(opened)?.map(File::from))
}

// <llm-prose>
/// Stats `path` without following a symlink, returning `Ok(None)` if nothing is there.
// </llm-prose>
pub fn stat_path(path: &Path) -> io::Result<Option<Stat>> {
    match statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(convert::stat(&stat))),
        Err(RawErrno::NOENT | RawErrno::NOTDIR) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn none_if_replaced<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    // <llm-prose>
    // A socket at the path fails with `ENXIO` on Linux and `EOPNOTSUPP` on macOS.
    // </llm-prose>
    let replaced = [
        RawErrno::NOENT,
        RawErrno::LOOP,
        RawErrno::NXIO,
        RawErrno::OPNOTSUPP,
        RawErrno::NOTDIR,
    ];
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if RawErrno::from_io_error(&error)
                .is_some_and(|error| replaced.contains(&error)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
