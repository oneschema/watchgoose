// SPDX-License-Identifier: MPL-2.0

use super::{collect, facts::Known, report::Report};
use crate::{paths::Paths, user_config::UserConfig};
use std::{ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

// <llm-prose>
/// `system_root` is `/` outside tests, since tests must neither depend on nor modify the
/// real limits.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Examination {
    pub system_root: PathBuf,
    pub paths: Paths,
    pub config: Known<Result<Arc<UserConfig>, String>>,
    // <llm-prose>
    /// `true` when `--socket` was passed, so the user may want a daemon in another
    /// container.
    // </llm-prose>
    pub names_socket: bool,
    // <llm-prose>
    /// Arguments that `watchgoose start` passes to a daemon.
    // </llm-prose>
    pub daemon_args: Vec<OsString>,
    pub limits: LookLimits,
}

impl Examination {
    pub async fn run(&self) -> Report {
        collect::facts(self).await.check()
    }
}

// <llm-prose>
/// Maximum time `watchgoose doctor` waits to collect each fact. Anything that takes
/// longer is reported as "unknown".
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct LookLimits {
    pub files: Duration,
    pub(super) daemon: Duration,
    // <llm-prose>
    /// Maximum wait for a daemon to finish starting or a root to become ready.
    // </llm-prose>
    pub(super) unfinished: Duration,
    pub(super) programs: Duration,
}

impl LookLimits {
    // <llm-prose>
    /// Longer limits for tests that expect exact results even on a busy machine.
    // </llm-prose>
    pub const LONG: Self = Self {
        files: Duration::from_secs(60),
        daemon: Duration::from_secs(60),
        unfinished: Duration::from_secs(60),
        programs: Duration::from_secs(60),
    };
}

impl Default for LookLimits {
    fn default() -> Self {
        Self {
            files: Duration::from_secs(2),
            daemon: Duration::from_secs(5),
            unfinished: Duration::from_secs(3),
            programs: Duration::from_secs(5),
        }
    }
}
