// SPDX-License-Identifier: MPL-2.0

use super::own_build;
use crate::harness::{terminal::words, *};
use serde_json::{Value, json};
use std::{
    io::{BufReader, Write},
    os::unix::net::UnixListener,
    path::PathBuf,
    thread,
};
use watchgoose_types::version::ProtocolVersion;

fn run_with_strange_daemon(name: &str, answers: &[String]) -> (PathBuf, Outcome) {
    let dir = ToolDir::new();
    let socket = dir.path().join("strange");
    let listener = UnixListener::bind(&socket).expect("socket created");
    let mut command = watchgoose(dir.path());
    command.arg("--socket").arg(&socket).arg(name);
    let outcome = thread::scope(|scope| {
        let tool = scope.spawn(|| Outcome::of(&mut command));
        let (mut stream, _) = listener.accept().expect("the tool connects");
        let mut requests = BufReader::new(stream.try_clone().expect("descriptor cloned"));
        for answer in answers {
            read_message(&mut requests).expect("there is a request");
            writeln!(stream, "{answer}").expect("answer sent");
        }
        tool.join().expect("the tool ends")
    });
    (socket, outcome)
}

fn ask_strange_daemon(answers: &[String]) -> StrangeDaemon {
    let (socket, outcome) = run_with_strange_daemon("root-status", answers);
    let Outcome { code, stdout, stderr: error } = outcome;
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{error}");
    let shown = socket.display();
    let restart = format!(
        "run `watchgoose --socket {shown} stop`, and then `watchgoose --socket {shown} start`"
    );
    StrangeDaemon { says_to_restart: error.contains(&restart), error }
}

struct StrangeDaemon {
    error: String,
    says_to_restart: bool,
}

fn unknown_hello() -> String {
    json!({"version": "2026.12.14.00", "error": "unknown command watchgoose-hello"})
        .to_string()
}

#[test]
fn an_error_after_the_hello_doesnt_mean_that_the_daemon_is_old() {
    let (socket, Outcome { stderr, .. }) =
        run_with_strange_daemon("root-status", &[unknown_hello()]);
    let expected = format!(
        "can't use the daemon on {}: the program that listens there responded, but it doesn't know \
         watchgoose's protocol. It said: unknown command watchgoose-hello. Check which program it is\n",
        socket.display()
    );
    assert!(stderr.ends_with(&expected), "{stderr}");
    assert!(!stderr.contains("watchgoose --socket"), "{stderr}");

    let answer = json!({"version": "2026.12.14.00", "error": "can't look at /: no"});
    let StrangeDaemon { error, says_to_restart } =
        ask_strange_daemon(&[answer.to_string()]);
    assert!(error.contains("error: can't look at /: no\n"), "{error}");
    assert!(!says_to_restart, "{error}");
}

#[test]
fn the_doctor_doesnt_want_to_restart_another_program() {
    let (_, Outcome { code, stdout, .. }) =
        run_with_strange_daemon("doctor", &[unknown_hello()]);
    assert_eq!(code, Some(1), "{stdout}");
    let words = words(&stdout).join(" ");
    let expected = "A program that listens on ~/strange responded, but it doesn't know \
                    watchgoose's protocol. It said: unknown command watchgoose-hello. \
                    Programs that use watchgoose get no responses, or have to look at \
                    all files themselves. → Check which program listens there.";
    assert!(words.contains(expected), "{stdout}");
}

#[test]
fn the_doctor_shows_an_error_of_the_daemon() {
    let answers = [
        hello_with(json!(ProtocolVersion::LATEST.fingerprint())),
        json!({"error": "the registry has stopped"}).to_string(),
    ];
    let (_, Outcome { code, stdout, .. }) = run_with_strange_daemon("doctor", &answers);
    assert_eq!(code, Some(1), "{stdout}");
    let words = words(&stdout).join(" ");
    let expected = "doesn't respond as it should: the registry has stopped.";
    assert!(words.contains(expected), "{stdout}");
}

fn hello_with(fingerprint: Value) -> String {
    let answer = json!({
        "protocol_versions": ProtocolVersion::ALL, "daemon_version": "7.8.9", "instance_id": "0",
        "fingerprint": fingerprint, "root_directory": null,
    });
    answer.to_string()
}

#[test]
fn another_development_build_is_recognized() {
    let ours = json!(ProtocolVersion::LATEST.fingerprint());
    for fingerprint in [json!("another one"), Value::Null] {
        if fingerprint == ours {
            continue;
        }
        let StrangeDaemon { error, says_to_restart } =
            ask_strange_daemon(&[hello_with(fingerprint)]);
        assert!(!says_to_restart, "{error}");
        assert!(error.contains("is another development build of watchgoose"), "{error}");
        assert!(
            error.contains("Before you restart the daemon, run `watchgoose --socket ")
        );
        assert!(error.contains(" doctor`"), "{error}");
        assert!(error.contains("\nThe daemon is 7.8.9"), "{error}");
        let program = format!("\nThis program is {}", own_build());
        assert!(error.contains(&program), "{error}");
    }
}

#[test]
fn an_answer_that_cant_be_read_says_what_to_do() {
    let ours = json!(ProtocolVersion::LATEST.fingerprint());
    let latest = ProtocolVersion::LATEST.0;
    let status = |version: u32| {
        json!({"path": "/", "state": "of_the_future", "protocol_version": version})
            .to_string()
    };
    for (answers, daemon, last) in [
        (vec!["no JSON".to_owned()], "an unknown version", "invalid json"),
        (vec!["[1]".to_owned()], "an unknown version", "isn't an object"),
        (vec!["{}".to_owned()], "an unknown version", "protocol_versions"),
        (
            vec![hello_with(ours.clone()), status(latest)],
            "watchgoose 7.8.9",
            "of_the_future",
        ),
        (
            vec![hello_with(ours), status(latest + 1)],
            "watchgoose 7.8.9",
            "another version of the",
        ),
    ] {
        let StrangeDaemon { error, says_to_restart } = ask_strange_daemon(&answers);
        assert!(says_to_restart, "{error}");
        assert!(error.contains("doesn't understand the daemon's response"), "{error}");
        assert!(error.contains(&format!("The daemon is {daemon}, and")), "{error}");
        let last_line = error.lines().last().expect("there is an error");
        assert!(last_line.starts_with("The error is: "), "{error}");
        assert!(last_line.contains(last), "{error}");
    }
}
