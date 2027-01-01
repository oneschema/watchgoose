// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use rustix::process::{Resource, getrlimit};
use std::ffi::CStr;
#[cfg(target_os = "macos")]
use std::ptr;
use watchgoose_core::directory_fds::OpenFileLimits;

// <llm-prose>
/// Returns the per-process and system-wide limits on open files.
///
/// - The process limit is soft `RLIMIT_NOFILE`, or [`max_files_per_process`] if that is
///   lower.
/// - The system-wide limit is read only on macOS, and is `None` elsewhere.
// </llm-prose>
#[cfg(unix)]
pub fn open_file_limits() -> OpenFileLimits {
    let own = getrlimit(Resource::Nofile).current;
    let own = own.and_then(|own| usize::try_from(own).ok()).unwrap_or(usize::MAX);
    OpenFileLimits {
        process: max_files_per_process().map_or(own, |most| own.min(most)),
        system: read_sysctl(c"kern.maxfiles"),
    }
}

// <llm-prose>
/// Returns the limits on open files.
///
/// Windows has no fixed limit on a process's handles that a program can read, so this
/// reports none.
// </llm-prose>
#[cfg(windows)]
pub fn open_file_limits() -> OpenFileLimits {
    OpenFileLimits { process: usize::MAX, system: None }
}

// <llm-prose>
/// Returns macOS's `kern.maxfilesperproc`, which caps open files per process even when
/// `RLIMIT_NOFILE` is higher.
///
/// Returns `None` on other operating systems or if the value can't be read.
// </llm-prose>
pub fn max_files_per_process() -> Option<usize> {
    read_sysctl(c"kern.maxfilesperproc")
}

#[cfg(target_os = "macos")]
fn read_sysctl(name: &CStr) -> Option<usize> {
    let mut value: libc::c_int = 0;
    let mut size = size_of_val(&value);
    // <llm-prose>
    // SAFETY:
    //
    // - `name` is a `CStr`, so it is NUL-terminated.
    // - `value` is valid for writing `size` bytes, because `size` starts as the size of
    //   `value`. Every bit pattern is a valid `c_int`.
    // - `size` is valid for reading and writing.
    // - The new value is a null pointer of length zero, so this call only reads.
    // </llm-prose>
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result == 0 { usize::try_from(value).ok() } else { None }
}

#[cfg(not(target_os = "macos"))]
fn read_sysctl(_name: &CStr) -> Option<usize> {
    None
}
