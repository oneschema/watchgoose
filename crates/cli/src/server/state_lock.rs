// SPDX-License-Identifier: MPL-2.0

use super::ServerError;
use crate::{
    lock::{DaemonLock, LockError},
    paths::Paths,
    registry::{StateFile, StateLock},
    system::lock_path,
};
use std::{
    thread,
    time::{Duration, Instant},
};

const STATE_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const STATE_LOCK_RETRY: Duration = Duration::from_millis(10);

// <llm-prose>
/// Two error cases get special handling:
///
/// - On `LockError::Held`, we retry briefly because a daemon that is shutting down
///   releases its locks one after another.
/// - On any other error, the daemon still starts. Each save tries to acquire the lock
///   again, and clients hear about the error.
// </llm-prose>
pub(super) fn lock_state_file(
    paths: &Paths,
    lock: &DaemonLock,
) -> Result<StateLock, ServerError> {
    let path = StateFile::lock_path(&paths.state_file);
    if path == lock_path(paths) {
        return Ok(StateLock::OfDaemon(lock.own_file().clone()));
    }
    let deadline = Instant::now() + STATE_LOCK_TIMEOUT;
    loop {
        match DaemonLock::acquire(&path) {
            Ok(lock) => return Ok(StateLock::Own(lock)),
            Err(LockError::Held { .. }) if Instant::now() < deadline => {
                thread::sleep(STATE_LOCK_RETRY);
            }
            Err(LockError::Held { owner, .. }) => {
                let path = paths.state_file.clone();
                return Err(ServerError::StateFileInUse { path, owner });
            }
            Err(_) => return Ok(StateLock::Missing),
        }
    }
}
