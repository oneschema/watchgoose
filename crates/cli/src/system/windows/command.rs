// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Windows has no signal to ask a windowless process to exit, so unlike on Unix, a
//! stopped command gets no chance to clean up.
// </llm-prose>

use crate::{error::CommandError, system::Exit};
use std::{
    ffi::{OsStr, OsString},
    future::pending,
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Command, ExitStatus},
    ptr::null,
};
use tokio::{process::Child, time::Instant};
use watchy_types::root_status::RunOutcome;
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
            Thread32Next,
        },
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject},
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread,
            THREAD_SUSPEND_RESUME,
        },
    },
};

pub type CommandId = u32;

// <llm-prose>
/// Rejects shell commands that would execute parts of appended file names.
///
/// For example, if a repository has a file named `a&calc.js` and a trigger appends file
/// names to `cmd /c build`, `cmd` runs `build a` and `calc.js`. PowerShell does the same
/// with `;`, unless the command runs a script (see `is_powershell_script`).
///
/// When the command is `build.cmd` directly, `Command` quotes the file names for `cmd` or
/// refuses them.
// </llm-prose>
pub fn check_command(
    program: &OsStr,
    args: &[OsString],
    append_files: bool,
) -> Result<(), CommandError> {
    let name = Path::new(program).file_stem().unwrap_or_default();
    let is = |shell: &str| name.eq_ignore_ascii_case(shell);
    let advice = if is("cmd") {
        "Use the .cmd or .bat file itself as the command, without `cmd /c`"
    } else if (is("powershell") || is("pwsh")) && !is_powershell_script(args) {
        "Write the command as `powershell -NoProfile -File script.ps1`. Before -File, only \
         -NoProfile, -NoLogo, -NonInteractive, -ExecutionPolicy and -WindowStyle are allowed"
    } else {
        return Ok(());
    };
    if !append_files {
        return Ok(());
    }
    Err(CommandError::validation(format!(
        "{} would run parts of some file names as commands. {advice}, or set append_files to \
         false",
        name.display()
    )))
}

// <llm-prose>
/// Checking for `-File` alone isn't enough to know PowerShell will pass later arguments
/// to a script (as in `-NoProfile -File script.ps1`):
///
/// - In `-Command Get-ChildItem -File`, `-File` belongs to `Get-ChildItem` and PowerShell
///   runs everything after it.
/// - If `-File` is last, the first file name becomes the script.
///
/// We accept only known options before `-File` and require a script after it, rejecting
/// `-` because PowerShell then reads commands from its input.
// </llm-prose>
fn is_powershell_script(args: &[OsString]) -> bool {
    const SWITCHES: [&str; 6] =
        ["-NoProfile", "-nop", "-NoLogo", "-nol", "-NonInteractive", "-noni"];
    const WITH_VALUE: [&str; 6] =
        ["-ExecutionPolicy", "-ep", "-ex", "-exec", "-WindowStyle", "-w"];
    const FILE: [&str; 2] = ["-File", "-f"];

    let is_in = |arg: &OsStr, names: &[&str]| {
        names.iter().any(|name| arg.eq_ignore_ascii_case(name))
    };
    let mut args = args.iter().map(OsString::as_os_str);
    while let Some(arg) = args.next() {
        if is_in(arg, &FILE) {
            return args.next().is_some_and(|script| !script.is_empty() && script != "-");
        }
        let is_known =
            is_in(arg, &SWITCHES) || is_in(arg, &WITH_VALUE) && args.next().is_some();
        if !is_known {
            return false;
        }
    }
    false
}

// <llm-prose>
/// `Command` looks for relative paths such as `tools\build.cmd` in the daemon's
/// directory, so we join them with `working_dir` instead.
// </llm-prose>
pub fn program_in(program: &OsStr, working_dir: &Path) -> OsString {
    if program.as_encoded_bytes().iter().any(|byte| br"/\".contains(byte)) {
        working_dir.join(program).into()
    } else {
        program.to_owned()
    }
}

pub struct ArgsRoom {
    used: usize,
    limit: usize,
}

