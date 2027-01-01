// SPDX-License-Identifier: MPL-2.0

#[cfg(not(target_os = "linux"))]
use super::Stream;
use crate::peer::{Client, Peer};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use nix::unistd::Uid;
#[cfg(target_os = "macos")]
use nix::unistd::getpeereid;
#[cfg(target_os = "linux")]
use nix::{
    libc::pid_t,
    sys::socket::{getsockopt, sockopt::PeerCredentials},
};
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use watchgoose_types::units::ProcessId;

#[cfg(target_os = "linux")]
pub fn peer_of<S: AsFd>(stream: &S) -> io::Result<Peer> {
    let credentials = getsockopt(stream, PeerCredentials)?;
    let uid = Uid::from_raw(credentials.uid());
    Ok(Peer { client: client_for(uid), pid: visible_process(credentials.pid()) })
}

#[cfg(target_os = "macos")]
pub fn peer_of(stream: &Stream) -> io::Result<Peer> {
    let (uid, _gid) = getpeereid(stream)?;
    Ok(Peer { client: client_for(uid), pid: None })
}

// <llm-prose>
/// We have no safe way to identify the connecting user here, so every client counts as
/// the owner. The socket's permissions keep other users out.
// </llm-prose>
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn peer_of(_stream: &Stream) -> io::Result<Peer> {
    Ok(Peer { client: Client::Owner, pid: None })
}

// <llm-prose>
/// The kernel reports PID 0 when the daemon can't see the client's process, such as when
/// the daemon runs in a container and the client outside it.
// </llm-prose>
#[cfg(target_os = "linux")]
fn visible_process(pid: pid_t) -> Option<ProcessId> {
    u32::try_from(pid).ok().filter(|pid| *pid > 0).map(ProcessId)
}

// <llm-prose>
/// The superuser can do anything that the owner can anyway.
// </llm-prose>
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn client_for(uid: Uid) -> Client {
    if uid == Uid::effective() || uid.is_root() {
        Client::Owner
    } else {
        Client::OtherUser
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_cant_be_seen_is_unknown() {
        assert_eq!(visible_process(0), None);
        assert_eq!(visible_process(-1), None);
        assert_eq!(visible_process(7), Some(ProcessId(7)));
    }
}
