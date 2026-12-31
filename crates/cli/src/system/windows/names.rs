// SPDX-License-Identifier: MPL-2.0

use std::{borrow::Cow, ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};
use watchy_core::wtf8;

pub fn bytes_of(name: &OsStr) -> Cow<'_, [u8]> {
    match name.to_str() {
        Some(name) => name.as_bytes().into(),
        None => wtf8::from_wide(&name.encode_wide().collect::<Vec<_>>()).into(),
    }
}

// <llm-prose>
/// Formats a path as daemon answers show it, using `/` separators (for example,
/// `C:/src/repo`) to match Watchman.
///
/// Paths starting with `\\`, such as named pipes or `\\?\C:\nul`, are left unchanged
/// because Windows doesn't always accept `/` in them.
// </llm-prose>
pub fn shown_path(path: &Path) -> Cow<'_, [u8]> {
    let bytes = bytes_of(path.as_os_str());
    if bytes.starts_with(br"\\") || !bytes.contains(&b'\\') {
        return bytes;
    }
    let slashes = bytes.iter().map(|byte| if *byte == b'\\' { b'/' } else { *byte });
    slashes.collect::<Vec<_>>().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_shown_with_slashes() {
        for (path, shown) in [
            (r"C:\src\repo", "C:/src/repo"),
            (r"..\a\b", "../a/b"),
            ("a", "a"),
            (r"\\.\pipe\watchy", r"\\.\pipe\watchy"),
        ] {
            assert_eq!(shown_path(Path::new(path)), shown.as_bytes());
        }
    }
}
