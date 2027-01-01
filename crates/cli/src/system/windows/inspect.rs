// SPDX-License-Identifier: MPL-2.0

use crate::{
    lock::{LockOwner, owner_in},
    system::DirectoryState,
};
use std::{fs::OpenOptions, io, path::Path};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

pub fn lock_owner(path: &Path) -> LockOwner {
    let error = OpenOptions::new().write(true).open(path).err();
    let error = error.and_then(|error| error.raw_os_error());
    if error == Some(ERROR_SHARING_VIOLATION as i32) {
        LockOwner::Daemon(owner_in(path))
    } else {
        LockOwner::Nobody
    }
}

// <llm-prose>
/// `watchgoose doctor` skips this check on Windows. Every command already checks the
/// state directory before using it.
// </llm-prose>
pub fn directory_state(_directory: &Path) -> Option<io::Result<DirectoryState>> {
    None
}

pub fn is_program(path: &Path) -> bool {
    path.is_file()
}
