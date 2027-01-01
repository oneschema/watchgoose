// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Except on Linux, watchgoose can report an earlier change again at any moment, causing
//! the daemon to restart the trigger's command. Because of that, each trigger matches
//! only one file, and each test accepts any run.
// </llm-prose>

use crate::harness::*;
use nix::{
    sys::signal::{SigSet, Signal, kill},
    unistd::Pid as NixPid,
};
use rustix::{
    fs::{Mode, OFlags, fcntl_setfl, open},
    io::Errno,
    process::{Pid, getpgid, getppid, setpgid, test_kill_process},
};
use serde_json::json;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process, thread,
    time::{Duration, Instant},
};

fn output_after_ready(pipe: &Path) -> BufReader<File> {
    // <llm-prose>
    // A run can be stopped after opening the pipe but before writing. We keep a write end
    // open so `read_line` waits for the next run instead of hitting EOF.
    // </llm-prose>
    let output = open(pipe, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty());
    let output = output.expect("the pipe can be opened");
    let writer = OpenOptions::new().write(true).open(pipe).expect("there is a reader");
    fcntl_setfl(&output, OFlags::empty()).expect("reads can block again");
    let mut output = BufReader::new(File::from(output));
    let mut line = String::new();
    output.read_line(&mut line).expect("the command ran");
    drop(writer);
    assert_eq!(line, "ready\n");
    output
}

fn is_only(output: &str, line: &str) -> bool {
    if cfg!(target_os = "linux") {
        return output == format!("{line}\n");
    }
    !output.is_empty() && output.lines().all(|other| other == line)
}

// <llm-prose>
/// On macOS, watchgoose hears about a new name immediately, while the event for a write
/// can be a minute late.
// </llm-prose>
fn replace_file(root: &Path) {
    let outside = temp_root();
    let new = outside.join("new");
    fs::write(&new, "").expect("file written");
    fs::rename(new, root.join("file")).expect("file renamed");
}

fn assert_nothing_survived(mut output: BufReader<File>) {
    let mut rest = String::new();
    output.read_to_string(&mut rest).expect("the pipe can be read");
    let is_repeated =
        !cfg!(target_os = "linux") && rest.lines().all(|line| line == "ready");
    assert!(rest.is_empty() || is_repeated, "{rest}");
}

fn assert_old_command_is_gone(runs: &CommandRuns) {
    runs.wait_for(|output| {
        assert!(!output.contains("both"), "{output}");
        is_only(output, "one")
    });
}

fn start_stubborn(client: &mut Client, root: &Path, runs: &CommandRuns) -> String {
    let script = "trap '' TERM; echo $$ > \"$0\"; sleep 60";
    set_trigger(client, root, &shell_trigger(script, &runs.pipe), "created");
    runs.wait_for(|output| !output.is_empty()).trim().to_owned()
}

fn check_script(pid: &str) -> String {
    format!("if kill -0 {pid} 2>&-; then echo both; else echo one; fi > \"$0\"")
}

#[test]
fn an_old_command_ends_before_a_new_one_starts() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let runs = CommandRuns::new();
    let pid = start_stubborn(&mut client, &root, &runs);
    let check = shell_trigger(&check_script(&pid), &runs.pipe);
    set_trigger(&mut client, &root, &check, "replaced");
    let old = pid.parse().ok().and_then(Pid::from_raw).expect("this is an ID");
    let gone =
        test_kill_process(old).expect_err("the answer comes after the old command");
    assert_eq!(gone, Errno::SRCH);
    assert_old_command_is_gone(&runs);
}

#[test]
fn a_new_trigger_waits_for_a_deleted_one() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let runs = CommandRuns::new();
    let started = Instant::now();
    let pid = start_stubborn(&mut client, &root, &runs);
    thread::scope(|scope| {
        let mut other = daemon.connect();
        let path = root.to_path_buf();
        let deleting =
            scope.spawn(move || other.send(&json!(["trigger-del", path, "t"])));
        // <llm-prose>
        // The daemon removes the trigger from its list before stopping its command, so
        // this loop waits for deletion to start.
        // </llm-prose>
        while client.send(&json!(["trigger-list", root]))["triggers"] != json!([]) {
            thread::yield_now();
        }
        let is_deleted = deleting.is_finished();
        let kill_timeout = Duration::from_secs(5);
        assert!(!is_deleted || started.elapsed() >= kill_timeout, "the command goes on");
        let check = shell_trigger(&check_script(&pid), &runs.pipe);
        set_trigger(&mut client, &root, &check, "created");
        let answer = deleting.join().expect("no panic");
        assert_eq!(answer["deleted"], json!(true), "{answer}");
    });
    assert_old_command_is_gone(&runs);
}

