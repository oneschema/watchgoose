// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
pub mod mounts;
#[cfg(target_os = "linux")]
pub mod relay;
#[cfg(target_os = "linux")]
pub mod terminal;

#[cfg(unix)]
use rustix::{
    fs::{CWD, FileType, Mode, mknodat},
    process::{Pid, Signal, kill_process},
};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_bser::bytestring::ByteString;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, BufRead, BufReader, Write},
    mem,
    ops::Deref,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    os::unix::{fs::PermissionsExt, net::UnixStream},
    sync::mpsc,
};
use tempfile::TempDir;
use tokio::{task::yield_now, time::timeout};
use watchy::{Clock, EndReason, Error, Wait, WaitOutcome, WatchedRoot, Watchy};

pub const BINARY: &str = env!("CARGO_BIN_EXE_watchy");

pub const RECEIVE_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

pub fn wait_until<F: FnMut() -> bool>(limit: Duration, what: &str, mut is_done: F) {
    let deadline = Instant::now() + limit;
    while !is_done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::yield_now();
    }
}

pub struct Daemon {
    pub dir: TempDir,
    pub child: Child,
    is_killed: bool,
}

impl Daemon {
    pub fn start() -> Self {
        Self::start_in(TempDir::new().expect("directory created"))
    }

    // <llm-prose>
    /// Unlike `start`, this skips the config file so the daemon relies on events on every
    /// operating system.
    // </llm-prose>
    pub fn start_with_events() -> Self {
        let dir = TempDir::new().expect("directory created");
        let command = command(dir.path());
        Self::spawn(dir, command)
    }

    pub fn start_in(dir: TempDir) -> Self {
        let command = command(dir.path());
        Self::start_with(dir, command)
    }

    pub fn start_with(dir: TempDir, command: Command) -> Self {
        write_default_config(dir.path());
        Self::spawn(dir, command)
    }

    // <llm-prose>
    /// We omit `--spawned` so the daemon stays in the test's process group. Nextest
    /// signals that group if a test runs too long, and a daemon outside it would be left
    /// running.
    // </llm-prose>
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

    // <llm-prose>
    /// Nothing would stop a replacement daemon if this one crashed, so we pass
    /// `--no-spawn`.
    // </llm-prose>
    pub fn tool(&self) -> Command {
        let mut command = command(self.dir.path());
        command.args(["--no-spawn", "--no-local"]);
        command
    }

