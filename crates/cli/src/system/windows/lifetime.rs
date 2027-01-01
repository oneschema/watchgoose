// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Ties child processes to the lifetime of the current process.
//!
//! On Windows, child processes keep running when their parent is killed. To prevent that,
//! `watchman.exe` assigns itself to a job object that terminates all processes in the job
//! once the last handle to the job is closed. Windows closes that handle no matter how
//! `watchman.exe` exits, including when it is killed.
// </llm-prose>

use super::job::create_job;
use std::{
    io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    ptr::from_ref,
    thread,
};
use windows_sys::{
    Win32::System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        JobObjects::{
            AssignProcessToJobObject, JOB_OBJECT_LIMIT,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_LIMIT_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::GetCurrentProcess,
    },
    core::BOOL,
};

pub struct SharedLifetime {
    job: OwnedHandle,
}

impl SharedLifetime {
    // <llm-prose>
    /// Ties any child processes started from now on to the lifetime of this process.
    ///
    /// Child processes inherit the job object as they start, so there is no race window in
    /// which a child could outlive this process.
    // </llm-prose>
    pub fn start() -> io::Result<Self> {
        let this = Self { job: create_job()? };
        this.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // <llm-prose>
        // SAFETY: `GetCurrentProcess` has no preconditions, and its return value is always a
        // valid handle for the current process. `self.job` is an open handle.
        // </llm-prose>
        let is_in_job = unsafe {
            AssignProcessToJobObject(this.job.as_raw_handle(), GetCurrentProcess())
        } != 0;
        if is_in_job { Ok(this) } else { Err(io::Error::last_os_error()) }
    }

    // <llm-prose>
    /// Lets any child processes that are still running outlive this process.
    // </llm-prose>
    pub fn end(self) -> io::Result<()> {
        self.set_limits(0)
    }

    fn set_limits(&self, limits: JOB_OBJECT_LIMIT) -> io::Result<()> {
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: limits,
                ..Default::default()
            },
            ..Default::default()
        };
        // <llm-prose>
        // SAFETY: `self.job` is an open handle. `info` is a valid local variable of the type
        // expected by `JobObjectExtendedLimitInformation`, the length argument matches its
        // size, and the call only reads from it.
        // </llm-prose>
        let is_set = unsafe {
            SetInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                from_ref(&info).cast(),
                size_of_val(&info) as u32,
            )
        } != 0;
        if is_set { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

// <llm-prose>
/// Lets the child process decide how to handle Ctrl+C.
///
/// Without this, both this process and the child receive Ctrl+C, and this process would
/// exit first.
// </llm-prose>
pub fn leave_console_events_to_child() -> io::Result<()> {
    // <llm-prose>
    // SAFETY: `wait_for_child` has the signature that Windows expects, and because it is a
    // function in this binary, it remains valid until the process exits. It touches no
    // shared state, so Windows can safely call it on any thread at any time.
    // </llm-prose>
    let is_set = unsafe { SetConsoleCtrlHandler(Some(wait_for_child), 1) } != 0;
    if is_set { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// <llm-prose>
/// Console control handler that lets the child process control shutdown.
///
/// For Ctrl+C and Ctrl+Break, reporting that the event was handled is enough. If the
/// console window is closed or the user logs out, Windows terminates the process as soon as
/// this handler returns, so it never returns for those events. The process then exits
/// together with the child.
// </llm-prose>
extern "system" fn wait_for_child(event: u32) -> BOOL {
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => 1,
        _ => loop {
            thread::park();
        },
    }
}