#[test]
fn a_trigger_of_a_new_watch_waits_for_one_of_the_old_watch() {
    for is_deleted_first in [false, true] {
        println!("is_deleted_first: {is_deleted_first}");
        let (daemon, mut client, root) = start_watching_files(&["file"]);
        let runs = CommandRuns::new();
        let pid = start_stubborn(&mut client, &root, &runs);
        let mut other = daemon.connect();
        if is_deleted_first {
            let request = json!(["trigger-del", root, "t"]).to_string() + "\n";
            let sent = other.stream.get_mut().write_all(request.as_bytes());
            sent.expect("request sent");
            while client.send(&json!(["trigger-list", root]))["triggers"] != json!([]) {
                thread::yield_now();
            }
        }
        let answer = client.send(&json!(["watch-del", root]));
        assert_eq!(answer["watch-del"], json!(true), "{answer}");
        watch(&mut client, &root);
        let check = shell_trigger(&check_script(&pid), &runs.pipe);
        set_trigger(&mut client, &root, &check, "created");
        assert_old_command_is_gone(&runs);
    }
}

#[test]
fn deleting_a_trigger_ends_everything_that_its_command_started() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let pipe = named_pipe();
    let script = "exec 3> \"$0\"; (sleep 60; echo survived >&3) & echo ready >&3; wait";
    let trigger = shell_trigger(script, &pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    let output = output_after_ready(&pipe);
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    assert_eq!(answer["deleted"], json!(true), "{answer}");
    assert_nothing_survived(output);
}

