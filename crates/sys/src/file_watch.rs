// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "illumos")]
mod illumos;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "illumos")]
pub use illumos::{FileCalls, NativeQueue};
#[cfg(target_os = "linux")]
pub use linux::{FileCalls, NativeQueue};
#[cfg(target_os = "macos")]
pub use macos::{FileCalls, NativeQueue};
#[cfg(windows)]
pub use windows::{FileCalls, NativeQueue};

#[cfg(unix)]
use crate::convert::{self, errno};
#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, statat};
use std::time::Duration;
#[cfg(unix)]
use watchy_core::{
    errno::Errno,
    file_watch::{FilePath, LastLink},
    stat::Stat,
};

const CHECK_INTERVAL: Duration =
    if cfg!(windows) { Duration::from_secs(2) } else { Duration::from_secs(10) };

#[cfg(unix)]
fn stat(path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
    let flags = match last {
        LastLink::Follow => AtFlags::empty(),
        LastLink::Keep => AtFlags::SYMLINK_NOFOLLOW,
    };
    let raw = statat(CWD, path.as_bytes(), flags).map_err(errno)?;
    Ok(convert::stat(&raw))
}

#[cfg(all(test, unix))]
mod tests;
