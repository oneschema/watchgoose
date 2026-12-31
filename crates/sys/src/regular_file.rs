// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use rustix::{
    fs::{Mode, OFlags, open},
    io::Errno as RawErrno,
};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};
#[cfg(windows)]
use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;

// <llm-prose>
/// Opens a regular file for reading, following symlinks.
///
/// Returns an error for non-regular files such as directories, devices, or FIFOs, and
/// never waits for a FIFO's writer. Use this for project files, since a cloned repository
/// can contain a symlink to `/dev/zero`, which never ends.
// </llm-prose>
pub fn open_regular_file(path: &Path) -> io::Result<File> {
    let file = open_without_waiting(path)?;
    let kind = file.metadata()?.file_type();
    if kind.is_file() {
        return Ok(file);
    }
    #[cfg(unix)]
    if kind.is_dir() {
        return Err(RawErrno::ISDIR.into());
    }
    Err(io::Error::other("it isn't a regular file"))
}

// <llm-prose>
/// Reads a regular file using [`open_regular_file`], failing if it exceeds `max_size`
/// bytes so a project file can't exhaust memory.
// </llm-prose>
pub fn read_regular_file(path: &Path, max_size: u64) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    let file = open_regular_file(path)?;
    file.take(max_size.saturating_add(1)).read_to_end(&mut contents)?;
    if contents.len() as u64 > max_size {
        let problem = format!("it is too large, because the limit is {max_size} bytes");
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, problem));
    }
    Ok(contents)
}

#[cfg(unix)]
fn open_without_waiting(path: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok(open(path, flags, Mode::empty())?.into())
}

// <llm-prose>
// A symlink can point to a named pipe, and `SECURITY_ANONYMOUS` stops the pipe's server
// from impersonating this user.
// </llm-prose>
#[cfg(windows)]
fn open_without_waiting(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).security_qos_flags(SECURITY_ANONYMOUS).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn a_file_can_be_as_large_as_the_limit() {
        let dir = tempdir().expect("directory created");
        let path = dir.path().join("file");
        fs::write(&path, "12345").expect("file written");
        assert_eq!(read_regular_file(&path, 5).expect("it fits"), b"12345");
        let error = read_regular_file(&path, 4).expect_err("it is too large");
        assert_eq!(error.to_string(), "it is too large, because the limit is 4 bytes");
        let error = read_regular_file(&dir.path().join("gone"), 5);
        let error = error.expect_err("nothing is there");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        read_regular_file(dir.path(), 5).expect_err("this is a directory");
    }

    #[cfg(windows)]
    #[test]
    fn a_device_isnt_a_regular_file() {
        read_regular_file(Path::new(r"\\.\NUL"), 5).expect_err("this is a device");
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_read() {
        use rustix::fs::CWD;
        use std::os::unix::fs::symlink;

        let dir = tempdir().expect("directory created");
        let at = |name| dir.path().join(name);
        let mode = Mode::RUSR | Mode::WUSR;
        // <llm-prose>
        // On macOS, only the superuser can create a FIFO with `mknod`.
        // </llm-prose>
        #[cfg(not(target_os = "macos"))]
        rustix::fs::mknodat(CWD, at("fifo"), rustix::fs::FileType::Fifo, mode, 0)
            .expect("FIFO created");
        #[cfg(target_os = "macos")]
        rustix::fs::mkfifoat(CWD, at("fifo"), mode).expect("FIFO created");
        symlink("/dev/zero", at("zero")).expect("symlink created");
        for name in ["fifo", "zero"] {
            let error = read_regular_file(&at(name), 5).expect_err("it isn't a file");
            assert_eq!(error.to_string(), "it isn't a regular file", "{name}");
        }
        let error = read_regular_file(dir.path(), 5).expect_err("this is a directory");
        assert_eq!(error.raw_os_error(), Some(RawErrno::ISDIR.raw_os_error()));

        fs::write(at("file"), "text").expect("file written");
        symlink("file", at("link")).expect("symlink created");
        assert_eq!(read_regular_file(&at("link"), 5).expect("it is a file"), b"text");
    }
}
