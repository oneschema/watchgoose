// SPDX-License-Identifier: MPL-2.0

use std::{
    io,
    path::{self, Path, PathBuf, is_separator},
};

// <llm-prose>
/// Makes `path` absolute like [`std::path::absolute`], turning a trailing `/.` into `/`
/// instead of stripping it.
///
/// On Unix, `file/.` exists only if `file` is a directory, and `link/.` refers to the
/// symlink's target. On Windows, the operating system ignores a trailing `\.`, so nothing
/// is lost.
// </llm-prose>
#[expect(clippy::disallowed_methods, reason = "this adds what it leaves out")]
pub fn absolute(path: &Path) -> io::Result<PathBuf> {
    let mut absolute = path::absolute(path)?;
    if names_a_directory(path) {
        absolute.push("");
    }
    Ok(absolute)
}

// <llm-prose>
/// Returns whether `path` ends with a separator (or `/.` on Unix), which can match only a
/// directory and makes the operating system follow a symlink there.
///
/// `Path::file_name` and `Path::components` don't show the difference.
// </llm-prose>
pub fn names_a_directory(path: &Path) -> bool {
    let path = path.as_os_str().as_encoded_bytes();
    let path = if cfg!(unix) { path.strip_suffix(b".").unwrap_or(path) } else { path };
    path.last().is_some_and(|last| is_separator(char::from(*last)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_a_path_keeps_its_meaning() {
        for (path, expected, is_directory) in [
            ("/a", "/a", false),
            ("/a.", "/a.", false),
            ("/a/.b", "/a/.b", false),
            ("/a/..", "/a/..", false),
            ("/a/", "/a/", true),
            ("/a/.", "/a/", true),
            ("/a/./", "/a/", true),
            ("/a/../.", "/a/../", true),
            ("/", "/", true),
            ("/.", "/", true),
        ] {
            let path = Path::new(path);
            let absolute = absolute(path).expect("no lookup is needed");
            assert_eq!(absolute.as_os_str(), expected, "{path:?}");
            assert_eq!(names_a_directory(path), is_directory, "{path:?}");
        }
    }
}
