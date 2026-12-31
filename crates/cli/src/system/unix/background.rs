// SPDX-License-Identifier: MPL-2.0

use super::files::open_without_waiting;
use crate::paths::LogTarget;
use nix::unistd::{alarm, close};
use rustix::{
    fs::{Mode, OFlags, open},
    io::Errno,
    process::{Resource, Rlimit, getrlimit, nice, setrlimit, setsid},
    stdio::{dup2_stderr, dup2_stdin, dup2_stdout},
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::OpenOptionsExt, process::ExitStatusExt},
    },
    process::{Child, Command, ExitStatus},
    time::Duration,
};
use watchy_sys::max_files_per_process;

// <llm-prose>
/// On Unix, the daemon closes inherited file descriptors itself in
/// `give_up_inherited_files`.
// </llm-prose>
pub fn stop_sharing_handles() -> io::Result<()> {
    Ok(())
}

pub fn spawn_in_background(command: &mut Command) -> io::Result<Child> {
    command.spawn()
}

// <llm-prose>
/// Closes open file descriptors above stderr so a lock on an inherited file, such as from
/// a build system, doesn't stay held while the daemon runs.
///
/// Call this before opening any files, because it closes them too.
// </llm-prose>
pub fn give_up_inherited_files() -> io::Result<()> {
    let inherited: Vec<i32> = fs::read_dir("/dev/fd")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in inherited {
        // <llm-prose>
        // `inherited` includes `read_dir`'s own descriptor, which is already closed, so
        // we ignore `close` errors.
        // </llm-prose>
        let _ = close(fd);
    }
    Ok(())
}

pub fn leave_terminal() {
    // <llm-prose>
    // `setsid` fails only for a process group leader, which a daemon started by the tool
    // isn't.
    // </llm-prose>
    let _ = setsid();
}

pub fn raise_file_limit() -> io::Result<()> {
    let Rlimit { current, maximum } = getrlimit(Resource::Nofile);
    let raise_to = |current| setrlimit(Resource::Nofile, Rlimit { current, maximum });
    let raised = raise_to(maximum).or_else(|error| {
        // <llm-prose>
        // macOS can reject raising to `maximum` when it is unlimited or above the
        // kernel's per-process cap, so we fall back to that cap.
        // </llm-prose>
        let highest = max_files_per_process().and_then(|most| u64::try_from(most).ok());
        match (current, highest) {
            (Some(current), Some(highest)) if current < highest => {
                raise_to(Some(highest))
            }
            (Some(_) | None, Some(_) | None) => Err(error),
        }
    });
    raised.map_err(io::Error::from)
}

pub fn priority_problem() -> Option<String> {
    let nice = nice(0).ok().filter(|nice| *nice > 0)?;
    Some(format!(
        "the daemon runs at a low priority (its `nice` value is {nice}), so it can fall behind \
         when many files change. It gets the priority of the program that starts it"
    ))
}

pub fn open_log(log: &LogTarget) -> Result<Option<File>, String> {
    let path = match log {
        LogTarget::Stderr => return Ok(None),
        LogTarget::File(path) => path,
    };
    let mut options = OpenOptions::new();
    options.append(true).create(true).mode(0o600);
    let opened = open_without_waiting(&options, path);
    opened.map(Some).map_err(|error| {
        let reason = if error.raw_os_error() == Some(Errno::NXIO.raw_os_error()) {
            "nobody reads this named pipe".to_owned()
        } else {
            error.to_string()
        };
        format!("can't open the log file {}: {reason}", path.display())
    })
}

pub fn open_null() -> Result<OwnedFd, String> {
    open("/dev/null", OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())
        .map_err(|error| format!("can't open /dev/null: {error}"))
}

pub fn redirect_output(
    null: OwnedFd,
    log: Option<File>,
    is_spawned: bool,
) -> Result<(), String> {
    let failed =
        |error: Errno| format!("can't redirect stdin, stdout and stderr: {error}");
    dup2_stdin(&null).map_err(failed)?;
    let output = match &log {
        Some(log) => log.as_fd(),
        // <llm-prose>
        // If a trigger's command inherited the tool's pipes, it would get `SIGPIPE` when
        // writing after the tool exits.
        // </llm-prose>
        None if is_spawned => null.as_fd(),
        None => return dup2_stdout(io::stderr()).map_err(failed),
    };
    dup2_stdout(output).map_err(failed)?;
    dup2_stderr(output).map_err(failed)
}

// <llm-prose>
/// Kills this process with `SIGALRM` after `timeout` without spawning a thread.
///
/// Subsecond fractions are truncated, so a `timeout` under one second sets no alarm.
// </llm-prose>
pub fn exit_after(timeout: Duration) {
    alarm::set(u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX));
}

pub fn signal_of(status: ExitStatus) -> Option<i32> {
    status.signal()
}
