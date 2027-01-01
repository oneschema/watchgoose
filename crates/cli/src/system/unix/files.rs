// SPDX-License-Identifier: MPL-2.0

use crate::{lock::LockError, paths::Paths, system::Opened};
use etcetera::{BaseStrategy, base_strategy::Xdg};
use nix::unistd::{Uid, User};
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, Mode, ResolveFlags, openat2};
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
};
use std::{
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    io,
    os::unix::fs::{
        DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
    },
    path::{Path, PathBuf},
};
use thiserror::Error;
use watchy::{DeviceId, FileId, Ino, Timestamp};

pub fn state_home() -> Option<PathBuf> {
    unless_relative(Xdg::new().ok()?.state_dir()?)
}

pub fn config_home() -> Option<PathBuf> {
    unless_relative(Xdg::new().ok()?.config_dir())
}

pub fn config_homes() -> Vec<PathBuf> {
    config_home().into_iter().collect()
}

// <llm-prose>
/// Returns `None` if `dir` is relative, which happens when `$HOME` is relative.
/// Collecting `components` removes the trailing slash that `Xdg` adds.
// </llm-prose>
fn unless_relative(dir: PathBuf) -> Option<PathBuf> {
    dir.is_absolute().then(|| dir.components().collect())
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

pub fn plain_path(path: &Path) -> &Path {
    path
}

// <llm-prose>
/// Returns `true` if `path` exists with no symlinks and the kernel can verify it without
/// waiting on a disk or network file system.
///
/// This is safe to call in a Tokio task. `false` is inconclusive, so call `canonicalize`
/// to find out.
// </llm-prose>
#[cfg(target_os = "linux")]
pub fn is_known_to_be_canonical(path: &Path) -> bool {
    // <llm-prose>
    // `CACHED` makes `openat2` fail unless the whole path is in the kernel's lookup
    // cache. It also fails on kernels before 5.12, if no file descriptor is free, or at
    // times while any process mounts or unmounts something.
    // </llm-prose>
    let resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::CACHED;
    openat2(CWD, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), resolve).is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn is_known_to_be_canonical(_path: &Path) -> bool {
    false
}

pub fn access_time_of(path: &Path) -> io::Result<(FileId, Timestamp)> {
    let metadata = fs::symlink_metadata(path)?;
    let id = FileId::from_unix(DeviceId(metadata.dev()), Ino(metadata.ino()));
    Ok((id, Timestamp::from_raw(metadata.atime(), metadata.atime_nsec())))
}

// <llm-prose>
/// A process's current directory keeps its file system from being unmounted, and the
/// daemon can run for weeks.
// </llm-prose>
pub fn permanent_dir() -> io::Result<PathBuf> {
    Ok(PathBuf::from("/"))
}

pub fn sync_dir(dir: &Path) -> io::Result<()> {
    match File::open(dir)?.sync_all() {
        // <llm-prose>
        // Some file systems can't sync a directory and return `EINVAL`.
        // </llm-prose>
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        result => result,
    }
}

pub fn open_if_special(options: &OpenOptions, path: &Path) -> io::Result<Opened> {
    let open = || -> io::Result<Opened> {
        let file_type = fs::metadata(path)?.file_type();
        if file_type.is_file() {
            return Ok(Opened::Ordinary);
        }
        // <llm-prose>
        // Opening a socket fails with `ENXIO` too, so we also check the type.
        // </llm-prose>
        let file = match open_without_waiting(options, path) {
            Err(error)
                if file_type.is_fifo()
                    && error.raw_os_error() == Some(Errno::NXIO.raw_os_error()) =>
            {
                return Ok(Opened::NoReader);
            }
            opened => opened?,
        };
        // <llm-prose>
        // An ordinary file may have replaced `path` in the meantime.
        // </llm-prose>
        Ok(if file.metadata()?.is_file() {
            Opened::Ordinary
        } else {
            Opened::Special(file)
        })
    };
    match open() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Opened::Ordinary),
        opened => opened,
    }
}

pub fn open_without_waiting(options: &OpenOptions, path: &Path) -> io::Result<File> {
    let nonblocking = OFlags::NONBLOCK.bits().cast_signed();
    let file = options.clone().custom_flags(nonblocking).open(path)?;
    fcntl_setfl(&file, fcntl_getfl(&file)? - OFlags::NONBLOCK)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::{
        os::unix::fs::symlink,
        time::{Duration, Instant},
    };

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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_with_a_symlink_anywhere_isnt_canonical() {
        let dir = tempfile::tempdir().expect("directory created");
        let dir = dir.path().canonicalize().expect("directory exists");
        fs::create_dir_all(dir.join("a/b")).expect("directories created");
        symlink("a", dir.join("link")).expect("symlink created");
        symlink("b", dir.join("a/last")).expect("symlink created");
        // <llm-prose>
        // `is_known_to_be_canonical` can still return `false` for `a/b` if the path isn't
        // in the kernel's lookup cache or while another process mounts something. Both
        // are rare, and `metadata` adds the path to the cache, so we retry.
        // </llm-prose>
        let deadline = Instant::now() + Duration::from_secs(30);
        while !is_known_to_be_canonical(&dir.join("a/b")) {
            assert!(Instant::now() < deadline, "a path without symlinks is canonical");
            fs::metadata(dir.join("a/b")).expect("the directory is there");
        }
        for path in ["link/b", "a/last", "a/gone"] {
            assert!(!is_known_to_be_canonical(&dir.join(path)), "{path}");
        }
    }
}
