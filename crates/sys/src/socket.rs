// SPDX-License-Identifier: MPL-2.0

use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

pub const RETRY: Duration = Duration::from_millis(1);
pub const PATIENCE: Duration = Duration::from_secs(1);

// <llm-prose>
/// On Linux, a daemon that is too busy to accept connections returns `WouldBlock`. Other
/// Unix systems return `ConnectionRefused` instead, which is indistinguishable from a
/// stale socket left by a killed daemon, so we stop retrying at `give_up`.
// </llm-prose>
pub fn is_busy(error: &io::Error, socket: &Path, give_up: Instant) -> bool {
    if cfg!(target_os = "linux") {
        return error.kind() == io::ErrorKind::WouldBlock;
    }
    error.kind() == io::ErrorKind::ConnectionRefused
        && Instant::now() < give_up
        && socket.exists()
}
