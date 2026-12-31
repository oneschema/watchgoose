// SPDX-License-Identifier: MPL-2.0

use crate::paths::LogTarget;
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle, RawHandle},
        process::CommandExt,
    },
    process::{Child, Command, ExitStatus},
    ptr, slice,
    time::Duration,
};
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessHandleInformation},
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, HANDLE_FLAG_INHERIT, OBJ_INHERIT, RtlNtStatusToDosError,
            STATUS_INFO_LENGTH_MISMATCH, SetHandleInformation,
        },
        System::{
            Console::{
                STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
                SetStdHandle,
            },
            Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, GetCurrentProcess},
        },
    },
};

// <llm-prose>
/// Prevents child processes from inheriting our handles, except the ones `Command` passes
/// to them.
///
/// Whoever starts us marks our output handles inheritable, and they stay that way.
/// Without clearing the flag, jj (which reads `watchman get-sockname` until EOF) would
/// wait until a daemon we started exits. Inherited handles can have any value, so we ask
/// Windows for our list of handles.
// </llm-prose>
pub fn stop_sharing_handles() -> io::Result<()> {
    for handle in inheritable_handles()? {
        // <llm-prose>
        // SAFETY: Clearing `HANDLE_FLAG_INHERIT` leaves the handle open. Nothing in this
        // process relies on the inherit flag, because `Command` makes inheritable copies
        // of handles it passes on and nothing else spawns processes.
        //
        // If another thread closed `handle` meanwhile, this either fails or clears the
        // flag on a reused handle, neither of which is unsafe. The tool has no thread
        // doing that, and the daemon calls this before starting any.
        // </llm-prose>
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

// <llm-prose>
/// `ProcessHandleInformation` starts with two `usize` fields (the handle count and an
/// unused field), followed by one `HandleEntry` per handle.
// </llm-prose>
const HANDLE_LIST_HEADER_LEN: usize = 2;

// <llm-prose>
/// Mirrors `PROCESS_HANDLE_TABLE_ENTRY_INFO`, which `windows-sys` doesn't define.
// </llm-prose>
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct HandleEntry {
    handle: usize,
    handle_count: usize,
    pointer_count: usize,
    granted_access: u32,
    object_type: u32,
    attributes: u32,
    reserved: u32,
}

fn inheritable_handles() -> io::Result<Vec<RawHandle>> {
    let mut buffer = vec![0_usize; 1024];
    let written = loop {
        let mut needed = 0;
        let len = u32::try_from(size_of_val(&buffer[..])).map_err(io::Error::other)?;
        // <llm-prose>
        // SAFETY: `GetCurrentProcess` returns a constant representing this process. The
        // call writes at most `len` bytes into `buffer`, which has that byte length, and
        // `needed` is a local.
        // </llm-prose>
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                ProcessHandleInformation,
                buffer.as_mut_ptr().cast(),
                len,
                &raw mut needed,
            )
        };
        let needed = needed as usize;
        if status >= 0 {
            break needed;
        }
        if status != STATUS_INFO_LENGTH_MISMATCH {
            // <llm-prose>
            // SAFETY: This only maps an integer status code to a Windows error code.
            // </llm-prose>
            let error = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        // <llm-prose>
        // Another thread can open handles before the next call, so we double the size for
        // headroom and always grow `buffer` so the loop ends.
        // </llm-prose>
        buffer.resize(needed.div_ceil(size_of::<usize>()).max(buffer.len()) * 2, 0);
    };
    let (header, entries) = buffer.split_at(HANDLE_LIST_HEADER_LEN);
    let count = header[0];
    let len = count.checked_mul(size_of::<HandleEntry>());
    let is_as_expected = len.is_some_and(|len| {
        len <= size_of_val(entries) && size_of_val(header) + len == written
    });
    if !is_as_expected {
        return Err(io::Error::other(
            "Windows returned its list of open handles in an unknown form",
        ));
    }
    // <llm-prose>
    // SAFETY: As checked above, `entries` holds at least `count` `HandleEntry` values
    // without overflowing. It is aligned to `usize`, matching `HandleEntry`'s alignment,
    // all bytes are initialized, and `HandleEntry` consists solely of integers with no
    // padding. `buffer` stays alive and unmodified while the slice is in use.
    // </llm-prose>
    let entries: &[HandleEntry] =
        unsafe { slice::from_raw_parts(entries.as_ptr().cast(), count) };
    let inheritable = entries.iter().filter(|entry| entry.attributes & OBJ_INHERIT != 0);
    Ok(inheritable.map(|entry| ptr::without_provenance_mut(entry.handle)).collect())
}

// <llm-prose>
/// Spawns a process that outlives us and our terminal.
///
/// - `CREATE_NO_WINDOW` gives it its own hidden console, so Ctrl-C or closing our
///   terminal won't reach it, and Windows won't pop up a window for each `git` it runs.
/// - `CREATE_BREAKAWAY_FROM_JOB` detaches it from our Windows job object (a process group
///   an editor or build system may have put us in so they can end together). Not every
///   job object allows breakaway, in which case the process stays in it and ends with it.
// </llm-prose>
pub fn spawn_in_background(command: &mut Command) -> io::Result<Child> {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
    match command.spawn() {
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            command.creation_flags(CREATE_NO_WINDOW).spawn()
        }
        result => result,
    }
}

