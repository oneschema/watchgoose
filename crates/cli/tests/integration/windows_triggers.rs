// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(30);

struct Script {
    dir: TempDir,
}

impl Script {
    fn new(lines: &[&str]) -> Self {
        let dir = TempDir::new().expect("directory created");
        let mut text = "@echo off\r\n".to_owned();
        for line in lines {
            text.push_str(line);
            text.push_str("\r\n");
        }
        fs::write(dir.path().join("script.cmd"), text).expect("file written");
        Self { dir }
    }

    fn that_prints_arguments() -> Self {
        Self::new(&[
            r#">>"%~dp0out" echo %WATCHMAN_TRIGGER% %WATCHMAN_ROOT% %WATCHMAN_FILES_OVERFLOW%"#,
            ":next",
            r#"if "%~1"=="" exit /b 0"#,
            r#">>"%~dp0out" echo "%~1""#,
            "shift /1",
            "goto next",
        ])
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("script.cmd")
    }

    fn output(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    // <llm-prose>
    /// Watchgoose can report a file twice here, so the script can run multiple times.
    // </llm-prose>
    fn wait_for(&self, expected: &BTreeSet<String>) -> BTreeSet<String> {
        let deadline = Instant::now() + TIMEOUT;
        let mut found = BTreeSet::new();
        while !found.is_superset(expected) {
            assert!(Instant::now() < deadline, "{expected:?}, but it printed {found:?}");
            let output = fs::read(self.output()).unwrap_or_default();
            found = String::from_utf8_lossy(&output).lines().map(str::to_owned).collect();
            thread::yield_now();
        }
        found
    }
}

// <llm-prose>
/// `cmd` doesn't allow deleting its output files, so opening `path` with `DELETE` fails
/// while `cmd` or a program it started still holds the file open.
///
/// Only call `is_open` once no new command can start, because `cmd` can't open `path`
/// while we check.
// </llm-prose>
fn is_open(path: &Path) -> bool {
    path.exists() && OpenOptions::new().access_mode(DELETE).open(path).is_err()
}

const DELETE: u32 = 0x0001_0000;

fn lines(lines: &[&str]) -> BTreeSet<String> {
    lines.iter().map(|line| (*line).to_owned()).collect()
}

#[test]
fn a_batch_file_gets_file_names_as_they_are() {
    let names = ["a&echo hacked.txt", "100%PATH%.txt", "b c.txt", "d^e!f.txt", "ä.txt"];
    let (_daemon, mut client, root) = start_watching_files(&names);
    let script = Script::that_prints_arguments();
    let trigger = json!({
        "name": "t",
        "expression": ["allof", ["suffix", "txt"], ["not", ["name", "ä.txt"]]],
        "command": [script.path()],
        "append_files": true,
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let first = format!("t {} ", root.display());
    let expected = lines(&[
        &first,
        r#""a&echo hacked.txt""#,
        r#""100%PATH%.txt""#,
        r#""b c.txt""#,
        r#""d^e!f.txt""#,
    ]);
    assert_eq!(script.wait_for(&expected), expected);
}

#[test]
fn a_batch_file_with_too_many_names_still_runs() {
    let names: Vec<String> =
        (0..400).map(|number| format!("a file with a long name {number:04}")).collect();
    let (_daemon, mut client, root) = start_watching_files(&names);
    let script = Script::that_prints_arguments();
    let trigger = json!({
        "name": "t", "command": [script.path()], "append_files": true,
    });
    set_trigger(&mut client, &root, &trigger, "created");
    script.wait_for(&lines(&[&format!("t {} true", root.display())]));
}

#[test]
fn a_command_is_stopped_with_the_processes_that_it_started() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let script = Script::new(&[r#">"%~dp0out" ping -n 1000 127.0.0.1"#]);
    let trigger = json!({"name": "t", "command": [script.path()]});
    set_trigger(&mut client, &root, &trigger, "created");
    wait_until(TIMEOUT, "`ping` prints something", || {
        fs::read_to_string(script.output()).is_ok_and(|text| text.contains("127.0.0.1"))
    });
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    assert_eq!(answer["deleted"], json!(true), "{answer}");
    wait_until(TIMEOUT, "`ping` is stopped too", || !is_open(&script.output()));
}

// <llm-prose>
// A program that starts the daemon can read the daemon's stderr until EOF. Here, the
// trigger's command exits and leaves `wait.cmd` running after the daemon stops.
// </llm-prose>
#[test]
fn processes_that_outlive_the_daemon_dont_keep_its_handles() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.arg("--logfile=-").stderr(Stdio::piped());
    let mut daemon = Daemon::start_with(dir, command);
    let mut stderr = daemon.child.stderr.take().expect("it is a pipe");
    let (end, has_ended) = mpsc::channel();
    let reader = thread::spawn(move || {
        let read = stderr.read_to_end(&mut Vec::new());
        end.send(read.map(drop)).expect("the test waits for this");
    });
    let root = temp_root();
    fs::write(root.join("file"), "").expect("file written");
    let mut client = daemon.connect();
    watch(&mut client, &root);
    let script =
        Script::new(&[r#"start "" /b cmd /c "%~dp0wait.cmd" >"%~dp0out" 2>&1 <NUL"#]);
    let wait = "@echo off\r\necho started\r\n:next\r\nif exist \"%~dp0release\" exit\r\n\
                ping -n 2 127.0.0.1 >NUL\r\ngoto next\r\n";
    fs::write(script.dir.path().join("wait.cmd"), wait).expect("file written");
    let trigger = json!({
        "name": "t", "command": [script.path()], "stdout": r">\\.\NUL", "stderr": r">\\.\NUL",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    wait_until(TIMEOUT, "the process is left behind", || {
        fs::read_to_string(script.output()).is_ok_and(|text| text.contains("started"))
    });
    drop(client);
    daemon.stop();
    let ended = has_ended.recv_timeout(TIMEOUT);
    let is_running = is_open(&script.output());
    fs::write(script.dir.path().join("release"), "").expect("file written");
    wait_until(TIMEOUT, "the process exits", || !is_open(&script.output()));
    ended.expect("no other process has the pipe").expect("the pipe can be read");
    assert!(is_running, "the process outlives the daemon");
    reader.join().expect("no panic");
}

#[test]
fn a_relative_command_is_in_its_own_directory() {
    let (_daemon, mut client, root) = start_watching_files(&["sub/file.txt"]);
    let line = r#">"%~dp0out" echo done"#;
    fs::write(root.join("script.cmd"), format!("@{line}\r\n")).expect("file written");
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "txt"],
        "command": [r"..\script.cmd"],
        "chdir": "sub",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    wait_until(TIMEOUT, "the command runs", || {
        fs::read_to_string(root.join("out")).is_ok_and(|text| text == "done\r\n")
    });
}

// <llm-prose>
// The trigger can run more than once here, so `>>` can append multiple lines.
// </llm-prose>
#[test]
fn output_can_be_redirected() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let script = Script::new(&["echo new"]);
    for (index, (contents, prefix, expected)) in [
        (Some("a long old line\r\n"), ">", "new\r\n"),
        (None, ">", "new\r\n"),
        (Some("old\r\n"), ">>", "old\r\nnew\r\n"),
        (None, ">>", "new\r\n"),
    ]
    .into_iter()
    .enumerate()
    {
        let output = script.dir.path().join(format!("output{index}"));
        if let Some(contents) = contents {
            fs::write(&output, contents).expect("file written");
        }
        let trigger = json!({
            "name": format!("t{index}"),
            "command": [script.path()],
            "stdout": format!("{prefix}{}", output.display()),
            "stderr": r">\\.\NUL",
        });
        set_trigger(&mut client, &root, &trigger, "created");
        wait_until(TIMEOUT, &format!("{prefix} to {contents:?} works"), || {
            let text = fs::read_to_string(&output).unwrap_or_default();
            if prefix == ">" { text == expected } else { text.starts_with(expected) }
        });
    }
}

#[test]
fn shells_never_get_file_names() {
    let (_daemon, mut client, root) = start_watching();
    for command in [
        &["cmd", "/c", "rem"][..],
        &["CMD.exe", "/c", "rem"],
        &[r"C:\Windows\System32\cmd.exe", "/c", "rem"],
        &["powershell", "rem"],
        &["PowerShell.exe", "-Command", "rem"],
        &["pwsh", "-c", "rem"],
        &["powershell", "-NoProfile", "-Command", "Get-ChildItem", "-File"],
        &["powershell", "-c", "'{0}'", "-f", "rem"],
        &["powershell", "-ExecutionPolicy", "Bypass", "-File"],
        &["powershell", "-ExecutionPolicy", "-File", "script.ps1"],
        &["powershell", "-File", "-"],
        &["powershell", "-EncodedCommand", "cgBlAG0A", "-File", "script.ps1"],
    ] {
        let mut trigger = json!({"name": "t", "command": command, "append_files": true});
        let answer = client.send(&json!(["trigger", root, trigger]));
        let error = answer["error"].as_str().expect("there is an error");
        assert!(error.contains("parts of some file names"), "{command:?}: {error}");
        trigger["append_files"] = json!(false);
        set_trigger(&mut client, &root, &trigger, "created");
        client.send(&json!(["trigger-del", root, "t"]));
    }
}

// <llm-prose>
// This shows what the daemon's shell check guards against. Each command either runs code
// from an appended file name or executes the file itself.
// </llm-prose>
#[test]
fn powershell_runs_file_names_without_a_script() {
    const NAME: &str = "a;New-Item marker;.txt";
    for args in [
        &["Write-Output", NAME][..],
        &["-Command", "Get-ChildItem", "-File", NAME],
        &["-ExecutionPolicy", "Bypass", "-File", "from-the-root.ps1"],
    ] {
        let dir = TempDir::new().expect("directory created");
        let script = dir.path().join("from-the-root.ps1");
        fs::write(script, "New-Item marker").expect("file written");
        let mut powershell = Command::new("powershell");
        powershell.arg("-NoProfile").args(args).current_dir(dir.path());
        powershell.output().expect("PowerShell runs");
        assert!(dir.path().join("marker").exists(), "{args:?}");
    }
}

#[test]
fn a_powershell_script_gets_file_names() {
    const NAME: &str = "a;New-Item marker;.txt";
    let dir = TempDir::new().expect("directory created");
    let (_daemon, mut client, root) = start_watching_files(&[NAME]);
    let script = dir.path().join("script.ps1");
    let line =
        r#"$args | ForEach-Object { Add-Content -LiteralPath "$PSScriptRoot\out" $_ }"#;
    fs::write(&script, line).expect("file written");
    let options = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-file"];
    let mut command = vec![json!("powershell")];
    command.extend(options.map(|option| json!(option)));
    command.push(json!(script));
    let trigger = json!({"name": "t", "command": command, "append_files": true});
    set_trigger(&mut client, &root, &trigger, "created");
    wait_until(TIMEOUT, "the script gets the name", || {
        fs::read_to_string(dir.path().join("out")).is_ok_and(|text| text.contains(NAME))
    });
    assert!(!root.join("marker").exists(), "it is only a name for a script");
}

// <llm-prose>
// `cmd` normally searches the current directory before `PATH`.
// </llm-prose>
#[test]
fn a_batch_file_doesnt_run_programs_from_the_root() {
    let (_daemon, mut client, root) = start_watching_files(&["file.txt"]);
    fs::write(root.join("hostname.cmd"), "@echo from the root\r\n")
        .expect("file written");
    let script = Script::new(&[r#"call hostname >"%~dp0out""#]);
    let trigger = json!({
        "name": "t", "expression": ["suffix", "txt"], "command": [script.path()],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let output = || fs::read_to_string(script.output()).unwrap_or_default();
    wait_until(TIMEOUT, "the batch file runs", || output().ends_with("\r\n"));
    assert!(!output().contains("from the root"), "{}", output());
}

// <llm-prose>
// Watchman's tests place the state file in a new temporary directory. When run as an
// administrator, the daemon refuses, because it would run triggers from that file.
// </llm-prose>
#[test]
fn a_normal_daemon_takes_a_state_file_in_any_directory() {
    let question = "exit [int]([Security.Principal.WindowsPrincipal]\
                    [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(\
                    [Security.Principal.WindowsBuiltInRole]::Administrator)";
    let mut powershell = Command::new("powershell");
    let status = powershell.args(["-NoProfile", "-Command", question]).status();
    let is_administrator = match status.expect("PowerShell runs").code() {
        Some(0) => false,
        Some(1) => true,
        other => panic!("PowerShell says whether we are administrator: {other:?}"),
    };
    let dir = ToolDir::new();
    let shared = TempDir::new().expect("directory created");
    let option = format!("--statefile={}", shared.path().join("state").display());
    let daemon = watchgoose(dir.path()).args(["start", "--foreground", &option]).spawn();
    let mut daemon = daemon.expect("command ran");
    let mut has_ended = false;
    wait_until(RECEIVE_TIMEOUT, "the daemon answers or ends", || {
        has_ended = daemon.try_wait().expect("it is a child").is_some();
        has_ended || Outcome::of(watchgoose(dir.path()).arg("list")).code == Some(0)
    });
    assert_eq!(has_ended, is_administrator);
    output(watchgoose(dir.path()).arg("stop"));
    let status = daemon.wait().expect("it is a child");
    assert_eq!(status.success(), !is_administrator, "{status}");
    assert_eq!(shared.path().join("state.lock").exists(), !is_administrator);
}

#[test]
fn a_restarted_daemon_has_its_triggers() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let trigger = json!({"name": "t", "command": ["hostname"]});
    set_trigger(&mut client, &root, &trigger, "created");
    drop(client);
    let daemon = Daemon::start_in(daemon.stop());
    let answer = daemon.connect().send(&json!(["trigger-list", root]));
    assert_eq!(answer["triggers"], json!([trigger]), "{answer}");
}
