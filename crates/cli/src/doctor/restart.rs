// SPDX-License-Identifier: MPL-2.0

use super::{
    facts::{Daemon, DaemonProcess, Facts},
    fix::{Change, Fix},
};
use crate::{display::command_line::Shell, registry::SavedPaths};
use std::cmp::Ordering;
use watchy_types::hello::{Incompatible, InstanceId};

const UNKNOWN_ORDER: &str = "Watchy can't tell whether the daemon or this program is newer. If it's \
                             the daemon, use its program in place of this one. If it's this \
                             program,";

// <llm-prose>
/// Whether `--fix` can restart the daemon or what the user must do instead.
///
/// All restart advice comes from this type so callers can't overlook obstacles to
/// restarting.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restart {
    Safe(InstanceId),
    Manual(ManualRestart),
    UnknownOrder(ManualRestart),
    WithOtherConfigFile,
    CantSave,
    WatchesOfNewerVersion,
    InvalidSettings,
    CantStart(String),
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
        let process = facts.daemon.process();
        let manual = if process.is_restartable {
            ManualRestart::WithWatchy
        } else {
            ManualRestart::AsStarted
        };
        match compare_versions(facts) {
            Some(Ordering::Greater) => return Self::OlderProgram,
            None if !process.was_replaced => return Self::UnknownOrder(manual),
            Some(Ordering::Less | Ordering::Equal) | None => {}
        }
        match process {
            DaemonProcess {
                instance_id: Some(instance), is_restartable: true, ..
            } => Self::Safe(instance),
            DaemonProcess { .. } => Self::Manual(manual),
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
        match &facts.site_spawner {
            Ok(Ok(())) => None,
            Ok(Err(why)) | Err(why) => Some(Self::CantStart(why.clone())),
        }
    }

    pub(super) fn fix(&self, shell: Shell<'_>) -> Fix {
        match self {
            Self::Safe(instance) => {
                Fix::Automatic(Change::RestartDaemon(instance.clone()))
            }
            Self::Manual(manual) => manual.fix("To fix this,", shell),
            Self::UnknownOrder(manual) => manual.fix(UNKNOWN_ORDER, shell),
            Self::WithOtherConfigFile => Fix::advice(
                "If you don't want this, restart the daemon in the way that it was started, but \
                 with the right `--config-file`.",
            ),
            Self::CantSave => Fix::advice(
                "A restart would lose the latest changes to your watches and triggers, because \
                 the daemon can't save them. Solve that problem first, and then run `watchy \
                 doctor` again.",
            ),
            Self::WatchesOfNewerVersion => Fix::advice(
                "Don't restart the daemon with this program, which can't read the saved \
                 watches. Install the newer version again first.",
            ),
            Self::InvalidSettings => Fix::advice(
                "No daemon can start with your settings. Correct them first, and then run \
                 `watchy doctor` again.",
            ),
            Self::CantStart(why) => Fix::advice(format!(
                "No daemon could start again: {why}. Correct that first, and then run `watchy \
                 doctor` again."
            )),
            Self::OlderProgram => {
                Fix::advice("Update this program, or use the one that the daemon runs.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualRestart {
    WithWatchy,
    // <llm-prose>
    /// Using our commands on a daemon started another way could drop its options and lose
    /// its watches.
    // </llm-prose>
    AsStarted,
}

impl ManualRestart {
    fn fix(self, condition: &str, shell: Shell<'_>) -> Fix {
        match self {
            Self::WithWatchy => Fix::suggestion(
                format!("{condition} restart the daemon:"),
                shell.restart(),
            ),
            Self::AsStarted => Fix::advice(format!(
                "{condition} restart the daemon in the way that it was started, for example with \
                 your service manager."
            )),
        }
    }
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
