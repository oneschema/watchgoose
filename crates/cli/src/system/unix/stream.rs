// SPDX-License-Identifier: MPL-2.0

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    io,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    thread,
    time::Instant,
};
use watchgoose_sys::socket::{PATIENCE, RETRY, is_busy};

pub type Stream = tokio::net::UnixStream;
pub type ToolStream = UnixStream;

pub fn connect(address: &Path) -> io::Result<ToolStream> {
    let give_up = Instant::now() + PATIENCE;
    loop {
        match UnixStream::connect(address) {
            Err(error) if is_busy(&error, address, give_up) => thread::sleep(RETRY),
            opened => return opened,
        }
    }
}

// <llm-prose>
/// Returns `true` if the client has closed the connection.
///
/// A client that shut down only its write side hasn't left (`nc -N` does this after
/// sending input, then waits for the answer). We treat `POLLHUP` as meaning the client
/// has left, so `poll` must not report it while the client can still read:
///
/// - Linux and illumos report `POLLHUP` only once both directions are closed.
/// - macOS reports it once any direction in the flags is closed, so we pass only
///   `PollFlags::OUT`, for the direction we write to.
// </llm-prose>
pub fn has_left<F: AsFd>(stream: &F) -> bool {
    let mut fds = [PollFd::new(stream, PollFlags::OUT)];
    let at_once = Timespec { tv_sec: 0, tv_nsec: 0 };
    poll(&mut fds, Some(&at_once)).is_ok() && fds[0].revents().contains(PollFlags::HUP)
}

// <llm-prose>
/// There is nothing to wait for, because the kernel already has what we wrote.
// </llm-prose>
pub async fn finish(_stream: &Stream) {}

#[cfg(test)]
pub async fn pair() -> (Stream, tokio::net::UnixStream) {
    Stream::pair().expect("sockets created")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::Shutdown};

    #[test]
    fn only_a_client_that_is_gone_has_left() {
        let (stream, mut client) = UnixStream::pair().expect("sockets created");
        assert!(!has_left(&stream));
        client.write_all(b"[]\n").expect("request sent");
        assert!(!has_left(&stream));
        client.shutdown(Shutdown::Write).expect("one direction closed");
        assert!(!has_left(&stream), "the client can still read the response");
        drop(client);
        assert!(has_left(&stream));
    }
}
