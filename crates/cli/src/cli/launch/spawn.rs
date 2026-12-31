// SPDX-License-Identifier: MPL-2.0

use super::{FIRST_RETRY, Location, SPAWN_TIMEOUT};
use crate::{
    cli::daemon::DaemonOptions,
    paths::{LogTarget, Paths},
    system::spawn_in_background,
};
use std::{
    env,
    ffi::OsString,
    io::{self, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const KILL_TIMEOUT: Duration = Duration::from_secs(1);
pub const READY: &[u8] = b"ready\n";
pub const LOCKED: &[u8] = b"locked\n";

const SPAWNED: [&str; 2] = ["--foreground", "--spawned"];

pub fn daemon_args(
    location: &Location,
    paths: &Paths,
    options: &DaemonOptions,
    config_file: Option<&Path>,
) -> Vec<OsString> {
    // <llm-prose>
    // `paths` already includes the file options, and tests that set
    // `test_own_files_period` start the daemon themselves.
    // </llm-prose>
    let DaemonOptions {
        logfile: _,
        log_level,
        pidfile: _,
        statefile: _,
        no_save_state,
        test_own_files_period: _,
    } = options;
    let option = |name: &str, path: &Path| {
        let mut option = OsString::from(format!("--{name}="));
        option.push(path);
        option
    };
    let Paths { socket, state_file, log, pid_file, .. } = paths;
    let mut daemon_args = vec![
        option("unix-listener-path", socket),
        option("logfile", log.as_path()),
        option("statefile", state_file),
        OsString::from(format!("--log-level={}", log_level.number())),
    ];
    if let Some(dir) = &location.test_state_dir {
        daemon_args.push(option("test-state-dir", dir));
    }
    if let Some(pid_file) = pid_file {
        daemon_args.push(option("pidfile", pid_file));
    }
    if *no_save_state {
        daemon_args.push("--no-save-state".into());
    }
    if let Some(config_file) = config_file {
        daemon_args.push(option("config-file", config_file));
    }
    daemon_args
}

pub fn spawn_args(
    location: &Location,
    paths: &Paths,
    options: &DaemonOptions,
    config_file: Option<&Path>,
) -> Vec<OsString> {
    let mut args = SPAWNED.map(OsString::from).to_vec();
    args.extend(daemon_args(location, paths, options, config_file));
    args
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spawned {
    // <llm-prose>
    /// With `start-daemon-with`, this means only that the program succeeded, so a daemon
    /// may not be listening yet.
    // </llm-prose>
    Started,
    Locked(String),
    Failed(String),
}

pub fn spawn_daemon(
    daemon_args: &[OsString],
    log: &LogTarget,
    deadline: Instant,
) -> Spawned {
    let program = match env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            let message = format!("can't find the path of this program: {error}");
            return Spawned::Failed(message);
        }
    };
    let mut command = Command::new(program);
    command
        .args(SPAWNED)
        .args(daemon_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn_in_background(&mut command);
    match child {
        Ok(child) => wait_for_start(child, log, deadline),
        Err(error) => Spawned::Failed(format!("can't start the daemon: {error}")),
    }
}

fn wait_for_start(mut child: Child, log: &LogTarget, deadline: Instant) -> Spawned {
    let stdout = child.stdout.take().expect("stdout is a pipe");
    let stderr = child.stderr.take().expect("stderr is a pipe");
    // <llm-prose>
    // Reading both pipes on background threads prevents a daemon writing a lot to stderr
    // from blocking, and lets us time out at `deadline`.
    // </llm-prose>
    let outputs = read_in_background(stdout)
        .and_then(|status| Ok((status, read_in_background(stderr)?)));
    let (status, message) = match outputs {
        Ok(outputs) => outputs,
        Err(error) => {
            kill(&mut child);
            return Spawned::Failed(format!(
                "can't wait for the daemon to start: {error}"
            ));
        }
    };
    let left = || deadline.saturating_duration_since(Instant::now());
    // <llm-prose>
    // This returns without waiting for the daemon to exit, because redirecting stdout
    // after `READY` closes the pipe.
    // </llm-prose>
    let status = status.recv_timeout(left());
    if status.as_deref() == Ok(READY) {
        return Spawned::Started;
    }
    let ended = status.and_then(|status| Ok((status, message.recv_timeout(left())?)));
    let Ok((status, message)) = ended else {
        kill(&mut child);
        let message = message.recv_timeout(KILL_TIMEOUT).unwrap_or_default();
        let message = String::from_utf8_lossy(&message);
        return Spawned::Failed(
            format!("{}\n{message}", hangs(log)).trim_end().to_owned(),
        );
    };
    let _ = child.wait();
    let message = String::from_utf8_lossy(&message).into_owned();
    if status == LOCKED { Spawned::Locked(message) } else { Spawned::Failed(message) }
}

fn read_in_background<R>(mut output: R) -> io::Result<mpsc::Receiver<Vec<u8>>>
where
    R: Read + Send + 'static,
{
    let (sender, contents) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut contents = Vec::new();
        let _ = output.read_to_end(&mut contents);
        let _ = sender.send(contents);
    })?;
    Ok(contents)
}

fn hangs(log: &LogTarget) -> String {
    let log = match log {
        LogTarget::File(log) => format!(" Its log is {}.", log.display()),
        LogTarget::Stderr => String::new(),
    };
    format!(
        "The daemon wasn't ready after {} seconds, so it was ended. Something that it needs to \
         start probably hangs, such as a network drive with its log, its state file or your home \
         directory.{log} Check that you can read and write there, and try again",
        SPAWN_TIMEOUT.as_secs()
    )
}

// <llm-prose>
/// A stuck process may not exit even after `SIGKILL`.
// </llm-prose>
pub fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = wait_until(child, Instant::now() + KILL_TIMEOUT);
}

pub fn wait_until(
    child: &mut Child,
    deadline: Instant,
) -> io::Result<Option<ExitStatus>> {
    loop {
        let status = child.try_wait()?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        thread::sleep(FIRST_RETRY);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const PATIENCE: Duration = Duration::from_secs(60);

    fn wait_for_script(script: &str, timeout: Duration) -> Spawned {
        let mut command = Command::new("sh");
        command.args(["-c", script]).stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().expect("sh starts");
        let log = LogTarget::File("/its/log".into());
        wait_for_start(child, &log, Instant::now() + timeout)
    }

    #[test]
    fn a_daemon_can_write_a_lot_before_its_status() {
        let script = "head -c 16000000 /dev/zero >&2; printf later";
        match wait_for_script(script, PATIENCE) {
            Spawned::Failed(message) => assert_eq!(message.len(), 16_000_000),
            Spawned::Started | Spawned::Locked(_) => panic!("the status is another one"),
        }
    }

    #[test]
    fn a_daemon_that_hangs_before_it_is_ready_is_ended() {
        let expected = Spawned::Failed(format!(
            "{}\nlast words",
            hangs(&LogTarget::File("/its/log".into()))
        ));
        for script in [
            "echo last words >&2; exec sleep 1000",
            "echo last words >&2; exec sleep 1000 >&-",
        ] {
            let started = Instant::now();
            assert_eq!(wait_for_script(script, Duration::from_millis(500)), expected);
            assert!(started.elapsed() < PATIENCE, "it doesn't wait for the script");
        }
    }
}
