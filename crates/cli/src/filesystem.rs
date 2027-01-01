// SPDX-License-Identifier: MPL-2.0

use crate::system::sync_dir;
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::Builder;

// <llm-prose>
/// `remove_temporary_files` matches leftovers by filename pattern, so we use 16 random
/// characters to make colliding with another program's file very unlikely.
// </llm-prose>
const RANDOM_LEN: usize = 16;

// <llm-prose>
/// Creates or replaces `path` with `contents` at mode 0600, so other users can't read it.
///
/// If the daemon crashes partway through, `path` keeps either the complete old contents
/// or the complete new ones. After `Ok`, the new contents also survive a power failure
/// unless the file system can't sync a directory.
// </llm-prose>
pub fn replace_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidFilename)?;
    let prefix = temporary_prefix(path)?;
    let mut file =
        Builder::new().prefix(&prefix).rand_bytes(RANDOM_LEN).tempfile_in(dir)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    sync_dir(dir)
}

// <llm-prose>
/// Removes temporary files left by `replace_file` on `path` if the process was killed.
/// Call this only if no other process writes to `path`.
// </llm-prose>
pub fn remove_temporary_files(path: &Path) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidFilename)?;
    let prefix = temporary_prefix(path)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let random = name.as_encoded_bytes().strip_prefix(prefix.as_encoded_bytes());
        let is_ours = random.is_some_and(|random| {
            random.len() == RANDOM_LEN && random.iter().all(u8::is_ascii_alphanumeric)
        });
        if is_ours && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn temporary_prefix(path: &Path) -> io::Result<OsString> {
    let mut prefix = OsString::from(".");
    prefix.push(path.file_name().ok_or(io::ErrorKind::InvalidFilename)?);
    prefix.push(".watchgoose-new-");
    Ok(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replacing_a_file_keeps_it_private() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        for contents in ["first", "second"] {
            replace_file(&path, contents.as_bytes()).expect("file replaced");
            assert_eq!(fs::read_to_string(&path).expect("file read"), contents);
        }
        #[cfg(unix)]
        {
            let mode = fs::metadata(&path).expect("file exists").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(fs::read_dir(dir.path()).expect("directory read").count(), 1);
    }

    #[test]
    fn only_temporary_files_of_this_path_are_removed() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        let prefix = temporary_prefix(&path).expect("the path has a name");
        let mut leftover = Builder::new();
        let leftover = leftover.prefix(&prefix).rand_bytes(RANDOM_LEN);
        let leftover = leftover.tempfile_in(dir.path());
        let leftover = leftover.expect("file created").keep().expect("file kept");
        let others = [
            "state",
            "state.bad",
            ".state",
            ".state.new-backup",
            ".state.watchgoose-new-production",
            ".state.watchgoose-new-0123456789-12345",
            ".state.bad.watchgoose-new-0123456789abcdef",
            ".tmpabcdef",
        ];
        for name in others {
            fs::write(dir.path().join(name), "").expect("file written");
        }
        remove_temporary_files(&path).expect("the directory can be read");
        assert!(!leftover.1.exists());
        for name in others {
            assert!(dir.path().join(name).exists(), "{name}");
        }
    }
}
