// SPDX-License-Identifier: MPL-2.0

use super::Opened;
use rustix::process::geteuid;
use std::{io, path::Path, time::Instant};
use tokio::{net::UnixStream, time::sleep};
use watchgoose_sys::socket::{PATIENCE, RETRY, is_busy};

pub(in crate::daemon) type Stream = UnixStream;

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