// <llm-prose>
/// Prevents commands the daemon runs from inheriting handles it inherited from another
/// program, since a command could keep them open after the daemon exits.
///
/// We don't close those handles because we don't know what they are for.
// </llm-prose>
pub fn give_up_inherited_files() -> io::Result<()> {
    stop_sharing_handles()
}

pub fn leave_terminal() {}

pub fn raise_file_limit() -> io::Result<()> {
    Ok(())
}

pub fn priority_problem() -> Option<String> {
    None
}

pub fn open_log(log: &LogTarget) -> Result<Option<File>, String> {
    let path = match log {
        LogTarget::Stderr => return Ok(None),
        LogTarget::File(path) => path,
    };
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map(Some)
        .map_err(|error| format!("can't open the log file {}: {error}", path.display()))
}

pub fn open_null() -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("NUL")
        .map_err(|error| format!("can't open NUL: {error}"))
}

// <llm-prose>
/// The new handles stay open until the process exits. We close the old ones because
/// whoever started the daemon may read its output until EOF, as the tool does to tell
/// that the daemon has started.
// </llm-prose>
pub fn redirect_output(
    null: File,
    log: Option<File>,
    is_spawned: bool,
) -> Result<(), String> {
    let failed =
        |error: io::Error| format!("can't redirect stdin, stdout and stderr: {error}");
    // <llm-prose>
    // These locks stop only reads and writes that go through `std`'s locked stdin,
    // stdout, and stderr from using the old handles while we replace and close them.
    // Panic messages don't take the lock (see the `SAFETY` comment below).
    // </llm-prose>
    let stdin = io::stdin().lock();
    let stdout = io::stdout().lock();
    let stderr = io::stderr().lock();
    // <llm-prose>
    // Handles can repeat (for example with `--spawned > file 2>&1`), so we collect them
    // in a set to avoid closing one twice.
    // </llm-prose>
    let old = BTreeSet::from([
        stdin.as_raw_handle(),
        stdout.as_raw_handle(),
        stderr.as_raw_handle(),
    ]);
    let input = null.into_raw_handle();
    let output = match log {
        Some(log) => log.into_raw_handle(),
        None if is_spawned => input,
        None => stderr.as_raw_handle(),
    };
    for (which, handle) in [
        (STD_INPUT_HANDLE, input),
        (STD_OUTPUT_HANDLE, output),
        (STD_ERROR_HANDLE, output),
    ] {
        // <llm-prose>
        // SAFETY: Handles from `into_raw_handle` are open and unowned, so nothing closes
        // them. Otherwise `output` is stderr's handle (or null if there is no stderr),
        // which we skip closing below.
        // </llm-prose>
        unsafe { set_std_handle(which, handle) }.map_err(failed)?;
    }
    for handle in old {
        if handle.is_null() || handle == output {
            continue;
        }
        // <llm-prose>
        // SAFETY: Like `std`, we assume our parent passed valid standard handles, so each
        // non-null handle here is open and ours to close, and `old` prevents closing any
        // handle twice.
        //
        // Ordinary reads and writes through `std`'s stdin, stdout, and stderr won't use
        // `handle` from now on. `std` queries the current standard handle on each read or
        // write, none of the current standard handles is `handle`, and other threads
        // can't be in the middle of one because those operations need the locks we hold.
        //
        // We accept one exception: `std` doesn't take the stderr lock for its message on
        // any panic in another thread (including when `exit_on_panic` calls `std`'s
        // default hook), or on out-of-memory or stack overflow. If `handle` is closed at
        // that moment and a new file gets its value, that message goes to that file. The
        // process still exits afterward, though after an ordinary panic `exit_on_panic`
        // waits for the log for a limited time before aborting the process.
        // </llm-prose>
        drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    }
    Ok(())
}

// <llm-prose>
/// # Safety
///
/// `handle` must be open or null, and nothing may close it afterward because `std` uses
/// it for subsequent reads and writes.
// </llm-prose>
unsafe fn set_std_handle(which: STD_HANDLE, handle: RawHandle) -> io::Result<()> {
    // <llm-prose>
    // SAFETY: `SetStdHandle` only stores `handle`, and the caller guarantees later uses
    // are valid.
    // </llm-prose>
    if unsafe { SetStdHandle(which, handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// <llm-prose>
/// Windows has nothing like `alarm`, so if stderr is full and no thread can be started, a
/// panic can still block the process forever.
// </llm-prose>
pub fn exit_after(_timeout: Duration) {}

pub fn signal_of(_status: ExitStatus) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // <llm-prose>
    // Opening 1,000 files forces `inheritable_handles` to grow its initial buffer.
    // </llm-prose>
    #[test]
    fn an_inheritable_handle_is_found_among_many() {
        let open = |_| File::open("NUL").expect("NUL can be opened");
        let files: Vec<File> = (0..1000).map(open).collect();
        let marked = files.last().expect("there are files").as_raw_handle();
        let has_marked = || {
            inheritable_handles().expect("the handles can be listed").contains(&marked)
        };
        assert!(!has_marked());
        let flags = HANDLE_FLAG_INHERIT;
        // <llm-prose>
        // SAFETY: `files` still owns `marked`, so the handle is open, and this only sets
        // its inherit flag.
        // </llm-prose>
        assert_ne!(unsafe { SetHandleInformation(marked, flags, flags) }, 0);
        assert!(has_marked());
        stop_sharing_handles().expect("the marks can be removed");
        assert!(!has_marked());
    }
}
