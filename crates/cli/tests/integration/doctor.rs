// SPDX-License-Identifier: MPL-2.0

use crate::harness::{terminal::words, *};
use rustix::process::geteuid;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufReader, Read, Write},
    os::unix::{fs::symlink, net::UnixListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
};

const WATCHES: &str = "proc/sys/fs/inotify/max_user_watches";
const WATCHES_FILE: &str = "etc/sysctl.d/99-watchy-max_user_watches.conf";

struct Patient {
    dir: ToolDir,
    bin: TempPath,
    system: TempPath,
}

impl Patient {
    fn new() -> Self {
        let this = Self { dir: ToolDir::new(), bin: temp_root(), system: temp_root() };
        symlink(BINARY, this.bin.join("watchy")).expect("symlink created");
        symlink(BINARY, this.bin.join("watchman")).expect("symlink created");
        for directory in ["etc/sysctl.d", "proc/sys/fs/inotify"] {
            fs::create_dir_all(this.system.join(directory)).expect("directories created");
        }
        for (limit, value) in
            [(WATCHES, 1000), ("proc/sys/fs/inotify/max_user_instances", 128)]
        {
            fs::write(this.system.join(limit), format!("{value}\n"))
                .expect("file written");
        }
        this
    }

    fn watchy(&self) -> Command {
        let mut command = watchy(self.dir.path());
        command.env("PATH", &self.bin.path);
        command
    }

    fn doctor(&self, args: &[&str]) -> Command {
        let mut command = self.watchy();
        command.arg("doctor").arg("--test-system-root").arg(&self.system.path).args(args);
        command
    }

    fn show_process(&self, id: u32) {
        let process = self.system.join("proc").join(id.to_string());
        symlink(format!("/proc/{id}"), process).expect("symlink created");
    }

    fn use_watches(&self, watches: u64) {
        let process = self.system.join("proc/1");
        fs::create_dir_all(process.join("fd")).expect("directories created");
        fs::create_dir(process.join("fdinfo")).expect("directory created");
        symlink("anon_inode:inotify", process.join("fd/5")).expect("symlink created");
        let watches: String = (0..watches).map(|n| format!("inotify wd:{n}\n")).collect();
        fs::write(process.join("fdinfo/5"), watches).expect("file written");
    }

    fn files(&self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut files = Vec::new();
        let mut waiting = vec![
            self.dir.path().to_owned(),
            self.system.path.clone(),
            self.bin.path.clone(),
        ];
        while let Some(path) = waiting.pop() {
            if path.is_dir() && !path.is_symlink() {
                let entries = fs::read_dir(&path).expect("directory read");
                waiting.extend(entries.map(|entry| entry.expect("entry read").path()));
                files.push((path, None));
            } else {
                let contents = fs::read(&path).ok();
                files.push((path, contents));
            }
        }
        files.sort();
        files
    }
}

impl Outcome {
    fn with_answers(command: &mut Command, answers: &str) -> Self {
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = child.expect("command started");
        let mut stdin = child.stdin.take().expect("stdin is a pipe");
        stdin.write_all(answers.as_bytes()).expect("answers sent");
        drop(stdin);
        Self::new(child.wait_with_output().expect("command ran"))
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).expect("it is JSON")
    }

    fn check(&self, name: &str) -> Value {
        let answer = self.json();
        let mut checks = answer["checks"].as_array().expect("there is a list").iter();
        let check = checks.find(|check| check["check"] == name);
        check.expect("the check is there").clone()
    }
}

fn troubles(patient: &Patient) -> Vec<(String, String)> {
    let outcome = Outcome::of(&mut patient.doctor(&["--json"]));
    let answer = outcome.json();
    let checks = answer["checks"].as_array().expect("there is a list");
    let text = |value: &Value| value.as_str().expect("it is a text").to_owned();
    let found: Vec<_> = checks
        .iter()
        .map(|check| (text(&check["check"]), text(&check["result"])))
        .filter(|(_, result)| result != "fine")
        .collect();
    let is_well = found.iter().all(|(_, result)| result == "note");
    assert_eq!(outcome.code, Some(i32::from(!is_well)), "{answer}");
    found
}

