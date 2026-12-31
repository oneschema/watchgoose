// SPDX-License-Identifier: MPL-2.0

use rustix::{
    fd::OwnedFd,
    io::{ioctl_fionbio, read},
};
use std::{
    io::{self, PipeWriter, Write, pipe},
    sync::Arc,
};

// <llm-prose>
/// Lets the FSEvents callback wake the root's task.
///
/// Because the task can't wait on the callback's channel with Tokio, `wake` also writes a
/// byte to a pipe.
// </llm-prose>
#[derive(Debug)]
pub struct Waker {
    writer: PipeWriter,
    // <llm-prose>
    // This keeps the pipe's read end open after `WakeReceiver` is dropped (it is never
    // read). Otherwise `wake` would raise `SIGPIPE`, which kills the process by default.
    // </llm-prose>
    _reader: Arc<OwnedFd>,
}

impl Waker {
    pub fn new() -> io::Result<(Self, WakeReceiver)> {
        let (reader, writer) = pipe()?;
        ioctl_fionbio(&reader, true)?;
        ioctl_fionbio(&writer, true)?;
        let reader = Arc::new(OwnedFd::from(reader));
        Ok((Self { writer, _reader: reader.clone() }, WakeReceiver { reader }))
    }

    pub fn wake(&self) {
        // <llm-prose>
        // This fails if the pipe is full, and the pipe is already readable then.
        // </llm-prose>
        let _ = (&self.writer).write(b"x");
    }
}

#[derive(Debug)]
pub struct WakeReceiver {
    reader: Arc<OwnedFd>,
}

impl WakeReceiver {
    pub fn fd(&self) -> &Arc<OwnedFd> {
        &self.reader
    }

    // <llm-prose>
    /// Drains the pipe.
    ///
    /// Call this _before_ you check for new work. If you cleared the pipe after the
    /// check, you could consume the byte for work that the check missed. The other thread
    /// has to make its work available before it calls `wake`.
    // </llm-prose>
    pub fn clear(&self) {
        let mut buffer = [0; 64];
        while read(&self.reader, &mut buffer).is_ok_and(|count| count > 0) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waking_without_a_receiver_is_not_a_broken_pipe() {
        let (waker, receiver) = Waker::new().expect("pipe created");
        drop(receiver);
        // <llm-prose>
        // `wake` ignores errors, so we write to the pipe directly.
        // </llm-prose>
        let written = (&waker.writer).write(b"x").expect("the pipe can be written to");
        assert_eq!(written, 1);
    }
}
