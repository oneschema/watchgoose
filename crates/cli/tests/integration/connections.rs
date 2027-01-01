// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Reading and writing a Windows pipe at the same time requires overlapped I/O, so the
//! tests that need that run only on Unix.
// </llm-prose>

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    thread,
};
#[cfg(unix)]
use std::{
    io::{BufRead, Read},
    net::Shutdown,
    path::Path,
    thread::JoinHandle,
};

// <llm-prose>
/// The daemon stops reading from a client that isn't reading its answers, so sending all
/// requests before reading could deadlock.
// </llm-prose>
#[cfg(unix)]
fn send_on_a_thread(client: &Client, root: &Path, rounds: usize) -> JoinHandle<()> {
    let requests: String = (0..rounds)
        .map(|number| json!(["log", "debug", number.to_string()]))
        .flat_map(|log| [log, json!(["clock", root]), json!(["get-pid"])])
        .map(|request| request.to_string() + "\n")
        .collect();
    let stream = client.stream.get_ref().try_clone();
    let mut stream = stream.expect("the socket can be shared");
    thread::spawn(move || {
        stream.write_all(requests.as_bytes()).expect("requests sent");
    })
}

#[cfg(unix)]
fn receive_answers(client: &mut Client, rounds: usize) {
    for _ in 0..rounds {
        for field in ["logged", "clock", "pid"] {
            let answer = client.receive();
            assert!(answer.get(field).is_some(), "{answer}");
        }
    }
}

#[cfg(unix)]
#[test]
fn requests_that_are_sent_together_are_answered_in_order() {
    let (daemon, _client, root) = start_watching();
    let mut client = daemon.connect();
    let sending = send_on_a_thread(&client, &root, 500);
    receive_answers(&mut client, 500);
    sending.join().expect("no panic");
}

// <llm-prose>
// `ROUNDS` is large enough to fill the socket buffers, so the sending thread can't finish
// until the test reads answers.
// </llm-prose>
#[cfg(unix)]
#[test]
fn a_client_that_reads_no_answers_only_holds_up_itself() {
    const ROUNDS: usize = 10_000;
    let (daemon, mut client, root) = start_watching();
    let mut not_reading = daemon.connect();
    let sending = send_on_a_thread(&not_reading, &root, ROUNDS);
    let start = not_reading.stream.fill_buf().expect("the first answer arrives");
    assert_ne!(start, b"");
    for number in 0..100 {
        let name = FileName(number.to_string());
        fs::write(root.join(&name.0), "").expect("file written");
        let answer = client.query(&root, &json!({"fields": ["name"]}));
        assert!(names(&answer).contains(&name), "{answer}");
    }
    assert!(!sending.is_finished(), "the daemon doesn't read all requests");
    receive_answers(&mut not_reading, ROUNDS);
    sending.join().expect("no panic");
}

// <llm-prose>
// Writing files mid-request makes the daemon send subscription messages between request
// bytes, and it mustn't lose the bytes already received.
// </llm-prose>
#[test]
fn a_request_can_arrive_in_pieces() {
    let (daemon, mut client, root) = start_watching();
    client.subscribe(&root, "s", &json!({"fields": ["name"]}));
    let request = json!(["log", "debug", "text"]).to_string() + "\n";
    for (index, byte) in request.bytes().enumerate() {
        client.stream.get_mut().write_all(&[byte]).expect("piece sent");
        if index % 8 == 0 {
            let name = index.to_string();
            fs::write(root.join(&name), "").expect("file written");
            client.wait_for_file(&name);
        }
    }
    let mut answer = client.receive();
    // <llm-prose>
    // On macOS and illumos, a file can be reported a second time.
    // </llm-prose>
    while answer.get("files").is_some() {
        answer = client.receive();
    }
    assert_eq!(answer["logged"], json!(true), "{answer}");
    drop(daemon);
}

#[test]
fn a_query_ends_when_its_client_leaves() {
    let (daemon, _client, root) = start_watching();
    let large = File::create(root.join("large")).expect("file created");
    // <llm-prose>
    // Windows files aren't sparse by default, so this takes disk space there.
    // </llm-prose>
    let len = if cfg!(windows) { 1 << 34 } else { 1 << 40 };
    large.set_len(len).expect("size set");
    let week = 7 * 24 * 60 * 60 * 1000_u64;
    for query in [
        json!({"settle_period": week, "settle_timeout": week}),
        json!({"expression": ["name", "large"], "fields": ["content.sha1hex"]}),
    ] {
        let mut log = daemon.connect();
        let answer = log.send(&json!(["log-level", "debug"]));
        assert_eq!(answer["log_level"], json!("debug"), "{answer}");
        let mut leaving = daemon.connect();
        let request = json!(["query", root, query]).to_string() + "\n";
        leaving.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
        log.wait_for_command("query");
        drop(leaving);
        wait_for_log(&mut log, "the client has left");
    }
}

// <llm-prose>
// `nc -N` shuts down the write side after a request. Because the daemon checks about once
// a second whether the client has left, `settle_period` is longer than that.
// </llm-prose>
#[cfg(unix)]
#[test]
fn a_client_that_only_stops_sending_gets_its_answer() {
    let (daemon, _client, root) = start_watching();
    let mut client = daemon.connect();
    let query = json!({"settle_period": 2_500, "settle_timeout": 60_000});
    let requests = format!("{}\n[\"version\"]\n", json!(["query", root, query]));
    client.stream.get_mut().write_all(requests.as_bytes()).expect("requests sent");
    client.stream.get_mut().shutdown(Shutdown::Write).expect("the connection is open");
    let answer = client.receive();
    assert!(answer["files"].is_array(), "{answer}");
    let answer = client.receive();
    assert!(answer["version"].is_string(), "{answer}");
    let mut rest = String::new();
    client.stream.read_to_string(&mut rest).expect("the connection was closed");
    assert_eq!(rest, "");
}

// <llm-prose>
// Because `output` reads until every writer closes the pipe, this test also shows that
// the daemon didn't inherit the pipe.
// </llm-prose>
#[test]
fn many_starts_at_once_share_one_daemon() {
    let dir = ToolDir::new();
    let pids: BTreeSet<u64> = thread::scope(|scope| {
        let clients: Vec<_> = (0..16)
            .map(|_| {
                scope.spawn(|| {
                    output(watchgoose(dir.path()).arg("start"));
                    daemon_pid(dir.path())
                })
            })
            .collect();
        clients.into_iter().map(|c| c.join().expect("client finished")).collect()
    });
    assert_eq!(pids.len(), 1, "{pids:?}");
    // <llm-prose>
    // A daemon can answer `shutdown-server` before exiting. Operating systems reuse
    // process IDs (quickly on Windows), so we tell daemons apart by their clock prefixes,
    // which include the process ID and start time.
    // </llm-prose>
    let root = temp_root();
    let clock = || {
        output(watchgoose(dir.path()).arg("start"));
        output(command(dir.path()).arg("watch").arg(&*root));
        let answer = output(command(dir.path()).arg("clock").arg(&*root)).stdout;
        let answer: Value = serde_json::from_slice(&answer).expect("it is JSON");
        let clock = answer["clock"].as_str().expect("the clock is a string");
        clock.rsplit_once(':').expect("the tick is last").0.to_owned()
    };
    let mut seen = BTreeSet::from([clock()]);
    for _ in 0..5 {
        output(command(dir.path()).arg("shutdown-server"));
        assert!(seen.insert(clock()), "it is a new daemon");
    }
}
