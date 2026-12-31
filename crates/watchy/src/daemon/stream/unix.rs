// SPDX-License-Identifier: MPL-2.0

use super::Opened;
use rustix::process::geteuid;
use std::{io, path::Path, time::Duration};
use tokio::{
    net::UnixStream,
    time::{Instant, sleep},
};

pub(in crate::daemon) type Stream = UnixStream;

const RETRY: Duration = Duration::from_millis(1);
const PATIENCE: Duration = Duration::from_secs(1);

pub(in crate::daemon) async fn connect(socket: &Path) -> io::Result<Opened> {
    let give_up = Instant::now() + PATIENCE;
    let stream = loop {
        match UnixStream::connect(socket).await {
            Err(error) if is_busy(&error, socket, give_up) => sleep(RETRY).await,
            opened => break opened?,
        }
    };
    let is_ours = stream.peer_cred()?.uid() == geteuid().as_raw();
    Ok(if is_ours {
        Opened::Ours(stream)
    } else {
        Opened::NotOurs { reason: "it belongs to another user".to_owned() }
    })
}

// <llm-prose>
/// On Linux, a daemon that is too busy to accept connections returns `WouldBlock`. Other
/// Unix systems return `ConnectionRefused` instead, which is indistinguishable from a
/// stale socket left by a killed daemon, so we stop retrying at `give_up`.
// </llm-prose>
fn is_busy(error: &io::Error, socket: &Path, give_up: Instant) -> bool {
    if cfg!(target_os = "linux") {
        return error.kind() == io::ErrorKind::WouldBlock;
    }
    error.kind() == io::ErrorKind::ConnectionRefused
        && Instant::now() < give_up
        && socket.exists()
}
