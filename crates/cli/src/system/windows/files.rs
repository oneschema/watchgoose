// SPDX-License-Identifier: MPL-2.0

use crate::{lock::LockError, paths::Paths, system::Opened};
use etcetera::{
    BaseStrategy,
    base_strategy::{Windows, Xdg},
};
use gander::{FileId, Timestamp};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use thiserror::Error;
use watchgoose_sys::{
    absolute, stat_file,
    windows::security::{Descriptor, Sid, create_dir, is_administrator, known_folder},
};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Security::DACL_SECURITY_INFORMATION,
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, READ_CONTROL,
    },
    UI::Shell::FOLDERID_ProgramData,
};

// <llm-prose>
/// An administrator daemon uses `%ProgramData%` instead of `%LOCALAPPDATA%`, because the
/// user's normal programs can write to `%LOCALAPPDATA%` and add a trigger to the state
/// file for the daemon to run.
// </llm-prose>
pub fn prepare_state_dir(dir: Option<PathBuf>) -> Result<PathBuf, StateDirError> {
    let dir = find_state_dir(dir)?;
    prepare_private_dir(&dir)?;
    Ok(dir)
}

pub fn find_state_dir(dir: Option<PathBuf>) -> Result<PathBuf, StateDirError> {
    let dir = match dir {
        Some(dir) => absolute(&dir),
        None => default_state_dir(),
    };
    dir.map_err(StateDirError::Unknown)
}

// <llm-prose>
/// Because the daemon runs trigger commands from the state file, an administrator daemon
/// accepts a file only inside its own state directory. Checking permissions on another
/// directory isn't enough, since a normal program could swap that directory out before we
/// open the file.
///
/// A normal daemon accepts any file, because anyone who can change the user's files can
/// already run programs as that user.
// </llm-prose>
pub fn check_state_file(
    file: &Path,
    test_dir: Option<&Path>,
) -> Result<(), StateDirError> {
    if !is_administrator().map_err(StateDirError::Unknown)? {
        return Ok(());
    }
    let dir = match test_dir {
        Some(dir) => absolute(dir),
        None => administrator_dir(),
    };
    let dir = dir.map_err(StateDirError::Unknown)?;
    prepare_private_dir(&dir)?;
    // <llm-prose>
    // `absolute` also removes `..`.
    // </llm-prose>
    if absolute(file).map_err(StateDirError::Unknown)?.starts_with(&dir) {
        Ok(())
    } else {
        Err(StateDirError::Unprotected { file: file.to_owned(), dir })
    }
}

// <llm-prose>
/// Named pipes don't live in a file system directory, so a pipe's files go in a
/// subdirectory of `state_dir` named after the pipe.
// </llm-prose>
pub fn dir_for_socket(
    socket: &Path,
    state_dir: Result<PathBuf, StateDirError>,
) -> Result<PathBuf, StateDirError> {
    let name = socket.to_string_lossy();
    let name = name.rsplit('\\').next().unwrap_or_default();
    Ok(state_dir?.join(format!("pipe-{name}")))
}

fn default_state_dir() -> io::Result<PathBuf> {
    if is_administrator()? {
        administrator_dir()
    } else {
        Ok(Windows::new().map_err(io::Error::other)?.cache_dir().join("watchgoose"))
    }
}

fn administrator_dir() -> io::Result<PathBuf> {
    let name = format!("watchgoose-{}", Sid::user()?.as_str());
    Ok(known_folder(&FOLDERID_ProgramData)?.join(name))
}

// <llm-prose>
/// Returns `%APPDATA%` followed by `~/.config`, so that dotfiles work on every system.
///
/// When running as administrator, this returns only the state directory, because the
/// user's normal programs mustn't be able to change the config file.
// </llm-prose>
pub fn config_homes() -> Vec<PathBuf> {
    match is_administrator() {
        Ok(true) => {
            let dir = administrator_dir().ok();
            dir.filter(|dir| prepare_private_dir(dir).is_ok()).into_iter().collect()
        }
        Ok(false) => {
            let native = Windows::new().ok().map(|windows| windows.config_dir());
            let shared = Xdg::new().ok().map(|xdg| xdg.config_dir());
            native.into_iter().chain(shared).collect()
        }
        Err(_) => Vec::new(),
    }
}