    fn end(&mut self) -> ExitStatus {
        if let Some(status) = self.child.try_wait().expect("the daemon is a child") {
            return status;
        }
        // <llm-prose>
        // A killed daemon can't stop its trigger commands, so they could outlive the test
        // if we don't ask it to stop first.
        // </llm-prose>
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

    pub fn kill(mut self) -> TempDir {
        self.is_killed = true;
        self.child.kill().expect("daemon killed");
        self.child.wait().expect("daemon exited");
        self.take_dir()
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

pub async fn connected(daemon: &Daemon) -> Watchy {
    Watchy::connect_to(socket(daemon.dir.path())).await.expect("connected")
}

pub fn deleted(root: &Path) -> Error {
    let reason = EndReason::ByDaemon { reason: "watch-del".to_owned() };
    Error::WatchEnded { root: root.to_owned(), reason }
}

// <llm-prose>
/// Returns the daemon's connection count, including `client`'s own connection.
// </llm-prose>
pub fn connections(client: &mut Client) -> usize {
    let status = client.send(&json!(["debug-status"]));
    status["clients"].as_array().expect("it is a list").len()
}

pub async fn wait_for_no_roots(watchy: &Watchy) {
    let all_ended = async {
        while watchy.roots().await != Ok(Vec::new()) {
            yield_now().await;
        }
    };
    timeout(RECEIVE_TIMEOUT, all_ended).await.expect("the leases end");
}

pub async fn wait_forever(root: WatchedRoot, after: Clock) -> Result<WaitOutcome, Error> {
    root.wait(Wait { after, settle: Duration::MAX, timeout: None }).await
}

pub struct ToolDir(pub TempDir);

impl ToolDir {
    pub fn new() -> Self {
        let dir = TempDir::new().expect("directory created");
        write_default_config(dir.path());
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for ToolDir {
    fn drop(&mut self) {
        let _ = command(self.path()).args(["--no-spawn", "shutdown-server"]).output();
    }
}

#[cfg(unix)]
pub fn state_dir(dir: &Path) -> PathBuf {
    dir.join("tester-state")
}

#[cfg(unix)]
pub fn create_state_dir(dir: &Path) -> PathBuf {
    let state_dir = state_dir(dir);
    fs::create_dir(&state_dir).expect("directory created");
    set_mode(&state_dir, 0o700);
    state_dir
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

pub fn watchy(dir: &Path) -> Command {
    let mut command = Command::new(BINARY);
    use_directory(&mut command, dir);
    command
}

#[cfg(unix)]
pub fn use_directory(command: &mut Command, dir: &Path) {
    command
        .arg(format!("--test-state-dir={}", dir.display()))
        .env("USER", "tester")
        .env("HOME", dir)
        .env("WATCHMAN_CONFIG_FILE", dir.join("no such file"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("WATCHMAN_NO_SPAWN");
}

// <llm-prose>
/// On Windows, no environment variable changes the config file's location, so without
/// `--config-file` a test would read your own config.
// </llm-prose>
#[cfg(windows)]
pub fn use_directory(command: &mut Command, dir: &Path) {
    command
        .arg(format!("--test-state-dir={}", state_dir(dir).display()))
        .arg(format!("--config-file={}", config_file(dir).display()))
        .env("WATCHMAN_CONFIG_FILE", dir.join("no such file"))
        .env_remove("WATCHMAN_NO_SPAWN");
}

pub fn config_file(dir: &Path) -> PathBuf {
    dir.join(".config/watchy/config.toml")
}

// <llm-prose>
/// Outside Linux, this sets `always-crawl = true` because events for earlier changes can
/// be late or missing there.
// </llm-prose>
pub fn write_config(dir: &Path, config: &str) {
    let file = config_file(dir);
    fs::create_dir_all(file.parent().expect("it has a parent"))
        .expect("directory created");
    let always_crawl = !cfg!(target_os = "linux");
    let config = format!("{config}\nalways-crawl = {always_crawl}\n");
    fs::write(file, config).expect("file written");
}

fn write_default_config(dir: &Path) {
    if !config_file(dir).exists() {
        write_config(dir, "");
    }
}

// <llm-prose>
/// Git sets `GIT_DIR` in hooks and `git rebase --exec`. Removing these variables keeps
/// tests run from there from touching that repository.
// </llm-prose>
fn remove_git_variables(command: &mut Command) {
    for (name, _) in env::vars_os() {
        // <llm-prose>
        // Windows environment variables are case-insensitive, so `git_dir` is `GIT_DIR`.
        // </llm-prose>
        let start = name.as_encoded_bytes().get(..4);
        if start.is_some_and(|start| start.eq_ignore_ascii_case(b"GIT_")) {
            command.env_remove(name);
        }
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    remove_git_variables(&mut command);
    command
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_CONFIG_NOSYSTEM", "1");
    let output = command.output().expect("git is installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?} works: {errors}");
    String::from_utf8(output.stdout).expect("it is UTF-8").trim_end().to_owned()
}

pub fn daemon_pid(dir: &Path) -> u64 {
    let answer = output(command(dir).arg("get-pid")).stdout;
    let answer: Value = serde_json::from_slice(&answer).expect("the answer is JSON");
    answer["pid"].as_u64().expect("the process ID is a number")
}

pub struct Outcome {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    pub fn new(Output { status, stdout, stderr }: Output) -> Self {
        let text = |bytes| String::from_utf8(bytes).expect("it is UTF-8");
        Self { code: status.code(), stdout: text(stdout), stderr: text(stderr) }
    }

    pub fn of(command: &mut Command) -> Self {
        Self::new(command.output().expect("command ran"))
    }

    pub fn of_success(command: &mut Command) -> String {
        let Self { code, stdout, stderr } = Self::of(command);
        assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
        stdout
    }

    pub fn of_failure(command: &mut Command, expected: i32) -> String {
        let Self { code, stdout, stderr } = Self::of(command);
        assert_eq!((code, stdout.as_str()), (Some(expected), ""), "{stderr}");
        stderr
    }
}

// <llm-prose>
/// Extracts the root paths from `watchy list --json`. While a new daemon is still
/// restoring a root, the other fields are null, so tests ignore them.
// </llm-prose>
pub fn paths_in(list: &Value) -> Vec<Value> {
    let roots = list["roots"].as_array().expect("`roots` is a list");
    roots.iter().map(|root| root["path"].clone()).collect()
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

    pub fn send_bser<S, D>(&mut self, request: &S) -> D
    where
        S: Serialize,
        D: DeserializeOwned,
    {
        let request =
            serde_bser::ser::serialize(Vec::new(), request).expect("request encoded");
        self.stream.get_mut().write_all(&request).expect("request sent");
        self.receive_bser()
    }

    pub fn receive_bser<D: DeserializeOwned>(&mut self) -> D {
        serde_bser::from_reader(&mut self.stream).expect("message is BSER")
    }

    pub fn receive(&mut self) -> Value {
        let mut line = String::new();
        self.stream.read_line(&mut line).expect("message received");
        serde_json::from_str(&line).expect("message is JSON")
    }

    // <llm-prose>
    /// Don't include `since` in `query`. With `since`, the daemon normally sends no list
    /// when nothing changed, leaving `receive` waiting for one.
    // </llm-prose>
    pub fn subscribe(&mut self, root: &Path, name: &str, query: &Value) -> Value {
        let answer = self.send(&json!(["subscribe", root, name, query]));
        assert_eq!(answer["subscribe"], json!(name), "{answer}");
        self.receive()
    }

    pub fn set_paused(&mut self, name: &str, is_paused: bool) {
        let mut answer =
            self.send(&json!(["debug-set-subscriptions-paused", {name: is_paused}]));
        while answer.get("subscription").is_some() {
            answer = self.receive();
        }
        assert_eq!(answer["paused"][name]["new"], json!(is_paused), "{answer}");
    }

    // <llm-prose>
    /// Earlier messages can arrive first because watchy can re-report a file last read
    /// within two seconds of a write.
    // </llm-prose>
    pub fn wait_for_file(&mut self, name: &str) {
        self.receive_until(|message| names(message).contains(&FileName::from(name)));
    }

    // <llm-prose>
    /// Reads the daemon's log until `command` runs for any client, so send
    /// `["log-level", "debug"]` first.
    // </llm-prose>
    pub fn wait_for_command(&mut self, command: &str) {
        wait_for_log(self, &format!("dispatch_command: {command}"));
    }

    pub fn receive_until<F>(&mut self, mut is_wanted: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = Instant::now() + RECEIVE_TIMEOUT;
        loop {
            let message = self.receive();
            if is_wanted(&message) {
                return message;
            }
            assert!(Instant::now() < deadline, "the message comes: {message}");
        }
    }

    pub fn query(&mut self, root: &Path, query: &Value) -> Value {
        let answer = self.send(&json!(["query", root, query]));
        assert_eq!(answer.get("error"), None, "{answer}");
        answer
    }
}

pub fn read_message<R: BufRead>(stream: &mut R) -> Option<Vec<u8>> {
    let mut message = Vec::new();
    match *stream.fill_buf().expect("the message can be read") {
        [] => return None,
        [0, ..] => {
            let mut read = |len: usize| {
                let start = message.len();
                message.resize(start + len, 0);
                stream.read_exact(&mut message[start..]).expect("the message is whole");
                message[start..].to_vec()
            };
            // <llm-prose>
            // The BSER header has the magic bytes, capabilities, and length type.
            // </llm-prose>
            let head = read(2 + 4 + 1);
            let size_of_len = 1 << (head[6] - 3);
            let mut len = [0; 8];
            len[..size_of_len].copy_from_slice(&read(size_of_len));
            read(u64::from_le_bytes(len) as usize);
        }
        [_, ..] => {
            stream.read_until(b'\n', &mut message).expect("the message can be read");
        }
    }
    Some(message)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct BserFiles {
    pub files: Vec<ByteString>,
    pub warning: Option<String>,
}

#[must_use = "dropping it deletes the directory"]
pub struct TempPath {
    pub path: PathBuf,
    pub dir: TempDir,
}

impl Deref for TempPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Serialize for TempPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.path.serialize(serializer)
    }
}

pub fn temp_root() -> TempPath {
    let dir = TempDir::new().expect("directory created");
    // <llm-prose>
    // The daemon resolves symlinks in root paths, while `watch` expects the exact path it
    // sent. On macOS, temporary directories live under a symlink.
    // </llm-prose>
    let path = dir.path().canonicalize().expect("directory exists");
    TempPath { path: as_shown(&path), dir }
}

pub fn as_shown(path: &Path) -> PathBuf {
    if cfg!(windows) {
        let path = path.to_str().expect("it is UTF-8");
        path.trim_start_matches(r"\\?\").replace('\\', "/").into()
    } else {
        path.to_owned()
    }
}

pub fn watch(client: &mut Client, root: &Path) {
    let answer = client.send(&json!(["watch", root]));
    assert_eq!(answer["watch"], json!(as_shown(root)), "{answer}");
}

pub fn start_watching() -> (Daemon, Client, TempPath) {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    (daemon, client, root)
}

pub fn start_watching_files<P: AsRef<Path>>(names: &[P]) -> (Daemon, Client, TempPath) {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    for name in names {
        let path = root.join(name);
        let dir = path.parent().expect("the root is above it");
        fs::create_dir_all(dir).expect("directory created");
        fs::write(path, "").expect("file written");
    }
    watch(&mut client, &root);
    (daemon, client, root)
}

pub fn watched_root(client: &mut Client) -> TempPath {
    let root = temp_root();
    watch(client, &root);
    root
}

pub fn configured_root(client: &mut Client, config: &Value) -> TempPath {
    let root = temp_root();
    fs::write(root.join(".watchmanconfig"), config.to_string()).expect("file written");
    watch(client, &root);
    root
}

pub fn is_fresh(answer: &Value) -> bool {
    answer["is_fresh_instance"].as_bool().expect("is_fresh_instance is a boolean")
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode set");
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileName(pub String);

impl From<&str> for FileName {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

pub fn names(answer: &Value) -> BTreeSet<FileName> {
    let files = answer["files"].as_array().expect("files is a list");
    let names = files.iter().map(|name| name.as_str().expect("name is a string"));
    names.map(FileName::from).collect()
}

pub fn set(names: &[&str]) -> BTreeSet<FileName> {
    names.iter().map(|name| FileName::from(*name)).collect()
}

pub fn existence(files: &[(&str, bool)]) -> BTreeMap<FileName, bool> {
    files.iter().map(|(name, exists)| (FileName::from(*name), *exists)).collect()
}

pub fn reported_existence(answer: &Value) -> BTreeMap<FileName, bool> {
    let files = answer["files"].as_array().expect("files is a list");
    let existence = files.iter().map(|file| {
        let name = file["name"].as_str().expect("name is a string");
        let exists = file["exists"].as_bool().expect("exists is a boolean");
        (FileName::from(name), exists)
    });
    existence.collect()
}

pub fn sha1_of(contents: &[u8]) -> String {
    Sha1::digest(contents).iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn set_trigger(client: &mut Client, root: &Path, trigger: &Value, disposition: &str) {
    let answer = client.send(&json!(["trigger", root, trigger]));
    assert_eq!(answer["disposition"], json!(disposition), "{answer}");
}

#[cfg(unix)]
pub fn shell_trigger(script: &str, pipe: &Path) -> Value {
    json!({"name": "t", "command": ["sh", "-c", script, pipe]})
}

// <llm-prose>
/// Makes opening `root` block like a dead network file system (see `wait_while_stuck` in
/// the daemon).
// </llm-prose>
#[cfg(target_os = "linux")]
pub fn make_stuck(root: &Path) {
    let mode = Mode::RUSR | Mode::WUSR;
    mknodat(CWD, root.join(".watchy-test-stuck"), FileType::Fifo, mode, 0)
        .expect("FIFO created");
}

// <llm-prose>
/// On illumos, `sh` is ksh93, which doesn't pass a file descriptor opened with `exec 3>`
/// to other programs, though a subshell in parentheses inherits it. When a test reads
/// this pipe to EOF to wait for a program a script starts, that program must open the
/// pipe itself.
// </llm-prose>
#[cfg(unix)]
pub fn named_pipe() -> TempPath {
    let dir = TempDir::new().expect("directory created");
    let path = dir.path().join("pipe");
    mknodat(CWD, &path, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)
        .expect("pipe created");
    TempPath { path, dir }
}

// <llm-prose>
/// `wait_for` skips non-matching outputs because a change doesn't guarantee one complete
/// run:
///
/// - On macOS and illumos, watchy can report a write twice.
/// - The daemon kills an active run when the next one is due.
// </llm-prose>
#[cfg(unix)]
pub struct CommandRuns {
    pub pipe: TempPath,
    outputs: mpsc::Receiver<String>,
}

#[cfg(unix)]
impl CommandRuns {
    pub fn new() -> Self {
        let pipe = named_pipe();
        let (sender, outputs) = mpsc::channel();
        let path = pipe.to_path_buf();
        thread::spawn(move || {
            // <llm-prose>
            // Each script must open the pipe only once so one read captures its full
            // output.
            //
            // Nothing stops a second run from opening the pipe before we see the first
            // close it, so we rely on runs staying far enough apart.
            // </llm-prose>
            while let Ok(output) = fs::read_to_string(&path) {
                if sender.send(output).is_err() {
                    return;
                }
            }
        });
        Self { pipe, outputs }
    }

    pub fn wait_for<F>(&self, is_expected: F) -> String
    where
        F: Fn(&str) -> bool,
    {
        let mut others = Vec::new();
        let deadline = Instant::now() + RECEIVE_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.outputs.recv_timeout(left) {
                Ok(output) if is_expected(&output) => return output,
                Ok(output) => others.push(output),
                Err(error) => panic!("the expected output arrives ({error}): {others:?}"),
            }
        }
    }
}

pub fn wait_for_log(log: &mut Client, expected: &str) -> String {
    let line = |message: &Value| message["log"].as_str().map(str::to_owned);
    let is_expected =
        |message: &Value| line(message).is_some_and(|it| it.contains(expected));
    line(&log.receive_until(is_expected)).expect("it is a log line")
}
