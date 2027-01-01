// SPDX-License-Identifier: MPL-2.0

use gander::Errno;
use std::io;
use windows_sys::Win32::Foundation::{
    ERROR_CANT_RESOLVE_FILENAME, ERROR_COMMITMENT_LIMIT, ERROR_NO_SYSTEM_RESOURCES,
    ERROR_NOT_ENOUGH_MEMORY, ERROR_SHARING_VIOLATION, ERROR_TOO_MANY_OPEN_FILES,
};

// <llm-prose>
/// `ERROR_CANT_RESOLVE_FILENAME` means the path contains a loop of links.
// </llm-prose>
pub fn is_permanent(error: Errno) -> bool {
    error.raw() == ERROR_CANT_RESOLVE_FILENAME as i32
}

// <llm-prose>
/// These errors can clear on their own. For example, `ERROR_SHARING_VIOLATION` occurs
/// when another handle blocks our access to the file, such as while the program is being
/// replaced.
// </llm-prose>
pub fn is_start_retryable(error: &io::Error) -> bool {
    let retryable = [
        ERROR_COMMITMENT_LIMIT,
        ERROR_NO_SYSTEM_RESOURCES,
        ERROR_NOT_ENOUGH_MEMORY,
        ERROR_SHARING_VIOLATION,
        ERROR_TOO_MANY_OPEN_FILES,
    ];
    error.raw_os_error().is_some_and(|code| retryable.contains(&code.cast_unsigned()))
}

pub fn describe_watch_limit(_error: Errno) -> Option<&'static str> {
    None
}
