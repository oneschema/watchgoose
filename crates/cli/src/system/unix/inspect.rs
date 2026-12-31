// SPDX-License-Identifier: MPL-2.0

use crate::{
    lock::{LockOwner, owner_in},
    system::DirectoryState,
};
use rustix::process::geteuid;
use std::{
    fs::{self, File, TryLockError},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};

pub fn lock_owner(path: &Path) -> LockOwner {
    let Ok(file) = File::open(path) else { return LockOwner::Nobody };
    match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => LockOwner::Daemon(owner_in(path)),
        Ok(()) | Err(TryLockError::Error(_)) => LockOwner::Nobody,
    }
}

pub fn directory_state(directory: &Path) -> Option<io::Result<DirectoryState>> {
    let metadata = match fs::metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Some(Ok(DirectoryState::Missing));
        }
        Err(error) => return Some(Err(error)),
    };
    let directory = directory.to_owned();
    Some(Ok(if metadata.uid() != geteuid().as_raw() {
        DirectoryState::OfAnotherUser(directory)
    } else if metadata.mode() & 0o022 != 0 {
        DirectoryState::OthersCanWrite(directory)
    } else if metadata.mode() & 0o077 != 0 {
        DirectoryState::OthersCanRead(directory)
    } else {
        DirectoryState::Private
    }))
}

pub fn is_program(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.mode() & 0o111 != 0)
}