impl ArgsRoom {
    pub fn new(program: &OsStr, args: &[OsString]) -> Self {
        // <llm-prose>
        // Windows allows up to 32,767 UTF-16 units. `cmd` (which runs batch files)
        // accepts only 8,191, and the margin leaves room for `cmd.exe` and its options.
        // </llm-prose>
        const LIMIT: usize = 32_000;
        const BATCH_LIMIT: usize = 7_500;
        let extension = Path::new(program).extension().unwrap_or_default();
        let is_batch =
            ["bat", "cmd"].iter().any(|batch| extension.eq_ignore_ascii_case(batch));
        let mut room =
            Self { used: 0, limit: if is_batch { BATCH_LIMIT } else { LIMIT } };
        for word in [program].into_iter().chain(args.iter().map(OsString::as_os_str)) {
            room.used += Self::cost(word.as_encoded_bytes());
        }
        room
    }

    pub fn take(&mut self, arg: &[u8]) -> bool {
        self.used += Self::cost(arg);
        self.used <= self.limit
    }

    // <llm-prose>
    /// Upper bound on what `Command` writes for `word`: a space, two quotes, and up to
    /// seven extra units per character that needs escaping (a string never has more
    /// UTF-16 units than bytes).
    // </llm-prose>
    fn cost(word: &[u8]) -> usize {
        let escaped = word.iter().filter(|byte| br#"%"\"#.contains(byte));
        3 + word.len() + 7 * escaped.count()
    }
}

#[derive(Debug)]
pub struct ChildExits;

impl ChildExits {
    pub fn new() -> Self {
        Self
    }

    pub async fn next(&mut self, running: Option<&mut RunningCommand>) {
        match running {
            Some(running) => {
                if let Err(error) = running.child.wait().await {
                    running.failure = Some(error);
                }
            }
            None => pending().await,
        }
    }
}

pub fn outcome_of(status: ExitStatus) -> RunOutcome {
    RunOutcome::Exited(status.code().expect("processes always have an exit code here"))
}

pub struct RunningCommand {
    child: Box<Child>,
    id: CommandId,
    // <llm-prose>
    /// The command's Windows job object. Processes the command starts join it too and
    /// can't leave, so all of them can be terminated together.
    // </llm-prose>
    job: OwnedHandle,
    was_ended: bool,
    failure: Option<io::Error>,
}

impl RunningCommand {
    // <llm-prose>
    /// Spawns `command` in its own job object without a window. Must be called inside a
    /// Tokio runtime.
    ///
    /// We start it suspended and resume it only after adding it to the job object, so it
    /// can't spawn another process outside the job object first.
    // </llm-prose>
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        let job = create_job()?;
        command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            // <llm-prose>
            // Without this, a batch file that calls `git` would run a `git.exe` or
            // `git.bat` from its working directory, which can be someone else's
            // repository.
            // </llm-prose>
            .env("NoDefaultCurrentDirectoryInExePath", "1");
        let mut child = tokio::process::Command::from(command).spawn()?;
        let process = child.raw_handle().expect("nobody has waited for the command");
        let id = child.id().expect("nobody has waited for the command");
        // <llm-prose>
        // SAFETY: `job` is open, and `process` is open because `child` still owns it.
        // </llm-prose>
        let is_in_job =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } != 0;
        let started =
            if is_in_job { resume(id) } else { Err(io::Error::last_os_error()) };
        if let Err(error) = started {
            // <llm-prose>
            // If a later step of `resume` failed, the command may already have started
            // other processes, so we terminate the whole job object. `start_kill` handles
            // the case where the command never joined the job object.
            //
            // SAFETY: `job` is open.
            // </llm-prose>
            let _ = unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            let _ = child.start_kill();
            return Err(error);
        }
        Ok(Self { child: Box::new(child), id, job, was_ended: false, failure: None })
    }

    pub fn id(&self) -> CommandId {
        self.id
    }

    pub fn reap_if_exited(&mut self) -> Exit {
        if let Some(error) = self.failure.take() {
            return Exit::Unknown(error);
        }
        match self.child.try_wait() {
            Ok(None) => Exit::NotYet,
            Ok(Some(_)) if self.was_ended => Exit::Stopped,
            Ok(Some(status)) => Exit::ByItself(status),
            Err(error) => Exit::Unknown(error),
        }
    }

    // <llm-prose>
    /// Terminates the command and any processes it started. Always returns `None` because
    /// there is nothing else to try.
    ///
    /// If this fails, the command keeps running and we report that after `STOP_TIMEOUT`.
    // </llm-prose>
    pub fn signal(&mut self) -> Option<Instant> {
        self.was_ended = true;
        // <llm-prose>
        // SAFETY: `self.job` is open and contains only the command and the processes
        // below it.
        // </llm-prose>
        let _ = unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
        None
    }
}

