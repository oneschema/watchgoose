// SPDX-License-Identifier: MPL-2.0

use crate::{lock::LockError, paths::Paths};
use nix::unistd::{Uid, User};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    env,
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use thiserror::Error;

pub fn state_home() -> Option<PathBuf> {
    home_for("XDG_STATE_HOME", ".local/state")
}

fn home_for(variable: &str, below_home: &str) -> Option<PathBuf> {
    match env::var_os(variable).map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => Some(dir),
        Some(_) | None => {
            let home = env::home_dir().filter(|home| home.is_absolute())?;
            Some(home.join(below_home))
        }
    }
}

pub fn system_user_name() -> Result<String, String> {
    match User::from_uid(Uid::effective()) {
        Ok(Some(user)) => Ok(user.name),
        Ok(None) => Err("your user ID has no name".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn prepare_private_dir(dir: &Path) -> Result<(), PrivateDirError> {
    let exists = fs::metadata(dir).is_ok();
    if !exists {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|error| PrivateDirError::Create { dir: dir.to_owned(), error })?;
    }
    // <llm-prose>
    // We check and update the directory through `handle` so another process can't point a
    // symlink component of the path `dir` (including the last one) at another directory
    // after our checks.
    // </llm-prose>
    let open_failed =
        |error: io::Error| PrivateDirError::Open { dir: dir.to_owned(), error };
    let handle = File::open(dir).map_err(open_failed)?;
    let metadata = handle.metadata().map_err(open_failed)?;
    if !metadata.is_dir() {
        return Err(open_failed(io::ErrorKind::NotADirectory.into()));
    }
    let euid = Uid::effective();
    if metadata.uid() != euid.as_raw() {
        let owner = Uid::from_raw(metadata.uid());
        return Err(PrivateDirError::WrongOwner { dir: dir.to_owned(), owner, euid });
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(PrivateDirError::TooOpen { dir: dir.to_owned() });
    }
    // <llm-prose>
    // The directory's permissions protect the socket even on systems that ignore the
    // socket's own permissions.
    // </llm-prose>
    handle
        .set_permissions(Permissions::from_mode(0o700))
        .map_err(|error| PrivateDirError::SetPermissions { path: dir.to_owned(), error })
}

#[derive(Debug, Error)]
pub enum PrivateDirError {
    #[error("can't create the directory {}: {error}", dir.display())]
    Create { dir: PathBuf, error: io::Error },
    #[error("can't open the directory {}: {error}", dir.display())]
    Open { dir: PathBuf, error: io::Error },
    #[error(
        "the owner of {} is uid {owner} and doesn't match your euid {euid}",
        dir.display()
    )]
    WrongOwner { dir: PathBuf, owner: Uid, euid: Uid },
    #[error(
        "the permissions on {} allow others to write to it. Verify that you own the \
         contents and then fix its permissions by running `chmod 0700 '{}'`",
        dir.display(), dir.display()
    )]
    TooOpen { dir: PathBuf },
    #[error("can't set the permissions of {}: {error}", path.display())]
    SetPermissions { path: PathBuf, error: io::Error },
}

// <llm-prose>
/// Refuses symlinks at `path`, because another user could point it at one of our files
/// for the caller to overwrite.
// </llm-prose>
pub fn open_and_lock(path: &Path) -> Result<File, LockError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| LockError::Open { path: path.to_owned(), error })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LockError::held(path)),
        Err(TryLockError::Error(error)) => {
            Err(LockError::Lock { path: path.to_owned(), error })
        }
    }
}

pub fn lock_path(paths: &Paths) -> PathBuf {
    paths.socket.with_added_extension("lock")
}

pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path)
}

// <llm-prose>
/// A process's current directory keeps its file system from being unmounted, and the
/// daemon can run for weeks.
// </llm-prose>
pub fn permanent_dir() -> io::Result<PathBuf> {
    Ok(PathBuf::from("/"))
}

pub fn open_without_waiting(options: &OpenOptions, path: &Path) -> io::Result<File> {
    let nonblocking = OFlags::NONBLOCK.bits().cast_signed();
    let file = options.clone().custom_flags(nonblocking).open(path)?;
    fcntl_setfl(&file, fcntl_getfl(&file)? - OFlags::NONBLOCK)?;
    Ok(file)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_state_directory_that_others_control_is_refused() {
        let dir = tempfile::tempdir().expect("directory created");
        for mode in [0o720, 0o702] {
            let permissions = Permissions::from_mode(mode);
            fs::set_permissions(dir.path(), permissions).expect("mode set");
            let error = prepare_private_dir(dir.path());
            let error = error.expect_err("others can write to the directory");
            let expected = PrivateDirError::TooOpen { dir: dir.path().to_owned() };
            assert_eq!(error.to_string(), expected.to_string());
        }
        fs::set_permissions(dir.path(), Permissions::from_mode(0o755)).expect("mode set");
        prepare_private_dir(dir.path()).expect("only this user can write to it");

        let euid = Uid::effective();
        if euid.is_root() {
            return;
        }
        let error = prepare_private_dir(Path::new("/"));
        let error = error.expect_err("the directory belongs to root");
        let owner = Uid::from_raw(0);
        let expected =
            PrivateDirError::WrongOwner { dir: PathBuf::from("/"), owner, euid };
        assert_eq!(error.to_string(), expected.to_string());
    }
}
