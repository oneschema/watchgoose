// SPDX-License-Identifier: MPL-2.0

use std::{
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null,
};
use windows_sys::Win32::System::JobObjects::CreateJobObjectW;

// <llm-prose>
/// By default, closing the job object doesn't terminate the processes in it. Unless the
/// caller sets a limit, any processes that a command leaves behind keep running, as on Unix.
// </llm-prose>
pub fn create_job() -> io::Result<OwnedHandle> {
    // <llm-prose>
    // SAFETY: Both pointer arguments are optional, and passing null requests default
    // permissions and an unnamed job object.
    // </llm-prose>
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // <llm-prose>
    // SAFETY: `CreateJobObjectW` succeeded, so `job` is a valid, open handle that we
    // exclusively own and can close with `CloseHandle`.
    // </llm-prose>
    Ok(unsafe { OwnedHandle::from_raw_handle(job) })
}