// <llm-prose>
/// Creates `dir` so only we can access it, or verifies an existing one.
///
/// Because anyone can create directories in `%ProgramData%`, another user may have
/// created `dir` before us. An existing directory must therefore have the exact owner and
/// permissions we would have set, so nobody else can change it now or could have before.
// </llm-prose>
pub fn prepare_private_dir(dir: &Path) -> Result<(), StateDirError> {
    let failed = |error: io::Error| StateDirError::Create { dir: dir.to_owned(), error };
    let ours = Sid::owner_for_us().map_err(failed)?;
    let descriptor = Descriptor::for_directory(&ours).map_err(failed)?;
    match create_dir(dir, &descriptor) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(failed(error)),
    }
    // <llm-prose>
    // If `dir` is a link, we must check the link itself rather than what it points to,
    // since its owner decides where it points.
    // </llm-prose>
    let opened = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .map_err(failed)?;
    let theirs = Sid::owner_of(&opened).map_err(failed)?;
    if theirs != ours {
        return Err(StateDirError::WrongOwner { dir: dir.to_owned(), theirs, ours });
    }
    let expected = descriptor.permissions().map_err(failed)?;
    let found = Descriptor::of(&opened, DACL_SECURITY_INFORMATION)
        .and_then(|found| found.permissions());
    if found.map_err(failed)? != expected {
        return Err(StateDirError::WrongPermissions { dir: dir.to_owned() });
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum StateDirError {
    #[error("can't find the directory for the daemon's files: {0}")]
    Unknown(io::Error),
    #[error("can't create or open the directory {}: {error}", dir.display())]
    Create { dir: PathBuf, error: io::Error },
    #[error(
        "the owner of {} is {}, and not {}. If you know where the directory is from, remove it \
         and try again",
        dir.display(), theirs.as_str(), ours.as_str()
    )]
    WrongOwner { dir: PathBuf, theirs: Sid, ours: Sid },
    #[error(
        "the permissions of {} aren't the ones that watchgoose sets, so others may be \
         able to change the files in it. Look at what is in there, remove the directory, \
         and try again",
        dir.display()
    )]
    WrongPermissions { dir: PathBuf },
    #[error(
        "{} can't be the state file of a daemon that runs as administrator, because normal \
         programs could change it. Leave out --statefile, or choose a path in {}",
        file.display(), dir.display()
    )]
    Unprotected { file: PathBuf, dir: PathBuf },
}

// <llm-prose>
/// Opens or creates `path` without allowing other writers.
///
/// We don't use `File::try_lock` because other processes couldn't even read a locked
/// file, and they need the process ID inside it.
// </llm-prose>
pub fn open_and_lock(path: &Path) -> Result<File, LockError> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ)
        .open(path);
    opened.map_err(|error| {
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
            LockError::held(path)
        } else {
            LockError::Open { path: path.to_owned(), error }
        }
    })
}

// <llm-prose>
/// The lock file prevents two daemons from sharing a state file. Two daemons can't use
/// the same named pipe anyway.
// </llm-prose>
pub fn lock_path(paths: &Paths) -> PathBuf {
    paths.state_file.with_added_extension("lock")
}

// <llm-prose>
/// Unlike `std`, this omits `\\?\` where safe because clients send `C:\src`.
///
/// We reject remote and device paths without opening them, so a request can't make us log
/// in to a server (`\\server\share`) or connect to a named pipe (`\\.\pipe\name`).
// </llm-prose>
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    if let Some(Component::Prefix(prefix)) = absolute(path)?.components().next() {
        match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            Prefix::Verbatim(_)
            | Prefix::VerbatimUNC(..)
            | Prefix::DeviceNS(_)
            | Prefix::UNC(..) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the path isn't on a drive with a letter",
                ));
            }
        }
    }
    dunce::canonicalize(path)
}

