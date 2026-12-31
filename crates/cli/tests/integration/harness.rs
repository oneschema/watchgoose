// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
#[cfg(windows)]
use std::fs;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    mem,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub const BINARY: &str = env!("CARGO_BIN_EXE_watchy");

pub const RECEIVE_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Daemon {
    pub dir: TempDir,
    pub child: Child,
    is_killed: bool,
}

impl Daemon {
    pub fn start() -> Self {
        Self::start_in(TempDir::new().expect("directory created"))
    }

    pub fn start_in(dir: TempDir) -> Self {
        let command = command(dir.path());
        Self::start_with(dir, command)
    }

    pub fn start_with(dir: TempDir, command: Command) -> Self {
        Self::spawn(dir, command)
    }

    fn spawn(dir: TempDir, mut command: Command) -> Self {
        let child = command.arg("--foreground").spawn().expect("daemon started");
        let mut daemon = Self { dir, child, is_killed: false };
        let deadline = Instant::now() + RECEIVE_TIMEOUT;
        while open(&socket(daemon.dir.path())).is_err() {
            let status = daemon.child.try_wait().expect("the daemon is a child");
            assert_eq!(status, None, "the daemon keeps running");
            assert!(Instant::now() < deadline, "the daemon starts listening");
            thread::sleep(Duration::from_millis(1));
        }
        // <llm-prose>
        // The daemon listens before it handles signals, so we wait until it answers.
        // </llm-prose>
        daemon.connect().send(&json!(["version"]));
        daemon
    }

    pub fn connect(&self) -> Client {
        Client::connect(&socket(self.dir.path()))
    }

    fn end(&mut self) -> ExitStatus {
        if let Some(status) = self.child.try_wait().expect("the daemon is a child") {
            return status;
        }
        self.ask_to_stop();
        let deadline = Instant::now() + EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("the daemon is a child") {
                return status;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let _ = self.child.kill();
        self.child.wait().expect("daemon exited")
    }

    #[cfg(unix)]
    fn ask_to_stop(&self) {
        let _ = kill_process(Pid::from_child(&self.child), Signal::TERM);
    }

    #[cfg(windows)]
    fn ask_to_stop(&self) {
        if let Ok(mut stream) = open(&socket(self.dir.path())) {
            let _ = stream.write_all(b"[\"shutdown-server\"]\n");
        }
    }

    pub fn stop(mut self) -> TempDir {
        let status = self.end();
        assert!(status.success(), "{status}");
        self.take_dir()
    }

    fn take_dir(&mut self) -> TempDir {
        let empty = TempDir::new().expect("directory created");
        mem::replace(&mut self.dir, empty)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let status = self.end();
        if !self.is_killed && !thread::panicking() {
            assert!(status.success(), "the daemon exits cleanly: {status}");
        }
    }
}

pub struct ToolDir(pub TempDir);

impl ToolDir {
    pub fn new() -> Self {
        let dir = TempDir::new().expect("directory created");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for ToolDir {
    fn drop(&mut self) {
        let _ = command(self.path()).args(["shutdown-server"]).output();
    }
}

#[cfg(unix)]
pub fn state_dir(dir: &Path) -> PathBuf {
    dir.join("tester-state")
}

#[cfg(windows)]
pub fn state_dir(dir: &Path) -> PathBuf {
    dir.join("state")
}

#[cfg(unix)]
pub fn socket(dir: &Path) -> PathBuf {
    state_dir(dir).join("sock")
}

#[cfg(windows)]
pub fn socket(dir: &Path) -> PathBuf {
    let state_dir = state_dir(dir);
    let name = state_dir.to_str().expect("it is UTF-8");
    let name = name.replace('_', "__").replace('-', "_-").replace(['\\', '/', ':'], "-");
    PathBuf::from(format!(r"\\.\pipe\watchy-{name}"))
}

pub fn command(dir: &Path) -> Command {
    let mut command = Command::new(BINARY);
    command.arg("watchman");
    use_directory(&mut command, dir);
    command
}

pub fn run_with(mut wrapper: Command, command: &Command) -> Command {
    wrapper.arg(command.get_program()).args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => wrapper.env(name, value),
            None => wrapper.env_remove(name),
        };
    }
    wrapper
}

#[cfg(unix)]
pub fn use_directory(command: &mut Command, dir: &Path) {
    command
        .arg(format!("--test-state-dir={}", dir.display()))
        .env("USER", "tester")
        .env("HOME", dir);
}

#[cfg(windows)]
pub fn use_directory(command: &mut Command, dir: &Path) {
    command.arg(format!("--test-state-dir={}", state_dir(dir).display()));
}

pub fn output(command: &mut Command) -> Output {
    let output = command.output().expect("command ran");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}: {stderr}", output.status);
    output
}

#[cfg(unix)]
pub type Stream = UnixStream;
#[cfg(windows)]
pub type Stream = fs::File;

#[cfg(unix)]
fn open(socket: &Path) -> io::Result<Stream> {
    let stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(RECEIVE_TIMEOUT))?;
    Ok(stream)
}

// <llm-prose>
/// Because the daemon creates pipe instances one after another while starting, the pipe
/// can briefly be busy. Unlike on Unix, reads have no timeout.
// </llm-prose>
#[cfg(windows)]
fn open(pipe: &Path) -> io::Result<Stream> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + RECEIVE_TIMEOUT;
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(pipe) {
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    && Instant::now() < deadline =>
            {
                thread::yield_now();
            }
            opened => return opened,
        }
    }
}

pub struct Client {
    pub stream: BufReader<Stream>,
}

impl Client {
    pub fn connect(socket: &Path) -> Self {
        Self { stream: BufReader::new(open(socket).expect("daemon is listening")) }
    }

    pub fn send(&mut self, request: &Value) -> Value {
        let mut line = request.to_string();
        line.push('\n');
        self.stream.get_mut().write_all(line.as_bytes()).expect("request sent");
        self.receive()
    }

    // <llm-prose>
    /// Expects `line` to end with a newline. Unlike `send`, this handles answers nested
    /// 128 levels or deeper, which `serde_json` rejects.
    // </llm-prose>
    pub fn exchange_text(&mut self, line: &str) -> String {
        self.stream.get_mut().write_all(line.as_bytes()).expect("request sent");
        let mut answer = String::new();
        self.stream.read_line(&mut answer).expect("message received");
        answer
    }

    pub fn receive(&mut self) -> Value {
        let mut line = String::new();
        self.stream.read_line(&mut line).expect("message received");
        serde_json::from_str(&line).expect("message is JSON")
    }
}
