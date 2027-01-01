// SPDX-License-Identifier: MPL-2.0

use std::io;
use watchgoose_types::units::ProcessId;

// <llm-prose>
/// A daemon that was told to stop.
///
/// This does nothing on Unix because the daemon's lock is next to its socket, so a
/// command always finds it.
// </llm-prose>
#[derive(Debug)]
pub struct StoppingProcess;

impl StoppingProcess {
    pub fn open(_: ProcessId) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn has_ended(&self) -> io::Result<bool> {
        Ok(true)
    }
}