// <llm-prose>
/// The job object doesn't terminate its processes when closed, so processes a command
/// leaves behind keep running, as on Unix.
// </llm-prose>
fn create_job() -> io::Result<OwnedHandle> {
    // <llm-prose>
    // SAFETY: Both pointer arguments are optional and mean default permissions and no
    // name.
    // </llm-prose>
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // <llm-prose>
    // SAFETY: `CreateJobObjectW` succeeded, so `job` is an open handle we exclusively own
    // and that `CloseHandle` can close.
    // </llm-prose>
    Ok(unsafe { OwnedHandle::from_raw_handle(job) })
}

// <llm-prose>
/// Resumes a process started suspended by scanning the system thread list, because `std`
/// doesn't expose the initial thread.
///
/// The caller must hold a handle to `process` so its ID can't be reused for another
/// process, and `std` holds a handle to the first thread so that thread's ID can't be
/// reused either.
///
/// A virus scanner can inject a thread that exits at any moment, so this fails only if it
/// couldn't resume any thread.
// </llm-prose>
fn resume(process: CommandId) -> io::Result<()> {
    // <llm-prose>
    // SAFETY: This call takes no pointers, and Windows ignores the process ID for
    // `TH32CS_SNAPTHREAD`.
    // </llm-prose>
    let threads = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if threads == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // <llm-prose>
    // SAFETY: `CreateToolhelp32Snapshot` succeeded, so `threads` is an open handle we
    // exclusively own and that `CloseHandle` can close.
    // </llm-prose>
    let threads = unsafe { OwnedHandle::from_raw_handle(threads) };
    let mut entry =
        THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut has_resumed = false;
    let mut failure = None;
    // <llm-prose>
    // SAFETY: `threads` is open, and `entry` is a valid local with `dwSize` set to its
    // size as required.
    // </llm-prose>
    let mut has_entry =
        unsafe { Thread32First(threads.as_raw_handle(), &raw mut entry) } != 0;
    while has_entry {
        if entry.th32OwnerProcessID == process {
            match resume_thread(entry.th32ThreadID) {
                Ok(was_suspended) => has_resumed |= was_suspended,
                Err(error) => failure = Some(error),
            }
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // <llm-prose>
        // SAFETY: Same as above.
        // </llm-prose>
        has_entry = unsafe { Thread32Next(threads.as_raw_handle(), &raw mut entry) } != 0;
    }
    if has_resumed {
        return Ok(());
    }
    Err(failure.unwrap_or_else(|| io::Error::other("its thread can't be found")))
}

fn resume_thread(id: u32) -> io::Result<bool> {
    // <llm-prose>
    // SAFETY: This call takes no pointers and fails if no thread has this ID.
    // </llm-prose>
    let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, id) };
    if thread.is_null() {
        return Err(io::Error::last_os_error());
    }
    // <llm-prose>
    // SAFETY: `OpenThread` succeeded, so `thread` is an open handle we exclusively own
    // and that `CloseHandle` can close.
    // </llm-prose>
    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
    // <llm-prose>
    // SAFETY: `thread` is open and was opened with `THREAD_SUSPEND_RESUME`.
    // </llm-prose>
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        u32::MAX => Err(io::Error::last_os_error()),
        count => Ok(count > 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn a_full_command_line_works() {
        let dir = tempfile::tempdir().expect("directory created");
        let script = dir.path().join("script.cmd");
        fs::write(&script, "@exit /b 0\r\n").expect("file written");
        for program in [script.as_os_str(), OsStr::new("hostname")] {
            for name in ["a", "%", "a b", "a&%PATH%", &"long".repeat(50)] {
                let mut room = ArgsRoom::new(program, &[]);
                let mut command = Command::new(program);
                let mut count = 0;
                while room.take(name.as_bytes()) {
                    command.arg(name);
                    count += 1;
                }
                assert!(count > 10, "{program:?} takes only {count} times {name:?}");
                let run = async {
                    let mut running = RunningCommand::spawn(command)?;
                    ChildExits::new().next(Some(&mut running)).await;
                    match running.reap_if_exited() {
                        Exit::ByItself(status) => Ok(status),
                        Exit::NotYet | Exit::Stopped => unreachable!("it has exited"),
                        Exit::Unknown(error) => Err(error),
                    }
                };
                let status = run.await.expect("the command starts");
                // <llm-prose>
                // `hostname` rejects these arguments even when the process starts fine.
                // </llm-prose>
                if program == script {
                    assert!(status.success(), "{count} times {name:?}: {status}");
                }
            }
        }
    }
}