fn found(check: &str, result: &str) -> Vec<(String, String)> {
    vec![(check.to_owned(), result.to_owned())]
}

fn daemon_id(patient: &Patient) -> Value {
    let output = output(patient.watchy().args(["--json", "daemon-status"]));
    let status: Value = serde_json::from_slice(&output.stdout).expect("it is JSON");
    status["process_id"].clone()
}

fn watched_paths(patient: &Patient) -> Vec<Value> {
    let list = output(patient.watchy().args(["--json", "list"])).stdout;
    paths_in(&serde_json::from_slice(&list).expect("it is JSON"))
}

#[test]
fn a_healthy_system_gets_one_line_and_nothing_changes() {
    let patient = Patient::new();
    let before = patient.files();
    let without_daemon = Outcome::of(&mut patient.doctor(&[]));
    assert_eq!(without_daemon.code, Some(0), "{}", without_daemon.stdout);
    assert!(without_daemon.stdout.starts_with("✓ These checks found no problems"));
    assert_eq!(without_daemon.stdout.lines().count(), 1, "{}", without_daemon.stdout);
    assert_eq!(patient.files(), before);

    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let with_daemon = Outcome::of(&mut patient.doctor(&[]));
    assert_eq!((with_daemon.code, with_daemon.stderr.as_str()), (Some(0), ""));
    assert_eq!(with_daemon.stdout.lines().count(), 1, "{}", with_daemon.stdout);
}

#[test]
fn a_changed_setting_is_fixed_by_a_restart_if_the_user_agrees() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let first = daemon_id(&patient);
    write_config(patient.dir.path(), "settle = '30ms'");
    assert_eq!(troubles(&patient), found("settings", "warning"));

    for no in ["", "n\n", "what?\n"] {
        let declined = Outcome::with_answers(&mut patient.doctor(&["--fix"]), no);
        assert_eq!(declined.code, Some(1), "{}", declined.stdout);
        assert!(declined.stdout.contains("Your settings: not changed"));
    }
    assert_eq!(daemon_id(&patient), first);

    let fixed = Outcome::with_answers(&mut patient.doctor(&["--fix"]), "y\n");
    assert_eq!(fixed.code, Some(0), "{} {}", fixed.stdout, fixed.stderr);
    assert!(fixed.stdout.contains("Your settings: fixed, and checked again"));
    assert_ne!(daemon_id(&patient), first);
    assert_eq!(watched_paths(&patient), [json!(*root)]);
}

fn agree_after<F: FnOnce()>(patient: &Patient, meanwhile: F) -> Outcome {
    let mut doctor = patient.doctor(&["--fix"]);
    doctor.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut doctor = doctor.spawn().expect("command started");
    let stdout = doctor.stdout.as_mut().expect("stdout is a pipe");
    let mut shown = Vec::new();
    while !shown.ends_with(b"[y/N] ") {
        let mut byte = [0];
        stdout.read_exact(&mut byte).expect("there is a question");
        shown.extend(byte);
    }
    meanwhile();
    let stdin = doctor.stdin.as_mut().expect("stdin is a pipe");
    stdin.write_all(b"y\n").expect("answer sent");
    Outcome::new(doctor.wait_with_output().expect("command ran"))
}

#[test]
fn only_the_daemon_that_was_examined_is_restarted() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    write_config(patient.dir.path(), "settle = '30ms'");
    let mut next = None;
    let outcome = agree_after(&patient, || {
        output(patient.watchy().arg("stop"));
        output(patient.watchy().arg("start"));
        next = Some(daemon_id(&patient));
    });
    let words = words(&outcome.stdout).join(" ");
    let next = next.expect("the question was asked");
    let expected =
        format!("the fix failed: another daemon is running now, as process {next}");
    assert!(words.contains(&expected), "{words}");
    assert_eq!(daemon_id(&patient), next);
}

