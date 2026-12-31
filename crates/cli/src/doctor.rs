// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Implements `watchy doctor` in three stages.
//!
//! 1. `collect` gathers facts.
//! 2. `checks` evaluates those facts to find problems, kept separate so tests can supply
//!    synthetic facts.
//! 3. `problem` defines each problem's severity, description, and fix.
// </llm-prose>

pub mod answer;
mod checks;
mod collect;
pub mod facts;
pub mod fix;
#[cfg(target_os = "linux")]
mod inotify;
pub mod problem;
#[cfg(target_os = "linux")]
mod processes;
pub mod programs;
pub mod report;
pub mod restart;

use crate::{paths::Paths, user_config::UserConfig};
pub use collect::within;
use facts::Known;
use report::Report;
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
    /// Arguments we pass to start a daemon. `--fix` restarts only a daemon with these
    /// exact arguments, because restarting any other could lose its options.
    // </llm-prose>
    pub spawn_args: Vec<OsString>,
    pub limits: LookLimits,
}

impl Examination {
    pub async fn run(&self) -> Report {
        collect::facts(self).await.check()
    }
}

// <llm-prose>
/// Maximum time `watchy doctor` waits to collect each fact. Anything that takes longer is
/// reported as "unknown".
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct LookLimits {
    pub files: Duration,
    daemon: Duration,
    // <llm-prose>
    /// Maximum wait for a daemon to finish starting or a root to become ready.
    // </llm-prose>
    unfinished: Duration,
    programs: Duration,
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
