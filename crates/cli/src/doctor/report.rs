// SPDX-License-Identifier: MPL-2.0

use super::{
    fix::{Change, Fix},
    problem::{LimitUse, Problem, Reader, Severity},
};
use crate::display::human;
use serde::Serialize;
use std::path::PathBuf;
use watchgoose_types::{paths::PathBytes, units::ProcessId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn is_all_well(&self) -> bool {
        self.checks.iter().all(|check| match &check.finding {
            Finding::Fine(_) => true,
            Finding::Problem(_) => !check.needs_fix(),
            Finding::Unknown(_) => false,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub topic: Topic,
    pub subject: Option<Subject>,
    pub finding: Finding,
}

impl Check {
    pub fn new<F: Into<Finding>>(topic: Topic, finding: F) -> Self {
        Self { topic, subject: None, finding: finding.into() }
    }

    pub fn about<F: Into<Finding>>(topic: Topic, subject: Subject, finding: F) -> Self {
        Self { subject: Some(subject), ..Self::new(topic, finding) }
    }

    pub fn is_fine(&self) -> bool {
        match self.finding {
            Finding::Fine(_) => true,
            Finding::Problem(_) | Finding::Unknown(_) => false,
        }
    }

    pub fn problem(&self) -> Option<&Problem> {
        match &self.finding {
            Finding::Problem(problem) => Some(problem),
            Finding::Fine(_) | Finding::Unknown(_) => None,
        }
    }

    // <llm-prose>
    /// Notes may describe something the user wants, so they don't need fixing.
    // </llm-prose>
    pub fn needs_fix(&self) -> bool {
        self.problem().is_some_and(|problem| problem.severity() > Severity::Note)
    }

    pub fn change(&self, reader: Reader<'_>) -> Option<Change> {
        let problem = self.problem().filter(|_| self.needs_fix())?;
        match problem.fix(reader) {
            Fix::Automatic(change) => Some(change),
            Fix::Suggestion { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Directory(PathBytes),
    Process(ProcessId),
}

// <llm-prose>
/// Serialized directly into `watchgoose doctor --json`, so don't rename variants.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Daemon,
    Build,
    OtherDaemons,
    StateDirectory,
    SavedWatches,
    WatchLimit,
    InstanceLimit,
    Watchman,
    Programs,
    Settings,
    Directories,
    UnreadableParts,
    NoEvents,
    SlowQueries,
    Triggers,
    ProjectSettings,
}

impl Topic {
    pub fn title(self) -> &'static str {
        match self {
            Self::Daemon => "Daemon",
            Self::Build => "Version of the daemon",
            Self::OtherDaemons => "Other daemons",
            Self::StateDirectory => "Directory for the daemon's files",
            Self::SavedWatches => "Saved watches",
            Self::WatchLimit => "Limit on inotify watches",
            Self::InstanceLimit => "Limit on inotify instances",
            Self::Watchman => "The command `watchman`",
            Self::Programs => "The command `watchgoose`",
            Self::Settings => "Your settings",
            Self::Directories => "Watched directory",
            Self::UnreadableParts => "Unreadable parts",
            Self::NoEvents => "File system without reliable events",
            Self::SlowQueries => "Slow queries",
            Self::Triggers => "Trigger",
            Self::ProjectSettings => "Project settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    Fine(Fine),
    Problem(Problem),
    Unknown(String),
}

impl From<Fine> for Finding {
    fn from(fine: Fine) -> Self {
        Self::Fine(fine)
    }
}

impl From<Problem> for Finding {
    fn from(problem: Problem) -> Self {
        Self::Problem(problem)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fine {
    Running(ProcessId),
    RunningIncompatible,
    SameVersion(String),
    NoDirectory,
    PrivateDirectory,
    SavedWatches(u64),
    NoStateFile,
    DefaultSettings,
    SettingsInUse,
    LimitUse(LimitUse),
    WatchmanIsThis(PathBuf),
    WatchmanIsWatchgoose(PathBuf),
    WatchgooseIsThis(PathBuf),
    NoWatchgoose { this: PathBuf },
    NoProblems,
    ValidSettings,
    Nothing,
}

impl Fine {
    pub fn describe(&self, reader: Reader<'_>) -> String {
        let text = match self {
            Self::Running(process) => return format!("running as process {process}"),
            Self::RunningIncompatible => "running",
            Self::SameVersion(version) => return format!("{version}, like this program"),
            Self::NoDirectory => {
                "it doesn't exist, and watchgoose hasn't checked whether it can create it"
            }
            Self::PrivateDirectory => "only you can use it",
            Self::SavedWatches(saved) => {
                return human::count(*saved, "directory", "directories");
            }
            Self::NoStateFile => {
                "no file, so the daemon saves them somewhere else, or not at all"
            }
            Self::DefaultSettings => "all defaults",
            Self::SettingsInUse => "valid, and in use",
            Self::LimitUse(limit) => return format!("about {} in use", limit.share()),
            Self::WatchmanIsThis(path) => {
                return format!("{} is this program", reader.file(path));
            }
            Self::WatchmanIsWatchgoose(path) => {
                return format!(
                    "{} is the same program as `watchgoose`",
                    reader.file(path)
                );
            }
            Self::WatchgooseIsThis(path) => return reader.file(path),
            Self::NoWatchgoose { this } => {
                return format!("not in `PATH`. This program is {}", reader.file(this));
            }
            Self::NoProblems => "no problems found",
            Self::ValidSettings => "valid",
            Self::Nothing => "none",
        };
        text.to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixReport {
    pub results: Vec<FixResult>,
    pub after: Report,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixResult {
    pub check: Check,
    pub change: Change,
    pub outcome: FixOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixOutcome {
    Fixed,
    NoEffect,
    Failed(String),
    Declined,
    LeftToAdministrator,
}

impl FixOutcome {
    pub fn id(&self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::NoEffect => "no_effect",
            Self::Failed(_) => "failed",
            Self::Declined => "declined",
            Self::LeftToAdministrator => "left_to_administrator",
        }
    }
}