#[test]
fn a_daemon_that_couldnt_start_again_isnt_stopped() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    let first = daemon_id(&patient);
    write_config(patient.dir.path(), "settle = '30ms'");
    let outcome =
        agree_after(&patient, || write_config(patient.dir.path(), "settle = 'soon'"));
    assert!(outcome.stdout.contains("the fix failed"), "{}", outcome.stdout);
    write_config(patient.dir.path(), "settle = '30ms'");
    assert_eq!(daemon_id(&patient), first);
}

#[test]
fn a_daemon_that_cant_save_is_only_stopped_with_a_warning() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    let first = daemon_id(&patient);
    let state = state_dir(patient.dir.path()).join("state");
    fs::remove_file(&state).expect("file removed");
    fs::create_dir(&state).expect("directory created");
    let root = temp_root();
    let watched = output(patient.watchy().arg("watch").arg(&*root));
    let watched = String::from_utf8(watched.stderr).expect("it is UTF-8");
    assert!(watched.contains("can't be saved to"), "{watched}");

    write_config(patient.dir.path(), "settle = '30ms'");
    let both = [
        ("saved_watches".to_owned(), "problem".to_owned()),
        ("settings".to_owned(), "warning".to_owned()),
    ];
    assert_eq!(troubles(&patient), both);
    let fixed = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    let nothing = "There is nothing that watchy can fix by itself";
    assert!(fixed.stdout.contains(nothing), "{}", fixed.stdout);
    assert_eq!(daemon_id(&patient), first);

    let stopped = Outcome::of(patient.watchy().arg("stop"));
    assert_eq!(stopped.code, Some(0), "{}", stopped.stderr);
    assert!(stopped.stderr.contains("The daemon stops anyway"), "{}", stopped.stderr);
}

#[test]
fn a_daemon_isnt_restarted_if_it_cant_save_any_more() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    let first = daemon_id(&patient);
    write_config(patient.dir.path(), "settle = '30ms'");
    let root = temp_root();
    let outcome = agree_after(&patient, || {
        let state = state_dir(patient.dir.path()).join("state");
        fs::remove_file(&state).expect("file removed");
        fs::create_dir(&state).expect("directory created");
        output(patient.watchy().arg("watch").arg(&*root));
    });
    assert!(outcome.stdout.contains("the fix failed"), "{}", outcome.stdout);
    assert_eq!(daemon_id(&patient), first);
}

#[test]
fn a_saved_watch_that_didnt_return_is_reported_until_it_is_watched_again() {
    let patient = Patient::new();
    let above = temp_root();
    let root = above.join("p");
    fs::create_dir(&root).expect("directory created");
    output(patient.watchy().arg("start"));
    let mut client = Client::connect(&socket(patient.dir.path()));
    client.send(&json!(["watch", root]));
    client.send(&json!(["trigger", root, {"name": "t", "command": ["true"]}]));
    drop(client);
    assert_eq!(troubles(&patient), []);

    output(patient.watchy().arg("stop"));
    assert_eq!(troubles(&patient), found("daemon", "note"));
    let config = root.join(".watchmanconfig");
    fs::write(&config, r#"{"ignore_vcs": 1}"#).expect("file written");
    output(patient.watchy().arg("start"));
    let missing = || found("directories", "warning");
    assert_eq!(troubles(&patient), missing());

    fs::write(&config, "{}").expect("file written");
    assert_eq!(troubles(&patient), missing(), "the daemon doesn't try again by itself");
    let watch = |path: &Path| {
        output(command(patient.dir.path()).arg("watch").arg(path));
    };
    watch(&above);
    assert_eq!(
        troubles(&patient),
        missing(),
        "a watch of the directory above isn't enough"
    );
    watch(&root);
    assert_eq!(troubles(&patient), []);
}

#[test]
fn a_state_file_that_is_gone_is_reported_until_the_daemon_writes_it_again() {
    let patient = Patient::new();
    let first = temp_root();
    output(patient.watchy().arg("watch").arg(&*first));
    assert_eq!(troubles(&patient), []);
    fs::remove_file(state_dir(patient.dir.path()).join("state")).expect("file removed");
    assert_eq!(troubles(&patient), found("saved_watches", "warning"));
    let second = temp_root();
    output(patient.watchy().arg("watch").arg(&*second));
    assert_eq!(troubles(&patient), []);
}

#[test]
fn a_state_file_that_is_gone_is_written_again_before_a_restart() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let first = daemon_id(&patient);
    fs::remove_file(state_dir(patient.dir.path()).join("state")).expect("file removed");
    write_config(patient.dir.path(), "settle = '30ms'");
    let fixed = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(fixed.code, Some(0), "{} {}", fixed.stdout, fixed.stderr);
    assert_ne!(daemon_id(&patient), first);
    assert_eq!(watched_paths(&patient), [json!(*root)]);
}

