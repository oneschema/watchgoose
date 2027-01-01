// SPDX-License-Identifier: MPL-2.0

use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
};
use watchgoose_core::wtf8;

pub fn bytes_of(name: &OsStr) -> Cow<'_, [u8]> {
    match name.to_str() {
        Some(name) => name.as_bytes().into(),
        None => wtf8::from_wide(&name.encode_wide().collect::<Vec<_>>()).into(),
    }
}

pub fn name_from(bytes: &[u8]) -> Option<Cow<'_, OsStr>> {
    match str::from_utf8(bytes) {
        Ok(name) => Some(OsStr::new(name).into()),
        Err(_) => wtf8::to_wide(bytes).map(|wide| OsString::from_wide(&wide).into()),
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

pub const HAS_BACKSLASH_SEPARATORS: bool = true;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_survives_the_conversion() {
        for wide in [vec![], vec![0x61, 0xE4, 0x4E2D], vec![0xD83D, 0xDE00], vec![0xD800]]
        {
            let name = OsString::from_wide(&wide);
            let bytes = bytes_of(&name);
            assert_eq!(name_from(&bytes).as_deref(), Some(name.as_os_str()));
        }
        assert_eq!(name_from(b"\xff"), None);
    }

    #[test]
    fn a_path_is_shown_with_slashes() {
        for (path, shown) in [
            (r"C:\src\repo", "C:/src/repo"),
            (r"..\a\b", "../a/b"),
            ("a", "a"),
            (r"\\.\pipe\watchgoose", r"\\.\pipe\watchgoose"),
        ] {
            assert_eq!(shown_path(Path::new(path)), shown.as_bytes());
        }
    }
}
