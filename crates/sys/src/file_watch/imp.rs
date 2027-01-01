// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use crate::convert::{self, errno};
#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, statat};
use std::time::Duration;
#[cfg(unix)]
use watchgoose_core::{
    errno::Errno,
    file_watch::{FilePath, LastLink},
    stat::Stat,
};

pub(super) const CHECK_INTERVAL: Duration =
    if cfg!(windows) { Duration::from_secs(2) } else { Duration::from_secs(10) };

#[cfg(unix)]
pub(super) fn stat(path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
    let flags = match last {
        LastLink::Follow => AtFlags::empty(),
        LastLink::Keep => AtFlags::SYMLINK_NOFOLLOW,
    };
    let raw = statat(CWD, path.as_bytes(), flags).map_err(errno)?;
    Ok(convert::stat(&raw))
}