#[test]
fn a_daemon_isnt_restarted_if_its_state_file_was_changed() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    let state = state_dir(patient.dir.path()).join("state");
    let before = fs::read(&state).expect("file read");
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let first = daemon_id(&patient);
    fs::write(&state, &before).expect("file written");
    write_config(patient.dir.path(), "settle = '30ms'");
    let refused = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert!(refused.stdout.contains("the fix failed"), "{}", refused.stdout);
    assert_eq!(daemon_id(&patient), first);
    assert_eq!(watched_paths(&patient), [json!(*root)]);
    assert_eq!(fs::read(&state).expect("file read"), before, "it's left alone");
}

#[test]
fn a_daemon_that_nothing_could_start_again_isnt_stopped() {
    let patient = Patient::new();
    output(patient.watchy().arg("start"));
    let first = daemon_id(&patient);
    let settings = "start-daemon-with = '/no/such/program'";
    write_config(patient.dir.path(), settings);
    assert_eq!(troubles(&patient), found("settings", "problem"));
    let nothing = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    let expected = "There is nothing that watchy can fix by itself";
    assert!(nothing.stdout.contains(expected), "{}", nothing.stdout);
    assert_eq!(daemon_id(&patient), first);

    write_config(patient.dir.path(), "settle = '30ms'");
    let outcome = agree_after(&patient, || write_config(patient.dir.path(), settings));
    assert!(outcome.stdout.contains("the fix failed"), "{}", outcome.stdout);
    assert_eq!(daemon_id(&patient), first);
}

#[test]
fn settings_that_no_daemon_can_start_with_are_a_problem_without_a_daemon_too() {
    let patient = Patient::new();
    write_config(patient.dir.path(), "start-daemon-with = '/no/such/program'");
    assert_eq!(troubles(&patient), found("settings", "problem"));
    let failed = Outcome::of(patient.watchy().arg("start"));
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
}

fn stand_in(
    hello: &Value,
    id: &Value,
    listener: &UnixListener,
    requests: &mpsc::Sender<Vec<u8>>,
) {
    for stream in listener.incoming() {
        let mut stream = stream.expect("the tool connects");
        let mut input = BufReader::new(stream.try_clone().expect("descriptor cloned"));
        while let Some(request) = read_message(&mut input) {
            let answer = match request.as_slice() {
                b"[\"get-pid\"]\n" => json!({"pid": id}),
                b"[\"watchy-hello\"]\n" => hello.clone(),
                _ => json!({"error": "this can't be answered"}),
            };
            requests.send(request).expect("the test runs");
            writeln!(stream, "{answer}").expect("answer sent");
        }
    }
}

