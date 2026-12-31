// SPDX-License-Identifier: MPL-2.0

use crate::{connect_error::ConnectError, wire::Wire};
use serde::Deserialize;
use std::{path::PathBuf, process::Stdio};
use tokio::process::Command;
use watchy_types::paths::PathBytes;

// <llm-prose>
/// Whether [`Watchy::connect_with`](crate::Watchy::connect_with) starts a daemon if
/// none is running.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartDaemon {
    // <llm-prose>
    /// Start a daemon if none is running.
    // </llm-prose>
    #[default]
    IfNeeded,
    // <llm-prose>
    /// Fail with [`ConnectError::NotRunning`] if none is running.
    // </llm-prose>
    Never,
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug)]
pub(super) enum FindSocket {
    Only,
    AndStartDaemon,
}

impl FindSocket {
    pub(super) async fn run(self) -> Result<PathBuf, ConnectError> {
        let mut command = Command::new("watchy");
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let name = match self {
            Self::Only => "socket",
            Self::AndStartDaemon => "start",
        };
        command.args([name, "--json"]).stdin(Stdio::null()).kill_on_drop(true);
        let output = command.output().await;
        let output = output
            .map_err(|error| ConnectError::NoProgram { reason: error.to_string() })?;
        if output.status.success() {
            socket_in(&output.stdout)
        } else {
            Err(reason_in(&output.stderr))
        }
        .map_err(|reason| ConnectError::ProgramFailed { reason })
    }
}

#[derive(Deserialize)]
struct Found {
    socket: PathBytes,
}

#[derive(Deserialize)]
struct Failed {
    error: String,
}

fn socket_in(stdout: &[u8]) -> Result<PathBuf, String> {
    let found: Found = serde_json::from_slice(stdout)
        .map_err(|error| format!("its answer can't be read: {error}"))?;
    PathBuf::from_message(found.socket).map_err(|error| error.to_string())
}

// <llm-prose>
/// Warnings and other output can appear on `stderr` before the JSON error.
// </llm-prose>
fn reason_in(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let mut lines = stderr.lines().rev();
    let error = lines.find_map(|line| serde_json::from_str::<Failed>(line).ok());
    error.map_or_else(|| stderr.trim_end().to_owned(), |failed| failed.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_of_the_program_are_understood() {
        assert_eq!(socket_in(br#"{"socket":"/run/sock"}"#), Ok("/run/sock".into()));
        let newer = br#"{"new":{"field":1},"is_new":true,"socket":"/run/sock"}"#;
        assert_eq!(socket_in(newer), Ok("/run/sock".into()));
        for answer in ["usage: watchy", "{}", r#"{"socket":null}"#] {
            let unreadable = socket_in(answer.as_bytes()).expect_err("it has no path");
            assert!(unreadable.contains("can't be read"), "{unreadable}");
        }

        let stderr = "{\"warning\":\"careful\"}\nstarting\n{\"error\":\"from systemctl\"}\n\
                      {\"error\":\"no daemon\"}\n";
        assert_eq!(reason_in(stderr.as_bytes()), "no daemon");
        assert_eq!(reason_in(b"error: no such command\n"), "error: no such command");
    }
}
