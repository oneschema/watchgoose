// SPDX-License-Identifier: MPL-2.0

use super::{
    SPAWN_TIMEOUT,
    spawn::{kill, wait_until},
};
use crate::system::signal_of;
use std::{
    ffi::OsString,
    io,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

pub fn run_site_spawner(
    spawner: &Path,
    daemon_args: &[OsString],
    deadline: Instant,
) -> Result<(), String> {
    let program = spawner.display();
    let cant_run = |error: io::Error| {
        format!("can't run `{program}`, which `start-daemon-with` names: {error}")
    };
    let mut child = Command::new(spawner)
        .args(daemon_args)
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .stderr(io::stderr())
        .spawn()
        .map_err(cant_run)?;
    let Some(status) = wait_until(&mut child, deadline).map_err(cant_run)? else {
        kill(&mut child);
        return Err(format!(
            "`{program}`, which `start-daemon-with` names, was still running after {} seconds, so \
             it was ended. It has to start the daemon in the background, and then exit",
            SPAWN_TIMEOUT.as_secs()
        ));
    };
    match (status.code(), signal_of(status)) {
        (Some(0), _) => Ok(()),
        (Some(code), _) => Err(format!(
            "{program}: exited with status {code}\n{program}: failed to start"
        )),
        (None, signal) => Err(format!(
            "{program}: signaled with {}\n{program}: failed to start",
            signal.unwrap_or_default()
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt,
        time::Duration,
    };
    use tempfile::tempdir;

    const PATIENCE: Duration = Duration::from_secs(60);

    #[test]
    fn a_site_spawner_that_doesnt_exit_is_ended() {
        let dir = tempdir().expect("directory created");
        let spawner = dir.path().join("spawner");
        fs::write(&spawner, "#!/bin/sh\nexec sleep 1000\n").expect("file written");
        fs::set_permissions(&spawner, Permissions::from_mode(0o700)).expect("mode set");
        let deadline = Instant::now() + Duration::from_millis(100);
        let error = run_site_spawner(&spawner, &[], deadline).expect_err("it hangs");
        assert!(error.contains("was still running after 20 seconds"), "{error}");
        assert!(Instant::now() < deadline + PATIENCE, "it doesn't wait for the spawner");
    }
}
