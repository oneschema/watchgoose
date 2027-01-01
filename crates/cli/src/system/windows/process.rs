// SPDX-License-Identifier: MPL-2.0

use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use watchgoose_types::units::ProcessId;
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

// <llm-prose>
/// A daemon told to stop.
///
/// We can't use its lock to tell when it exits, because the lock is next to the state
/// file and a command given only the pipe can't find it if the daemon started with
/// `--statefile`.
// </llm-prose>
#[derive(Debug)]
pub struct StoppingProcess(OwnedHandle);

impl StoppingProcess {
    // <llm-prose>
    /// Call this before telling the process to stop. Later, that ID can belong to another
    /// process.
    // </llm-prose>
    pub fn open(ProcessId(id): ProcessId) -> io::Result<Self> {
        // <llm-prose>
        // SAFETY: All arguments are plain integers, and `OpenProcess` fails if no process
        // has this ID.
        // </llm-prose>
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, id) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `OpenProcess` succeeded, so `process` is a uniquely owned open handle
        // that can be closed with `CloseHandle`.
        // </llm-prose>
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(process) }))
    }

    pub fn has_ended(&self) -> io::Result<bool> {
        // <llm-prose>
        // SAFETY: `self` owns the handle, so it stays open during the call, and it was
        // opened with `PROCESS_SYNCHRONIZE` as waiting requires. The call takes no
        // pointers.
        // </llm-prose>
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn the_end_of_a_process_is_noticed() {
        let mut command = Command::new("sort");
        let child = command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn();
        let mut child = child.expect("the command starts");
        let process = StoppingProcess::open(ProcessId(child.id()));
        let process = process.expect("the process is ours");
        assert!(!process.has_ended().expect("it can be asked"), "it reads its input");
        child.wait().expect("the process is a child");
        assert!(process.has_ended().expect("it can be asked"));
    }
}
