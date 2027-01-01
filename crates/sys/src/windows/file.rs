// SPDX-License-Identifier: MPL-2.0

use super::stat_file;
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use watchgoose_core::stat::{FileKind, Stat};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND},
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    },
    System::{IO::DeviceIoControl, Ioctl::FSCTL_GET_REPARSE_POINT},
};

const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;

// <llm-prose>
/// Opens what should be a regular file for reading, returning `None` if nothing is at
/// `path`. The caller must still verify that it opened the right file.
///
/// Unlike on other operating systems, this opens a symlink itself and also opens a
/// directory. The caller's check catches that it isn't the reported file.
// </llm-prose>
pub fn open_file(path: &Path) -> io::Result<Option<File>> {
    none_if_replaced(OpenOptions::new().read(true).custom_flags(NO_FOLLOW).open(path))
}

pub fn stat_path(path: &Path) -> io::Result<Option<Stat>> {
    open_for_stat(path)?.map(|file| stat_file(&file)).transpose()
}

fn open_for_stat(path: &Path) -> io::Result<Option<File>> {
    let opening = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(NO_FOLLOW)
        .open(path);
    none_if_replaced(opening)
}

fn none_if_replaced<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    let replaced = [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_INVALID_NAME];
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error
                .raw_os_error()
                .and_then(|number| u32::try_from(number).ok())
                .is_some_and(|number| replaced.contains(&number)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub stat: Stat,
    pub target: PathBuf,
}

impl Link {
    // <llm-prose>
    /// Reads the metadata and target of the symlink or junction at `path` from a single
    /// open handle, so both belong to the same link even if `path` is replaced during the
    /// call.
    ///
    /// Returns `Ok(None)`, not an error, if nothing is at `path`, if something else is
    /// there, or if it is another kind of reparse point (including one that stands for
    /// another file, such as a mounted volume without a drive letter, because it has no
    /// path target).
    ///
    /// The link's target is what the link stores, matching `std::fs::read_link` (an
    /// absolute path for a junction).
    // </llm-prose>
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(link) = open_for_stat(path)? else { return Ok(None) };
        let stat = stat_file(&link)?;
        if stat.kind != FileKind::Symlink {
            return Ok(None);
        }
        Ok(target_of(&link)?.map(|target| Self { stat, target }))
    }
}

const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const SYMLINK_FLAG_RELATIVE: u16 = 1;
const REPARSE_BUFFER_UNITS: usize = 16 * 1024 / 2;

fn target_of(link: &File) -> io::Result<Option<PathBuf>> {
    let mut buffer = vec![0_u16; REPARSE_BUFFER_UNITS];
    let mut written = 0;
    // <llm-prose>
    // SAFETY: `link` is an open handle that `Link::read` opened without overlapped I/O.
    // That matters because on an overlapped handle, a control request without an
    // `OVERLAPPED` can return before the kernel writes its result. `buffer` is valid for
    // writing `REPARSE_BUFFER_UNITS * 2` bytes (any bytes are valid `u16`s), `written` is
    // valid for one `u32`, there is no input buffer, and the call isn't overlapped.
    // </llm-prose>
    let is_read = unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            null(),
            0,
            buffer.as_mut_ptr().cast(),
            (REPARSE_BUFFER_UNITS * 2) as u32,
            &raw mut written,
            null_mut(),
        )
    };
    if is_read == 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(written as usize / 2);
    Ok(parse_target(&buffer))
}

