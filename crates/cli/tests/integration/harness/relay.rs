// SPDX-License-Identifier: MPL-2.0

use super::{Daemon, read_message, socket};
use std::{
    io::{self, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::Arc,
    thread,
};
use tempfile::TempDir;

// <llm-prose>
/// Proxies connections to a daemon, calling `pass_on` with each request, its answer, and
/// the waiting client stream.
// </llm-prose>
pub struct Relay {
    pub socket: PathBuf,
    _dir: TempDir,
}

impl Relay {
    pub fn start<F>(daemon: &Daemon, pass_on: F) -> Self
    where
        F: Fn(&[u8], Vec<u8>, &UnixStream) + Send + Sync + 'static,
    {
        let dir = TempDir::new().expect("directory created");
        let relay = dir.path().join("sock");
        let listener = UnixListener::bind(&relay).expect("socket created");
        let daemon = socket(daemon.dir.path());
        let pass_on = Arc::new(pass_on);
        thread::spawn(move || {
            for client in listener.incoming() {
                let client = client.expect("a client has connected");
                let daemon = daemon.clone();
                let pass_on = pass_on.clone();
                thread::spawn(move || {
                    let daemon = UnixStream::connect(daemon);
                    let daemon = daemon.expect("the daemon is listening");
                    run(&client, &daemon, &*pass_on);
                });
            }
        });
        Self { socket: relay, _dir: dir }
    }
}

fn run<F: Fn(&[u8], Vec<u8>, &UnixStream)>(
    mut client: &UnixStream,
    mut daemon: &UnixStream,
    pass_on: &F,
) {
    let mut requests = BufReader::new(client);
    let mut answers = BufReader::new(daemon);
    while let Some(request) = read_message(&mut requests) {
        daemon.write_all(&request).expect("request sent");
        let Some(answer) = read_message(&mut answers) else { return };
        pass_on(&request, answer, client);
        // <llm-prose>
        // The daemon sends another message when the watch ends.
        // </llm-prose>
        if contains(&request, "watchgoose-watch") {
            let _ = io::copy(&mut answers, &mut client);
        }
    }
}

pub fn contains(request: &[u8], name: &str) -> bool {
    request.windows(name.len()).any(|bytes| bytes == name.as_bytes())
}
