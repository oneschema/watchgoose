// SPDX-License-Identifier: MPL-2.0

use crate::{error::CommandError, system::Exit};
use nix::sys::signal::Signal as SignalName;
use rustix::{
    io::retry_on_intr,
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    io, iter,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Child, Command, ExitStatus},
    time::Duration,
};
use tokio::{
    signal::unix::{Signal as SignalStream, SignalKind, signal},
    time::Instant,
};
use watchgoose_types::root_status::{self, RunOutcome};

// <llm-prose>
/// On Unix, file names are safe as arguments to any command, even `sh -c`.
// </llm-prose>
pub fn check_command(
    _program: &OsStr,
    _args: &[OsString],
    _append_files: bool,
) -> Result<(), CommandError> {
    Ok(())
}

// <llm-prose>
/// Unix already looks up relative paths in the command's working directory.
// </llm-prose>
pub fn program_in(program: &OsStr, _working_dir: &Path) -> OsString {
    program.to_owned()
}

// <llm-prose>
/// `ArgsRoom` omits the environment variables that a trigger adds. `LIMIT` leaves room
/// for them.
// </llm-prose>
pub struct ArgsRoom {
    used: usize,
}

impl ArgsRoom {
    // <llm-prose>
    /// A command over the operating system's limit won't start at all. This stays below
    /// the usual limits on Linux, macOS, and illumos.
    // </llm-prose>
    const LIMIT: usize = 200 * 1024;

    pub fn new(program: &OsStr, args: &[OsString]) -> Self {
        let words = iter::once(program).chain(args.iter().map(OsString::as_os_str));
        let words: usize = words.map(|word| Self::cost(word.len())).sum();
        let env = env::vars_os().map(|(k, v)| Self::cost(k.len() + 1 + v.len()));
        Self { used: words + env.sum::<usize>() }
    }

    pub fn take(&mut self, arg: &[u8]) -> bool {
        self.used += Self::cost(arg.len());
        self.used <= Self::LIMIT
    }

    // <llm-prose>
    /// The operating system's limit also counts each string's NUL terminator and its
    /// pointer.
    // </llm-prose>
    fn cost(len: usize) -> usize {
        len + 1 + size_of::<usize>()
    }
}

pub type CommandId = Pid;

const KILL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct ChildExits(SignalStream);

impl ChildExits {
    // <llm-prose>
    /// This sees exits only after it is created. Installing the handler also replaces an
    /// inherited `SIG_IGN`, which would make the system reap commands itself.
    // </llm-prose>
    pub fn new() -> Self {
        Self(signal(SignalKind::child()).expect("SIGCHLD can be handled"))
    }

    // <llm-prose>
    /// Waits until a child exits, not necessarily `_running`. Several exits can coalesce
    /// into one notification.
    // </llm-prose>
    pub async fn next(&mut self, _running: Option<&mut RunningCommand>) {
        self.0.recv().await;
    }
}

pub fn outcome_of(status: ExitStatus) -> RunOutcome {
    match (status.code(), status.signal()) {
        (Some(code), _) => RunOutcome::Exited(code),
        (None, Some(number)) => {
            let known = SignalName::try_from(number).ok();
            let name = known.map(|signal| signal.as_str().to_owned());
            RunOutcome::Signalled(root_status::Signal { number, name })
        }
        (None, None) => unreachable!("the command has ended"),
    }
}

pub struct RunningCommand {
    child: Child,
    stage: Stage,
}

impl RunningCommand {
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        let child = command.process_group(0).spawn()?;
        Ok(Self { child, stage: Stage::Undisturbed })
    }

    // <llm-prose>
    /// This PID is also the process group ID. Because the system can't reuse it until the
    /// command is reaped, our signals can't hit unrelated processes before then.
    // </llm-prose>
    pub fn id(&self) -> CommandId {
        Pid::from_child(&self.child)
    }

    // <llm-prose>
    /// Unless this returns `Exit::NotYet`, the PID may belong to another process, so the
    /// caller must drop this `RunningCommand`.
    // </llm-prose>
    pub fn reap_if_exited(&mut self) -> Exit {
        // <llm-prose>
        // `NOWAIT` keeps `waitid` from reaping the command, so its process group ID stays
        // ours for `kill_process_group` below.
        // </llm-prose>
        let options =
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        match retry_on_intr(|| waitid(WaitId::Pid(self.id()), options)) {
            Ok(None) => return Exit::NotYet,
            Ok(Some(_)) => {}
            Err(error) => return Exit::Unknown(error.into()),
        }
        let was_signalled = match self.stage {
            Stage::Undisturbed => false,
            Stage::Terminated { .. } | Stage::Killed => true,
        };
        if was_signalled {
            // <llm-prose>
            // Processes the command started may have ignored `SIGTERM`, so we kill them
            // before reaping. Nothing may be left to kill.
            // </llm-prose>
            let _ = kill_process_group(self.id(), Signal::KILL);
        }
        match self.child.wait() {
            Ok(_) if was_signalled => Exit::Stopped,
            Ok(status) => Exit::ByItself(status),
            Err(error) => Exit::Unknown(error),
        }
    }

    // <llm-prose>
    /// Returns when to call this again, or `None` once no signals remain.
    ///
    /// We ignore errors from sending signals. If the command keeps running, we report it
    /// after `STOP_TIMEOUT`.
    // </llm-prose>
    pub fn signal(&mut self) -> Option<Instant> {
        match self.stage {
            Stage::Undisturbed => {
                let _ = kill_process_group(self.id(), Signal::TERM);
                let kill_at = Instant::now() + KILL_TIMEOUT;
                self.stage = Stage::Terminated { kill_at };
                Some(kill_at)
            }
            Stage::Terminated { kill_at } if Instant::now() < kill_at => Some(kill_at),
            Stage::Terminated { .. } => {
                let _ = kill_process_group(self.id(), Signal::KILL);
                self.stage = Stage::Killed;
                None
            }
            Stage::Killed => None,
        }
    }
}

enum Stage {
    Undisturbed,
    Terminated { kill_at: Instant },
    Killed,
}
