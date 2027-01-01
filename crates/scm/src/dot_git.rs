// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::ScmError,
    repository::{MAX_PATH_LEN, look_up, path_from, read_path_file},
};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};
use watchgoose_sys::open_regular_file;

// <llm-prose>
/// Git refuses to work below a `.git` file that doesn't name a repository, so that
/// returns an error.
///
/// We check the disk because a watch can hide `.git`.
// </llm-prose>
pub(crate) fn is_git(dir: &Path) -> Result<bool, ScmError> {
    let dot_git = dir.join(".git");
    let Some(metadata) = look_up(&dot_git, fs::metadata)? else { return Ok(false) };
    if metadata.is_dir() {
        return is_repository(&dot_git);
    }
    let invalid =
        |reason: String| ScmError::InvalidGitFile { path: dot_git.clone(), reason };
    if !metadata.is_file() {
        return Err(invalid("it isn't a regular file".to_owned()));
    }
    if metadata.len() > MAX_PATH_LEN {
        return Err(invalid("it is too large".to_owned()));
    }
    let Some(contents) = look_up(&dot_git, read_path_file)? else { return Ok(false) };
    let Some(name) = contents.strip_prefix(b"gitdir: ") else {
        return Err(invalid("it doesn't start with `gitdir: `".to_owned()));
    };
    let path = path_from(without_line_end(name));
    let path = path.filter(|path| !path.as_os_str().is_empty());
    let path = dir.join(path.ok_or_else(|| invalid("it names no path".to_owned()))?);
    if !is_repository(&path)? {
        return Err(invalid(format!("{} isn't a Git repository", path.display())));
    }
    Ok(true)
}

// <llm-prose>
/// An invalid `.git` file doesn't make an inner repository. When another error prevents
/// checking, we return `true` so no files are left out.
// </llm-prose>
pub(crate) fn is_inner_git(dir: &Path) -> bool {
    match is_git(dir) {
        Ok(is_git) => is_git,
        Err(ScmError::InvalidGitFile { .. }) => false,
        Err(_) => true,
    }
}

// <llm-prose>
/// This matches `is_git_directory` in Git's `setup.c`, except we don't check permissions
/// on `objects` and `refs`.
// </llm-prose>
fn is_repository(git_dir: &Path) -> Result<bool, ScmError> {
    let check = || -> Result<bool, ScmError> {
        if look_up(&git_dir.join("HEAD"), is_head)? != Some(true) {
            return Ok(false);
        }
        let common = match look_up(&git_dir.join("commondir"), read_path_file)? {
            Some(name) => match path_from(without_line_end(&name)) {
                Some(path) => git_dir.join(path),
                None => return Ok(false),
            },
            None => git_dir.to_owned(),
        };
        for name in ["objects", "refs"] {
            let found = look_up(&common.join(name), fs::metadata)?;
            if !found.is_some_and(|metadata| metadata.is_dir()) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    match check() {
        Err(ScmError::Lookup { error, .. })
            if error.kind() == io::ErrorKind::PermissionDenied =>
        {
            Ok(false)
        }
        result => result,
    }
}

fn is_head(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(fs::read_link(path)?.starts_with("refs"));
    }
    if !metadata.is_file() {
        return Ok(false);
    }
    let mut head = Vec::new();
    open_regular_file(path)?.take(256).read_to_end(&mut head)?;
    let id = head.get(..40);
    let is_id = id.is_some_and(|id| id.iter().all(u8::is_ascii_hexdigit));
    let name = head.strip_prefix(b"ref:").map(<[u8]>::trim_ascii_start);
    Ok(is_id || name.is_some_and(|name| name.starts_with(b"refs/")))
}

fn without_line_end(contents: &[u8]) -> Vec<u8> {
    let is_line_end = |byte: &u8| b"\r\n".contains(byte);
    let end = contents.iter().rposition(|byte| !is_line_end(byte));
    contents[..end.map_or(0, |end| end + 1)].to_vec()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[test]
    fn a_device_in_a_git_directory_isnt_read() {
        let dir = tempdir().expect("directory created");
        let git_dir = dir.path().join(".git");
        fs::create_dir(&git_dir).expect("directory created");
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("file written");
        let common = git_dir.join("commondir");
        symlink("/dev/zero", &common).expect("symlink created");
        let error = is_git(dir.path()).expect_err("this can't be a path");
        let expected = format!(
            "can't look for a repository at {}: it isn't a regular file",
            common.display()
        );
        assert_eq!(error.to_string(), expected);
        assert!(is_inner_git(dir.path()));
    }
}
