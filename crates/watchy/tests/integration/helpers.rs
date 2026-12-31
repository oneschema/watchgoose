// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use rustix::{
    fd::OwnedFd,
    fs::{CWD, Mode, OFlags, openat},
    io::Errno as RawErrno,
};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::{env, time::Duration};
#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use tempfile::TempDir;
#[cfg(target_os = "linux")]
use tokio::runtime::{Builder, Runtime};

// <llm-prose>
// On illumos, set `WATCHY_TEST_DIR` to a directory on ZFS.
// </llm-prose>
pub(crate) fn test_dir() -> TempDir {
    match env::var_os("WATCHY_TEST_DIR") {
        Some(dir) => TempDir::new_in(dir).expect("test directory created"),
        None => TempDir::new().expect("test directory created"),
    }
}

// <llm-prose>
/// Matches watchy's `O_EVTONLY` open flags so kernel behavior observed in tests also
/// applies to watchy.
// </llm-prose>
#[cfg(target_os = "macos")]
pub(crate) fn open_to_register(path: &Path) -> Result<Arc<OwnedFd>, RawErrno> {
    const O_EVTONLY: OFlags = OFlags::from_bits_retain(0x8000);
    let flags = O_EVTONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(CWD, path, flags, Mode::empty()).map(Arc::new)
}

// <llm-prose>
/// This timeout is only for stopping broken tests, so it's generous on busy machines.
// </llm-prose>
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

#[cfg(unix)]
pub(crate) fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode set");
}

#[cfg(target_os = "linux")]
pub(crate) fn runtime() -> Runtime {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(2).enable_all().build().expect("runtime created")
}
