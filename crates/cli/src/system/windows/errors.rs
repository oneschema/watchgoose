// SPDX-License-Identifier: MPL-2.0

use watchy::Errno;
use windows_sys::Win32::Foundation::ERROR_CANT_RESOLVE_FILENAME;

// <llm-prose>
/// `ERROR_CANT_RESOLVE_FILENAME` means the path contains a loop of links.
// </llm-prose>
pub fn is_permanent(error: Errno) -> bool {
    error.raw() == ERROR_CANT_RESOLVE_FILENAME as i32
}

pub fn describe_watch_limit(_error: Errno) -> Option<&'static str> {
    None
}