// <llm-prose>
/// The library's paths always start with `\\?\`.
// </llm-prose>
pub fn plain_path(path: &Path) -> &Path {
    dunce::simplified(path)
}

pub fn is_known_to_be_canonical(_path: &Path) -> bool {
    false
}

pub fn access_time_of(path: &Path) -> io::Result<(FileId, Timestamp)> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let accessed = file.metadata()?.last_access_time().cast_signed();
    Ok((stat_file(&file)?.id, Timestamp::from_windows(accessed)))
}

// <llm-prose>
/// A process's current directory keeps its volume from being removed, and the daemon can
/// run for weeks. We move it to `%ProgramData%`, which is always present.
// </llm-prose>
pub fn permanent_dir() -> io::Result<PathBuf> {
    known_folder(&FOLDERID_ProgramData)
}

// <llm-prose>
/// Windows can't sync a directory, and NTFS and ReFS record renames in their own logs.
// </llm-prose>
pub fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

// <llm-prose>
/// On Windows, opening a file for writing never waits for a reader.
// </llm-prose>
pub fn open_if_special(_: &OpenOptions, _: &Path) -> io::Result<Opened> {
    Ok(Opened::Ordinary)
}

pub fn open_without_waiting(options: &OpenOptions, path: &Path) -> io::Result<File> {
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::DaemonLock;
    use std::{
        fs,
        time::{Duration, UNIX_EPOCH},
    };
    use watchgoose_types::units::ProcessId;

    #[test]
    fn others_can_read_the_process_id_in_a_lock_file() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("lock");
        let first = DaemonLock::acquire(&path).expect("nobody has the lock");
        let pid = ProcessId::current();
        assert_eq!(fs::read_to_string(&path).expect("file read"), pid.to_string());
        fs::write(&path, "").expect_err("the daemon has the file");
        let error = DaemonLock::acquire(&path).expect_err("the lock is held");
        let expected = LockError::Held { path: path.clone(), owner: Some(pid) };
        assert_eq!(error.to_string(), expected.to_string());
        drop(first);
        DaemonLock::acquire(&path).expect("the lock was released");
    }

    #[test]
    fn a_state_directory_of_another_owner_is_refused() {
        let base = tempfile::tempdir().expect("directory created");
        let ours = base.path().join("ours");
        for _ in 0..2 {
            let prepared = prepare_state_dir(Some(ours.clone()));
            assert_eq!(prepared.expect("it is ours"), ours);
        }
        let dir = known_folder(&FOLDERID_ProgramData).expect("there is one");
        let error = prepare_state_dir(Some(dir)).expect_err("it isn't ours");
        assert!(error.to_string().contains("is S-1-5-18, and not"), "{error}");
    }

    #[test]
    fn a_state_directory_with_other_permissions_is_refused() {
        let base = tempfile::tempdir().expect("directory created");
        let dir = base.path().join("open");
        fs::create_dir(&dir).expect("directory created");
        let error = prepare_state_dir(Some(dir.clone())).expect_err("it is too open");
        let expected = StateDirError::WrongPermissions { dir };
        assert_eq!(error.to_string(), expected.to_string());
    }

    #[test]
    fn an_administrator_only_uses_a_state_file_in_its_own_directory() {
        let base = tempfile::tempdir().expect("directory created");
        let dir = base.path().join("ours");
        let check = |file: PathBuf| check_state_file(&file, Some(&dir));
        check(dir.join("state")).expect("it is in our directory");
        for file in [base.path().join("state"), dir.join(r"..\state")] {
            let is_refused = check(file.clone()).is_err();
            let ours = is_administrator().expect("we know who we are");
            assert_eq!(is_refused, ours, "{}", file.display());
        }
    }

    #[test]
    fn the_access_time_is_that_of_the_file() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("file");
        let file = File::create(&path).expect("file created");
        let accessed = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let times = fs::FileTimes::new().set_accessed(accessed);
        file.set_times(times).expect("time set");
        let id = stat_file(&file).expect("the file is open").id;
        let expected = (id, Timestamp::from_raw(1_000_000, 0));
        assert_eq!(access_time_of(&path).expect("the file is there"), expected);
    }
}
