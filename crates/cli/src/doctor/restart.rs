// SPDX-License-Identifier: MPL-2.0

use super::{
    facts::{Daemon, Facts},
    fix::Fix,
};
use crate::{display::command_line::Shell, registry::SavedPaths};
use std::cmp::Ordering;
use watchgoose_types::hello::Incompatible;

const UNKNOWN_ORDER: &str = "Watchgoose can't tell whether the daemon or this program is \
                             newer. If it's the daemon, use its program in place of this \
                             one. If it's this program,";

// <llm-prose>
/// How the user can restart the daemon, or what they must do first.
///
/// All restart advice comes from this type so callers can't overlook obstacles to
/// restarting.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restart {
    Possible,
    UnknownOrder,
    WithOtherConfigFile,
    CantSave,
    WatchesOfNewerVersion,
    InvalidSettings,
    OlderProgram,
}

impl Restart {
    // <llm-prose>
    /// Decides how to restart, ensuring a new daemon can start and isn't older than the
    /// running one.
    // </llm-prose>
    pub fn new(facts: &Facts) -> Self {
        if let Some(obstacle) = Self::find_obstacle(facts) {
            return obstacle;
        }
        match compare_versions(facts) {
            Some(Ordering::Greater) => Self::OlderProgram,
            None if !facts.daemon.process().was_replaced => Self::UnknownOrder,
            Some(Ordering::Less | Ordering::Equal) | None => Self::Possible,
        }
    }

    pub fn with_other_config_file(facts: &Facts) -> Self {
        Self::find_obstacle(facts).unwrap_or(Self::WithOtherConfigFile)
    }

    fn find_obstacle(facts: &Facts) -> Option<Self> {
        if facts.daemon.save_warning().is_some() {
            return Some(Self::CantSave);
        }
        if let Ok(SavedPaths::Newer(_)) = &facts.saved_watches {
            return Some(Self::WatchesOfNewerVersion);
        }
        if let Ok(Err(_)) = &facts.config {
            return Some(Self::InvalidSettings);
        }
        None
    }

    pub(super) fn fix(&self, shell: Shell<'_>) -> Fix {
        match self {
            Self::Possible => restart("To fix this,", shell),
            Self::UnknownOrder => restart(UNKNOWN_ORDER, shell),
            Self::WithOtherConfigFile => Fix::advice(
                "If you don't want this, restart the daemon in the way that it was started, but \
                 with the right `--config-file`.",
            ),
            Self::CantSave => Fix::advice(
                "A restart would lose the latest changes to your watches and triggers, because \
                 the daemon can't save them. Solve that problem first, and then run \
                 `watchgoose doctor` again.",
            ),
            Self::WatchesOfNewerVersion => Fix::advice(
                "Don't restart the daemon with this program, which can't read the saved \
                 watches. Install the newer version again first.",
            ),
            Self::InvalidSettings => Fix::advice(
                "No daemon can start with your settings. Correct them first, and then run \
                 `watchgoose doctor` again.",
            ),
            Self::OlderProgram => {
                Fix::advice("Update this program, or use the one that the daemon runs.")
            }
        }
    }
}

fn restart(condition: &str, shell: Shell<'_>) -> Fix {
    Fix::suggestion(
        format!(
            "{condition} restart the daemon. If a service manager runs it, restart it there. \
             Otherwise, run:"
        ),
        shell.restart(),
    )
}

// <llm-prose>
/// Compares the daemon's version to ours, returning `None` when either could be newer
/// (including two different builds of the same version).
// </llm-prose>
fn compare_versions(facts: &Facts) -> Option<Ordering> {
    let (daemon, is_same_build) = match &facts.daemon {
        Daemon::Running { status, .. } => {
            let is_same_build = facts.program_modified == Ok(status.program_modified);
            (&*status.daemon_version, is_same_build)
        }
        Daemon::Incompatible { error, .. } => (daemon_version(error), false),
        Daemon::NotRunning
        | Daemon::NotListening(_)
        | Daemon::Silent { .. }
        | Daemon::CantConnect(_)
        | Daemon::SeesOtherFiles
        | Daemon::OtherProgram { .. } => return None,
    };
    if daemon == facts.program_version {
        return is_same_build.then_some(Ordering::Equal);
    }
    Some(numbers(daemon)?.cmp(&numbers(facts.program_version)?))
}

pub(super) fn daemon_version(error: &Incompatible) -> &str {
    match error {
        Incompatible::NoCommonVersion { program: _, daemon } => &daemon.version,
        Incompatible::OtherBuild { daemon_version, .. } => daemon_version,
        Incompatible::UnreadableAnswer { daemon_version, .. } => {
            daemon_version.as_deref().unwrap_or("unknown")
        }
    }
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}