// <llm-prose>
// We keep the same process ID here because another daemon can reuse an exited daemon's
// PID.
// </llm-prose>
#[test]
fn only_the_same_daemon_is_asked_to_stop_and_only_if_it_can_save() {
    for is_same in [true, false] {
        let patient = Patient::new();
        output(patient.watchy().arg("start"));
        let id = daemon_id(&patient);
        let socket = socket(patient.dir.path());
        let mut hello = Client::connect(&socket).send(&json!(["watchy-hello"]));
        if !is_same {
            hello["instance_id"] = json!("another one");
        }
        write_config(patient.dir.path(), "settle = '30ms'");
        let moved = socket.with_extension("moved");
        let (sender, requests) = mpsc::channel();
        let outcome = agree_after(&patient, || {
            fs::rename(&socket, &moved).expect("socket renamed");
            let listener = UnixListener::bind(&socket).expect("socket created");
            thread::spawn(move || stand_in(&hello, &id, &listener, &sender));
        });
        fs::rename(&moved, &socket).expect("socket renamed");
        let expected = if is_same {
            "the fix failed: this can't be answered"
        } else {
            "the fix failed: another daemon is running now"
        };
        let words = words(&outcome.stdout).join(" ");
        assert!(words.contains(expected), "{words}");
        let stops = requests
            .try_iter()
            .map(|request| String::from_utf8_lossy(&request).into_owned())
            .filter(|request| request.contains("shutdown-server"));
        let only_if_saved = "[\"shutdown-server\",{\"only_if_saved\":true}]\n";
        let expected: &[&str] = if is_same { &[only_if_saved] } else { &[] };
        assert_eq!(stops.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn a_limit_is_raised_now_and_for_the_next_start() {
    let patient = Patient::new();
    patient.use_watches(900);
    assert_eq!(troubles(&patient), found("watch_limit", "warning"));
    let fixed = Outcome::of(&mut patient.doctor(&["--fix", "--yes", "--json"]));
    assert_eq!(fixed.code, Some(0), "{}", fixed.stdout);
    let expected = json!([{"check": "watch_limit", "subject": null, "result": "fixed", "error": null}]);
    assert_eq!(fixed.json()["fixes"], expected);
    let read = |file| fs::read_to_string(patient.system.join(file)).expect("file read");
    assert_eq!(read(WATCHES), "1048576");
    assert_eq!(read(WATCHES_FILE), "fs.inotify.max_user_watches=1048576\n");
    assert_eq!(troubles(&patient), []);

    fs::write(patient.system.join(WATCHES), "1000\n").expect("file written");
    let again = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    let command = "sudo sysctl -p /etc/sysctl.d/99-watchy-max_user_watches.conf";
    assert!(again.stdout.contains(command), "{}", again.stdout);
    assert!(!again.stdout.contains("tee"), "the file is right already: {}", again.stdout);
    assert_eq!(read(WATCHES), "1000\n");
}

#[test]
fn a_limit_that_was_raised_meanwhile_isnt_lowered() {
    let patient = Patient::new();
    patient.use_watches(900);
    let limit = patient.system.join(WATCHES);
    let outcome = agree_after(&patient, || {
        fs::write(&limit, "2000000\n").expect("file written");
    });
    let words = words(&outcome.stdout).join(" ");
    let expected =
        "the fix failed: the limit is set to 2,000,000 by now, so it wasn't changed";
    assert!(words.contains(expected), "{words}");
    assert_eq!(fs::read_to_string(&limit).expect("file read"), "2000000\n");
    assert!(!patient.system.join(WATCHES_FILE).exists());
}

const SUDO: &str = "#!/bin/sh\necho \"$@\" >> \"$HOME/sudo\"\n[ $1 = tee ] && /bin/cat >> \"$HOME/sudo\"\nexit 0\n";

#[test]
fn sudo_only_runs_after_a_yes_to_this_question() {
    if geteuid().is_root() {
        println!("skipped: the superuser needs no sudo");
        return;
    }
    let patient = Patient::new();
    patient.use_watches(900);
    fs::write(patient.bin.join("sudo"), SUDO).expect("file written");
    set_mode(&patient.bin.join("sudo"), 0o700);
    set_mode(&patient.system.join(WATCHES), 0o444);
    let log = patient.dir.path().join("sudo");
    let command = "sudo sysctl -p /etc/sysctl.d/99-watchy-max_user_watches.conf";

    let agreed = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(agreed.code, Some(1), "{}", agreed.stdout);
    assert!(agreed.stdout.contains("an administrator has to run:"), "{}", agreed.stdout);
    let declined = Outcome::with_answers(&mut patient.doctor(&["--fix"]), "n\n");
    assert!(declined.stdout.contains(command), "{}", declined.stdout);
    assert!(!log.exists(), "sudo didn't run");

    let ran = Outcome::with_answers(&mut patient.doctor(&["--fix"]), "yes\n");
    let expected = "tee /etc/sysctl.d/99-watchy-max_user_watches.conf\n\
                    fs.inotify.max_user_watches=1048576\n\
                    sysctl -p /etc/sysctl.d/99-watchy-max_user_watches.conf\n";
    assert_eq!(fs::read_to_string(&log).expect("sudo ran"), expected);
    let no_effect = "the change was made, but didn't help";
    assert!(ran.stdout.contains(no_effect), "this sudo does nothing: {}", ran.stdout);
    assert_eq!(ran.code, Some(1));
}

#[test]
fn a_limit_that_stays_too_low_isnt_fixed() {
    if geteuid().is_root() {
        println!("skipped: the superuser needs no sudo");
        return;
    }
    let patient = Patient::new();
    patient.use_watches(900);
    let system = patient.system.path.display();
    let sudo = format!("#!/bin/sh\n[ $1 = sysctl ] || /bin/cat > \"{system}$2\"\n");
    fs::write(patient.bin.join("sudo"), sudo).expect("file written");
    set_mode(&patient.bin.join("sudo"), 0o700);
    set_mode(&patient.system.join(WATCHES), 0o444);
    let ran = Outcome::with_answers(&mut patient.doctor(&["--fix"]), "yes\n");
    let written = fs::read_to_string(patient.system.join(WATCHES_FILE));
    assert_eq!(written.expect("file read"), "fs.inotify.max_user_watches=1048576\n");
    let no_effect = "the change was made, but didn't help";
    assert!(ran.stdout.contains(no_effect), "the limit is the same: {}", ran.stdout);
    assert_eq!(ran.code, Some(1));
}

#[test]
fn a_container_leaves_the_limits_to_its_host() {
    let patient = Patient::new();
    patient.use_watches(900);
    fs::create_dir(patient.system.join("run")).expect("directory created");
    fs::write(patient.system.join("run/.containerenv"), "").expect("file written");
    let outcome = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert!(outcome.stdout.contains("This is a limit of the host"), "{}", outcome.stdout);
    assert!(outcome.stdout.contains("nothing that watchy can fix"), "{}", outcome.stdout);
    assert!(!patient.system.join(WATCHES_FILE).exists());
}

#[test]
fn a_daemon_that_doesnt_answer_doesnt_hold_up_the_doctor() {
    let patient = Patient::new();
    create_state_dir(patient.dir.path());
    let _listener =
        UnixListener::bind(socket(patient.dir.path())).expect("socket created");
    // <llm-prose>
    // We omit `--test-system-root` so `doctor` uses its real limits. The other checks
    // then inspect this machine, so we check only `daemon`.
    // </llm-prose>
    let outcome = Outcome::of(patient.watchy().args(["doctor", "--json"]));
    assert_eq!(outcome.check("daemon")["result"], json!("problem"), "{}", outcome.stdout);
}

fn other_build() -> Vec<u8> {
    let mut contents = fs::read(BINARY).expect("the program can be read");
    contents.push(0);
    contents
}

#[test]
fn doctor_runs_no_other_program_to_find_out_what_it_is() {
    let patient = Patient::new();
    let watchman = patient.bin.join("watchman");
    let script = format!("#!/bin/sh\n: > {}/ran\n", patient.dir.path().display());
    for (contents, expected) in [
        (other_build(), found("watchman", "warning")),
        (b"\x7fELF get-sockname".to_vec(), found("watchman", "note")),
        (b"\x7fELF something else".to_vec(), found("watchman", "note")),
        (script.into_bytes(), found("watchman", "note")),
        (Vec::new(), found("watchman", "note")),
    ] {
        fs::remove_file(&watchman).expect("file removed");
        fs::write(&watchman, contents).expect("file written");
        set_mode(&watchman, 0o700);
        let before = patient.files();
        assert_eq!(troubles(&patient), expected);
        assert!(patient.files() == before, "doctor only reads");
    }
    fs::remove_file(&watchman).expect("file removed");
    assert_eq!(troubles(&patient), found("watchman", "note"));
}

#[test]
fn a_watchman_that_is_the_other_watchy_is_only_reported_once() {
    let patient = Patient::new();
    let watchy = patient.bin.join("watchy");
    fs::remove_file(&watchy).expect("file removed");
    fs::write(&watchy, other_build()).expect("file written");
    set_mode(&watchy, 0o700);
    fs::remove_file(patient.bin.join("watchman")).expect("file removed");
    symlink("watchy", patient.bin.join("watchman")).expect("symlink created");
    assert_eq!(troubles(&patient), found("programs", "warning"));
    let text = Outcome::of(&mut patient.doctor(&[])).stdout;
    assert!(words(&text).join(" ").contains("are different builds"), "{text}");
}

#[test]
fn a_wrapper_script_is_no_problem() {
    let patient = Patient::new();
    let watchy = patient.bin.join("watchy");
    fs::remove_file(&watchy).expect("file removed");
    fs::write(&watchy, format!("#!/bin/sh\nexec {BINARY} \"$@\"\n"))
        .expect("file written");
    set_mode(&watchy, 0o700);
    assert_eq!(troubles(&patient), found("programs", "note"));
}

#[test]
fn a_daemon_with_its_own_socket_is_only_information() {
    let patient = Patient::new();
    let other = Daemon::start();
    let id = other.child.id();
    patient.show_process(id);
    assert_eq!(troubles(&patient), found("other_daemons", "note"));
    let fixed = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(fixed.code, Some(0), "{}", fixed.stdout);
    let note = Outcome::of(&mut patient.doctor(&["--json"])).check("other_daemons");
    assert_eq!(note["subject"], json!({"directory": null, "process_id": id}));
    let line = format!("watchy --socket {} stop", socket(other.dir.path()).display());
    assert_eq!(note["fix"]["commands"], json!([{"line": line}]));
    other.connect().send(&json!(["version"]));
}

fn start_otherwise(patient: &Patient) -> Child {
    create_state_dir(patient.dir.path());
    let mut daemon = patient.watchy();
    daemon.args(["daemon", "--statefile"]).arg(patient.dir.path().join("mine"));
    let daemon = daemon.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let daemon = daemon.expect("daemon started");
    wait_until(RECEIVE_TIMEOUT, "the daemon answers", || {
        let answer = patient.watchy().args(["--json", "daemon-status"]).output();
        answer.expect("command ran").status.success()
    });
    daemon
}

#[test]
fn a_daemon_with_other_options_isnt_restarted() {
    let patient = Patient::new();
    let mut daemon = start_otherwise(&patient);
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    write_config(patient.dir.path(), "settle = '30ms'");
    let outcome = Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(outcome.code, Some(1), "{}", outcome.stdout);
    let words = words(&outcome.stdout).join(" ");
    assert!(words.contains("in the way that it was started"), "{words}");
    assert_eq!(daemon_id(&patient), json!(daemon.id()));
    output(patient.watchy().arg("stop"));
    daemon.wait().expect("the process is a child");
}

#[test]
fn a_directory_in_the_json_is_the_same_as_in_list() {
    let patient = Patient::new();
    let dir = temp_root();
    let root = dir.join("a`b");
    fs::create_dir(&root).expect("directory created");
    fs::write(root.join(".watchmanconfig"), r#"{"x`. Run `evil": 1}"#)
        .expect("file written");
    output(patient.watchy().arg("watch").arg(&root));
    let settings =
        Outcome::of(&mut patient.doctor(&["--json"])).check("project_settings");
    assert_eq!(settings["subject"]["directory"], json!(root));
    let what = settings["what"].as_str().expect("it is a text");
    assert!(!what.contains("x`. Run `evil"), "it isn't our advice: {what}");
}

#[test]
fn verbose_lists_what_is_fine() {
    let patient = Patient::new();
    let text = Outcome::of(&mut patient.doctor(&["--verbose"])).stdout;
    assert!(text.lines().count() > 8 && text.contains("Saved watches: "), "{text}");
}

#[test]
fn the_daemons_files_are_checked() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    output(patient.watchy().arg("stop"));
    assert_eq!(troubles(&patient), []);
    let state_dir = state_dir(patient.dir.path());

    set_mode(&state_dir, 0o755);
    assert_eq!(troubles(&patient), found("state_directory", "warning"));
    Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(troubles(&patient), []);
    set_mode(&state_dir, 0o777);
    assert_eq!(troubles(&patient), found("state_directory", "problem"));
    Outcome::of(&mut patient.doctor(&["--fix", "--yes"]));
    assert_eq!(
        troubles(&patient),
        found("state_directory", "problem"),
        "it's for the user"
    );
    set_mode(&state_dir, 0o700);

    let state = state_dir.join("state");
    let saved = fs::read(&state).expect("file read");
    fs::write(&state, &saved[..saved.len() - 1]).expect("file written");
    let both = [
        ("saved_watches".to_owned(), "problem".to_owned()),
        ("directories".to_owned(), "unknown".to_owned()),
    ];
    assert_eq!(troubles(&patient), both);
    fs::write(&state, saved).expect("file written");

    fs::remove_dir(&root.path).expect("directory removed");
    assert_eq!(troubles(&patient), found("directories", "problem"));
    fs::create_dir(&root.path).expect("directory created");
}

#[test]
fn a_project_is_checked_with_and_without_a_daemon() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let config = root.join(".watchmanconfig");
    let write = |text: &str| fs::write(&config, text).expect("file written");
    write(r#"{"settle": 30}"#);
    assert_eq!(
        troubles(&patient),
        found("project_settings", "warning"),
        "it has changed"
    );
    write("{");
    assert_eq!(troubles(&patient), found("project_settings", "problem"));
    output(patient.watchy().arg("stop"));
    for (text, result) in [
        ("{", "problem"),
        (r#"{"settle": "x"}"#, "problem"),
        (r#"{"ignore_dirs": [""]}"#, "warning"),
        (r#"{"ignore-dirs": ["x"]}"#, "note"),
    ] {
        write(text);
        assert_eq!(troubles(&patient), found("project_settings", result), "{text}");
    }
    write(r#"{"settle": 30}"#);
    assert_eq!(troubles(&patient), []);
}

#[test]
fn questions_need_text() {
    let patient = Patient::new();
    for args in [&["--yes"][..], &["--fix", "--json"]] {
        let outcome = Outcome::of(&mut patient.doctor(args));
        assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(2), ""), "{args:?}");
        assert!(outcome.stderr.contains("--fix"), "{}", outcome.stderr);
    }
}

pub fn doctor_for_terminal(command: &mut Command, system: &Path) {
    for directory in ["etc/sysctl.d", "proc/sys/fs/inotify"] {
        fs::create_dir_all(system.join(directory)).expect("directories created");
    }
    command.arg("doctor").arg("--test-system-root").arg(system).env("PATH", "/none");
}
