// SPDX-License-Identifier: MPL-2.0

use nix::sys::signal::{SigSet, Signal};
use std::io;
use tokio::{
    select,
    signal::unix::{Signal as SignalStream, SignalKind, signal},
};

// <llm-prose>
/// Unblocks `SIGCHLD`, which the parent process may have blocked, so triggers can detect
/// when their commands exit.
///
/// Call this before starting the Tokio runtime, because Tokio's threads inherit this
/// thread's signal mask.
// </llm-prose>
pub fn prepare_signals() -> io::Result<()> {
    SigSet::from(Signal::SIGCHLD).thread_unblock().map_err(io::Error::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    Hangup,
    Interrupt,
    Terminate,
}

#[derive(Debug)]
pub struct StopSignals {
    hangup: SignalStream,
    interrupt: SignalStream,
    terminate: SignalStream,
}

impl StopSignals {
    // <llm-prose>
    /// Registers handlers for `SIGHUP`, `SIGINT`, and `SIGTERM` so they no longer
    /// terminate the process.
    ///
    /// `register` also unblocks those signals on the thread that calls it in case the
    /// parent process blocked them, and the process receives them only while that thread
    /// is running. `receive` also returns for signals that arrived before it was called.
    // </llm-prose>
    pub fn register() -> io::Result<Self> {
        let signals = Self {
            hangup: signal(SignalKind::hangup())?,
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        };
        let stop = [Signal::SIGHUP, Signal::SIGINT, Signal::SIGTERM];
        SigSet::from_iter(stop).thread_unblock()?;
        Ok(signals)
    }

    pub async fn receive(&mut self) -> StopSignal {
        select! {
            _ = self.hangup.recv() => StopSignal::Hangup,
            _ = self.interrupt.recv() => StopSignal::Interrupt,
            _ = self.terminate.recv() => StopSignal::Terminate,
        }
    }
}