// <llm-prose>
/// Parses a symlink or junction target from a `REPARSE_DATA_BUFFER` in 16-bit units,
/// returning `None` for other tags or truncated data.
///
/// ```text
/// tag (2 units), data length, reserved
/// offset and length of the substitute name
/// offset and length of the shown name
/// flags (2 units), only in a symlink's data
/// the names
/// ```
///
/// The _substitute name_ is the path the kernel follows, whereas the shown name is for
/// display. Offsets and lengths are in bytes, and the offsets count from the start of the
/// names.
// </llm-prose>
fn parse_target(data: &[u16]) -> Option<PathBuf> {
    let [tag_low, tag_high, _length, _reserved, offset, length, _, _, rest @ ..] = data
    else {
        return None;
    };
    let tag = u32::from(*tag_low) | u32::from(*tag_high) << 16;
    let (names, is_relative) = match tag {
        IO_REPARSE_TAG_SYMLINK => {
            let [flags, _, names @ ..] = rest else { return None };
            (names, flags & SYMLINK_FLAG_RELATIVE != 0)
        }
        IO_REPARSE_TAG_MOUNT_POINT => (rest, false),
        _ => return None,
    };
    let start = usize::from(*offset) / 2;
    let name = names.get(start..start + usize::from(*length) / 2)?;
    let prefix: Vec<u16> = r"\??\".encode_utf16().collect();
    let name = match name.strip_prefix(&prefix[..]) {
        Some(stripped) if !is_relative => stripped,
        Some(_) | None => name,
    };
    Some(OsString::from_wide(name).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::fs::symlink_file, process::Command};

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn reparse_data(
        tag: u32,
        flags: Option<u16>,
        substitute: &str,
        shown: &str,
    ) -> Vec<u16> {
        let (substitute, shown) = (units(substitute), units(shown));
        let mut data = vec![tag as u16, (tag >> 16) as u16, 0, 0];
        data.extend([
            (shown.len() * 2) as u16,
            (substitute.len() * 2) as u16,
            0,
            (shown.len() * 2) as u16,
        ]);
        data.extend(flags.map(|flags| [flags, 0]).into_iter().flatten());
        data.extend(shown);
        data.extend(substitute);
        data
    }

    #[test]
    fn targets_are_parsed() {
        let target = |tag, flags, substitute| {
            parse_target(&reparse_data(tag, flags, substitute, "shown"))
        };
        let relative =
            target(IO_REPARSE_TAG_SYMLINK, Some(SYMLINK_FLAG_RELATIVE), r"..\a");
        assert_eq!(relative, Some(PathBuf::from(r"..\a")));
        let absolute = target(IO_REPARSE_TAG_SYMLINK, Some(0), r"\??\D:\a");
        assert_eq!(absolute, Some(PathBuf::from(r"D:\a")));
        let junction = target(IO_REPARSE_TAG_MOUNT_POINT, None, r"\??\D:\dir");
        assert_eq!(junction, Some(PathBuf::from(r"D:\dir")));
        assert_eq!(target(0x9000_001A, None, "x"), None);
    }

    #[test]
    fn data_that_is_cut_short_has_no_target() {
        let data = reparse_data(IO_REPARSE_TAG_SYMLINK, Some(0), r"\??\D:\a", "shown");
        for length in 0..data.len() {
            assert_eq!(parse_target(&data[..length]), None, "{length} units");
        }
    }

    #[test]
    fn only_links_have_a_target() {
        let base = tempfile::tempdir().expect("test directory created");
        let path = |name: &str| base.path().join(name);
        fs::write(path("file"), "").expect("file written");
        fs::create_dir(path("dir")).expect("directory created");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/j"])
            .args([path("junction"), path("dir")])
            .output()
            .expect("cmd runs");
        assert!(made.status.success(), "{made:?}");
        let target = |name: &str| {
            let link = Link::read(&path(name)).expect("it can be read");
            link.map(|link| link.target)
        };
        assert_eq!(target("file"), None);
        assert_eq!(target("dir"), None);
        assert_eq!(target("gone"), None);
        let dir = path("dir").canonicalize().expect("the directory is there");
        let junction = target("junction").expect("the junction has a target");
        assert_eq!(junction.canonicalize().expect("the target is there"), dir);
        // <llm-prose>
        // Creating a symlink requires a privilege or Developer Mode, so this check runs
        // only where allowed.
        // </llm-prose>
        if symlink_file("gone", path("link")).is_ok() {
            assert_eq!(target("link"), Some(PathBuf::from("gone")));
        }
    }

    #[test]
    fn a_file_is_opened_and_a_missing_one_isnt() {
        let base = tempfile::tempdir().expect("test directory created");
        fs::write(base.path().join("file"), "x").expect("file written");
        let opened = |name: &str| open_file(&base.path().join(name)).expect("no error");
        assert!(opened("file").is_some());
        assert!(opened("dir-that-is-missing/file").is_none());
        assert!(opened("missing").is_none());
        assert!(opened(".").is_some(), "a directory is opened, for the caller to check");
    }
}