#[test]
fn a_new_run_replaces_the_one_that_is_going_on() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let pipe = named_pipe();
    let marker = pipe.with_file_name("marker");
    let script = "exec 3> \"$0\"; echo ready >&3; if [ -e \"$1\" ]; then exit; fi; \
                  sleep 60; echo survived >&3";
    let trigger = json!({
        "name": "t",
        "expression": ["name", "file"],
        "command": ["sh", "-c", script, pipe, marker],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let mut output = output_after_ready(&pipe);
    fs::write(&marker, "").expect("file written");
    replace_file(&root);
    let mut rest = String::new();
    output.read_to_string(&mut rest).expect("the pipe can be read");
    assert!(!rest.contains("survived"), "{rest}");
}

#[test]
fn commands_of_triggers_end_with_the_watch_and_with_the_daemon() {
    for ends_daemon in [false, true] {
        let (daemon, mut client, root) = start_watching_files(&["file"]);
        let pipe = named_pipe();
        let script = "exec 3> \"$0\"; echo ready >&3; sleep 60; echo survived >&3";
        let trigger = shell_trigger(script, &pipe);
        set_trigger(&mut client, &root, &trigger, "created");
        let output = output_after_ready(&pipe);
        // <llm-prose>
        // We keep `daemon` alive until the pipe is read, because dropping it stops
        // commands too and would hide a broken `watch-del`.
        // </llm-prose>
        let running = if ends_daemon {
            daemon.stop();
            None
        } else {
            let answer = client.send(&json!(["watch-del", root]));
            assert_eq!(answer["watch-del"], json!(true), "{answer}");
            Some(daemon)
        };
        assert_nothing_survived(output);
        drop(running);
    }
}

#[test]
fn a_daemon_that_exits_waits_for_the_commands_of_ended_watches() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let pipe = named_pipe();
    let script =
        "trap '' TERM; exec 3> \"$0\"; echo ready >&3; sleep 60; echo survived >&3";
    let trigger = shell_trigger(script, &pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    let output = output_after_ready(&pipe);
    let answer = client.send(&json!(["watch-del", root]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    daemon.stop();
    assert_nothing_survived(output);
}

#[test]
fn a_daemon_that_exits_stops_all_commands_at_once() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let roots: Vec<_> = (0..8)
        .map(|_| {
            let root = watched_root(&mut client);
            let runs = CommandRuns::new();
            fs::write(root.join("file"), "").expect("file written");
            let script = "trap '' TERM; echo ready > \"$0\"; sleep 60";
            let trigger = shell_trigger(script, &runs.pipe);
            set_trigger(&mut client, &root, &trigger, "created");
            runs.wait_for(|output| is_only(output, "ready"));
            root
        })
        .collect();
    let started = Instant::now();
    daemon.stop();
    // <llm-prose>
    // Each command ignores SIGTERM, taking five seconds until SIGKILL, so stopping all
    // eight sequentially would take at least 40 seconds.
    // </llm-prose>
    assert!(started.elapsed() < Duration::from_secs(40), "{:?}", started.elapsed());
    drop(roots);
}

// <llm-prose>
// With `--logfile=-`, the daemon logs to a pipe from the tool that started it. A command
// inheriting that pipe would get SIGPIPE after the tool exits.
// </llm-prose>
#[test]
fn a_command_can_print_after_the_tool_that_started_the_daemon_has_exited() {
    let dir = ToolDir::started();
    let root = temp_root();
    fs::write(root.join("file"), "").expect("file written");
    output(command(dir.path()).arg("watch").arg(&*root));
    let mut client = Client::connect(&socket(dir.path()));
    let runs = CommandRuns::new();
    let script = "echo hi; echo hi >&2; echo done > \"$0\"";
    let trigger = shell_trigger(script, &runs.pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    runs.wait_for(|output| is_only(output, "done"));
}

#[test]
fn a_process_that_ignores_sigterm_ends_although_its_parent_has_exited() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let pipe = named_pipe();
    let script = "sh -c 'trap \"\" TERM; exec 3> \"$0\"; echo ready >&3; \
                  sleep 60; echo survived >&3' \"$0\" & \
                  sleep 60";
    let trigger = shell_trigger(script, &pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    let output = output_after_ready(&pipe);
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    assert_eq!(answer["deleted"], json!(true), "{answer}");
    assert_nothing_survived(output);
    drop(daemon);
}

#[test]
fn a_command_that_exits_at_once_is_noticed() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let mut log = daemon.connect();
    log.send(&json!(["log-level", "error"]));
    let trigger = json!({
        "name": "t", "expression": ["name", "file"], "command": ["sh", "-c", "exit 3"],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    for _ in 0..20 {
        wait_for_log(&mut log, "failed: exit status: 3");
        replace_file(&root);
    }
}

// <llm-prose>
// A new process inherits the blocked signals of the thread that starts it, so we block
// SIGCHLD in a thread of its own and call `Daemon::start` there.
//
// The script traps SIGTERM because a command that exits on SIGTERM would still be
// detected when the daemon checks again five seconds later. After SIGKILL, only SIGCHLD
// can notify the daemon of the exit.
// </llm-prose>
#[test]
fn a_daemon_that_is_started_with_sigchld_blocked_notices_exits() {
    let started = thread::spawn(|| {
        let blocked = SigSet::from(Signal::SIGCHLD);
        blocked.thread_block().expect("the signal can be blocked");
        Daemon::start()
    });
    let daemon = started.join().expect("the daemon starts");
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let pipe = named_pipe();
    fs::write(root.join("file"), "").expect("file written");
    let script = "trap '' TERM; echo ready > \"$0\"; exec sleep 60";
    let trigger = shell_trigger(script, &pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    output_after_ready(&pipe);
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    assert_eq!(answer["deleted"], json!(true), "{answer}");
}

#[test]
fn a_daemon_that_is_started_with_a_stop_signal_blocked_still_ends() {
    for signal in [Signal::SIGHUP, Signal::SIGINT, Signal::SIGTERM] {
        let started = thread::spawn(move || {
            SigSet::from(signal).thread_block().expect("the signal can be blocked");
            Daemon::start()
        });
        let mut daemon = started.join().expect("the daemon starts");
        let id = NixPid::from_raw(daemon.child.id().cast_signed());
        kill(id, signal).expect("signal sent");
        let mut status = None;
        wait_until(RECEIVE_TIMEOUT, &format!("{signal} ends the daemon"), || {
            status = daemon.child.try_wait().expect("the daemon is a child");
            status.is_some()
        });
        assert!(status.is_some_and(|status| status.success()), "{signal}: {status:?}");
    }
}

// <llm-prose>
// The daemon opens `stdout` before `stderr`, so once it opens `first`, it moves on to
// open `pipe`, which blocks without a reader.
//
// Opening `pipe` for reading later unblocks a daemon still in that `open`. We open it
// non-blocking because there may be no writer.
// </llm-prose>
#[test]
fn a_command_that_waits_for_a_reader_never_starts_once_its_trigger_has_ended() {
    for ends_daemon in [false, true] {
        let (daemon, mut client, root) = start_watching_files(&["file"]);
        let pipe = named_pipe();
        let first = named_pipe();
        let open_reader = |pipe: &Path| {
            let reader = open(pipe, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty());
            File::from(reader.expect("the pipe can be opened"))
        };
        let mut first_reader = open_reader(&first);
        let trigger = json!({
            "name": "t",
            "command": ["sh", "-c", "echo ran >&2"],
            "stdout": format!(">{}", first.display()),
            "stderr": format!(">{}", pipe.display()),
        });
        set_trigger(&mut client, &root, &trigger, "created");
        let deadline = Instant::now() + RECEIVE_TIMEOUT;
        // <llm-prose>
        // Until a writer opens the pipe, a non-blocking `read` returns `Ok(0)` (EOF)
        // instead of `WouldBlock`.
        // </llm-prose>
        while first_reader.read(&mut [0]).is_ok() {
            assert!(Instant::now() < deadline, "the first redirect is opened");
            thread::yield_now();
        }
        let running = if ends_daemon {
            daemon.stop();
            None
        } else {
            let answer = client.send(&json!(["trigger-del", root, "t"]));
            assert_eq!(answer["deleted"], json!(true), "{answer}");
            Some(daemon)
        };
        let mut reader = open_reader(&pipe);
        let mut output = Vec::new();
        while let Err(error) = reader.read_to_end(&mut output) {
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert!(Instant::now() < deadline, "the daemon closes the pipe");
            thread::yield_now();
        }
        assert_eq!(String::from_utf8_lossy(&output), "", "ends_daemon: {ends_daemon}");
        drop(running);
    }
}

// --- Commands that can't be signalled ---

const PID_PIPE: &str = "WATCHGOOSE_TEST_PID_PIPE";

const RELEASE_PIPE: &str = "WATCHGOOSE_TEST_RELEASE_PIPE";

// <llm-prose>
// Moving to the daemon's process group keeps this helper out of reach of signals sent to
// its own group, so the daemon can't stop it.
// </llm-prose>
#[test]
#[ignore = "this is the command of other tests' triggers"]
fn leave_the_process_group() {
    let (Some(pid_pipe), Some(release)) =
        (env::var_os(PID_PIPE), env::var_os(RELEASE_PIPE))
    else {
        return;
    };
    let group = getpgid(getppid()).expect("the daemon has a process group");
    setpgid(None, Some(group)).expect("a process can move within its session");
    fs::write(pid_pipe, process::id().to_string()).expect("the test reads this");
    fs::read(release).expect("the test closes this");
}

struct Unstoppable {
    script: String,
    release: TempPath,
}

impl Unstoppable {
    fn new() -> Self {
        let release = named_pipe();
        let program = env::current_exe().expect("the test has a path");
        let script = format!(
            "exec env {PID_PIPE}=\"$0\" {RELEASE_PIPE}='{}' '{}' --exact --ignored \
             processes::leave_the_process_group",
            release.display(),
            program.display()
        );
        Self { script, release }
    }

    // <llm-prose>
    /// Blocks until the command opens the release pipe. Dropping the returned `File` lets
    /// the command exit, even on panic.
    // </llm-prose>
    fn hold(&self) -> File {
        let release = OpenOptions::new().write(true).open(&self.release);
        release.expect("the command reads this")
    }
}

#[test]
fn a_command_that_cant_be_stopped_is_reported() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let runs = CommandRuns::new();
    let unstoppable = Unstoppable::new();
    let trigger = |script: &str| shell_trigger(script, &runs.pipe);
    set_trigger(&mut client, &root, &trigger(&unstoppable.script), "created");
    let pid = runs.wait_for(|output| !output.is_empty());
    let held = unstoppable.hold();
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    let error = answer["error"].as_str().expect("the command goes on");
    let expected =
        format!("trigger t is deleted, but its command (process {pid}) is still running");
    assert!(error.contains(&expected), "{error}");
    let triggers = client.send(&json!(["trigger-list", root]));
    assert_eq!(triggers["triggers"], json!([]));

    // <llm-prose>
    // `kill -0` still succeeds on a zombie, so seeing `one` proves the new trigger waited
    // until the old command was reaped.
    // </llm-prose>
    let check = check_script(&pid);
    set_trigger(&mut client, &root, &trigger(&check), "created");
    // <llm-prose>
    // The second definition of `t` (the one with `check`) has never run, because the old
    // command from the first `t` is still running and this definition waits for it. The
    // `trigger` command below replaces this second definition.
    // </llm-prose>
    let other = trigger(&format!("{check}; :"));
    let answer = client.send(&json!(["trigger", root, other]));
    let error = answer["error"].as_str().expect("the old command goes on");
    assert!(error.contains("trigger t is replaced, but"), "{error}");
    drop(held);
    assert_old_command_is_gone(&runs);
}

#[test]
fn a_trigger_whose_command_cant_be_stopped_runs_again_later() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let runs = CommandRuns::new();
    let unstoppable = Unstoppable::new();
    let marker = runs.pipe.with_file_name("marker");
    let mut log = daemon.connect();
    log.send(&json!(["log-level", "error"]));
    let script = format!(
        "if [ -e \"$1\" ]; then echo again > \"$0\"; else {}; fi",
        unstoppable.script
    );
    let trigger = json!({
        "name": "t",
        "expression": ["name", "file"],
        "command": ["sh", "-c", script, runs.pipe, marker],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let pid = runs.wait_for(|output| !output.is_empty());
    let held = unstoppable.hold();
    fs::write(&marker, "").expect("file written");
    replace_file(&root);
    let expected = format!("t can't run again yet, because its command (process {pid})");
    wait_for_log(&mut log, &expected);
    drop(held);
    runs.wait_for(|output| is_only(output, "again"));
}
