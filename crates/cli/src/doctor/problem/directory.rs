// SPDX-License-Identifier: MPL-2.0

use super::imp::Severity;
use crate::{
    display::{
        command_line::{Arg, Shell},
        human,
        printable::Printable,
    },
    doctor::fix::Fix,
};
use watchgoose_types::paths::PathBytes;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryProblem {
    Unreachable { error: String, is_daemon_running: bool },
    NotRestored { obstacle: Option<Obstacle>, has_triggers: bool },
    OnlySaved,
    UnreadableParts { paths: u64 },
    NoEvents { paths: u64 },
    SlowLinks { files: u64 },
    FailedTriggers { first: String, failure: String, others: u64 },
    InvalidSettings(String),
    MistakeInSettings(String),
    SettingsChanged,
    UnknownSettings(Vec<String>),
}

impl DirectoryProblem {
    pub(super) fn severity(&self) -> Severity {
        match self {
            Self::OnlySaved | Self::UnknownSettings(_) => Severity::Note,
            Self::NotRestored { .. }
            | Self::UnreadableParts { .. }
            | Self::NoEvents { .. }
            | Self::SlowLinks { .. }
            | Self::FailedTriggers { .. }
            | Self::MistakeInSettings(_)
            | Self::SettingsChanged => Severity::Warning,
            Self::Unreachable { .. } | Self::InvalidSettings(_) => Severity::Problem,
        }
    }

    pub(super) fn describe(&self, path: &str) -> (String, &'static str) {
        match self {
            Self::Unreachable { error, is_daemon_running: _ } => (
                format!("{path} is on the list of watched directories, but: {error}."),
                "Queries for it fail.",
            ),
            Self::NotRestored { obstacle, has_triggers } => {
                let why = match obstacle {
                    Some(Obstacle::Directory(error)) => {
                        format!(" The directory can't be opened: {}.", outside(error))
                    }
                    Some(Obstacle::Settings(error)) => {
                        format!(
                            " Its `.watchmanconfig` can't be used: {}.",
                            outside(error)
                        )
                    }
                    Some(Obstacle::Watch(error)) => {
                        format!(" Watching it didn't work: {}.", outside(error))
                    }
                    None => String::new(),
                };
                (
                    format!(
                        "{path} is in the state file, but the daemon isn't watching it.{why}"
                    ),
                    if *has_triggers {
                        "Its saved triggers don't run."
                    } else {
                        "Programs have to watch it again before they can use it."
                    },
                )
            }
            Self::OnlySaved => (
                format!(
                    "{path} is in the state file, but the daemon isn't watching it. The daemon \
                     may use another state file."
                ),
                "If the daemon uses this file, the saved triggers of the directory don't run.",
            ),
            Self::UnreadableParts { paths } => (
                format!(
                    "Watchgoose can't read {} in {path}.",
                    human::count(*paths, "path", "paths")
                ),
                "Responses lack what is in there.",
            ),
            Self::NoEvents { paths } => (
                format!(
                    "In {path}, {} are on a file system that doesn't report every change, such as \
                     a network drive.",
                    human::count(*paths, "path", "paths")
                ),
                "Watchgoose looks at them itself before each response, so queries are \
                 slower, and subscriptions hear about changes there late.",
            ),
            Self::SlowLinks { files } => (
                format!(
                    "In {path}, {} have several names (hard links).",
                    human::count(*files, "file", "files")
                ),
                "The system only reports a change for the name that was used, so \
                 watchgoose looks at all of them before each response. That makes \
                 queries slow here.",
            ),
            Self::FailedTriggers { first, failure, others } => {
                let others = match others {
                    0 => String::new(),
                    others => format!(
                        " The last run of {} there failed too.",
                        human::count(*others, "other trigger", "other triggers")
                    ),
                };
                (
                    format!(
                        "The last run of the trigger `{}` in {path} failed: {failure}.{others}",
                        outside(first)
                    ),
                    "What it does for changed files may be missing or incomplete.",
                )
            }
            Self::InvalidSettings(error) => (
                format!(
                    "The `.watchmanconfig` of {path} can't be used: {}.",
                    outside(error)
                ),
                "The directory can't be watched again after the daemon restarts, or after its \
                 watch has ended.",
            ),
            Self::MistakeInSettings(mistake) => (
                format!("In the `.watchmanconfig` of {path}, {}.", outside(mistake)),
                "Watchgoose skips this entry, so it reports files that you wanted to leave out.",
            ),
            Self::SettingsChanged => (
                format!(
                    "The `.watchmanconfig` of {path} has changed since the watch began."
                ),
                "Watchgoose only reads it when a watch begins, so the changes have no effect yet.",
            ),
            Self::UnknownSettings(names) => {
                let names: Vec<_> = names.iter().map(|name| outside(name)).collect();
                (
                    format!(
                        "The `.watchmanconfig` of {path} has settings that watchgoose \
                         doesn't know: `{}`.",
                        names.join("`, `")
                    ),
                    "They have no effect. Some of them may be for Watchman.",
                )
            }
        }
    }

    pub(super) fn fix(&self, path: &PathBytes, shell: Shell<'_>) -> Fix {
        let command = |name| shell.watchgoose(&[Arg::Is(name), Arg::Path(path)]);
        // <llm-prose>
        // `watchgoose watch` does nothing if a directory above is watched.
        // </llm-prose>
        let watch_exactly = shell.watchman(&[Arg::Is("watch"), Arg::Path(path)]);
        match self {
            Self::Unreachable { error: _, is_daemon_running: true } => Fix::suggestion(
                "Mount it, restore it, or correct its permissions. If you don't need it any \
                 more, end its watch, which also deletes its triggers:",
                [command("unwatch")],
            ),
            Self::Unreachable { error: _, is_daemon_running: false } => Fix::advice(
                "Mount it, restore it, or correct its permissions. If it was deleted, the next \
                 daemon forgets it by itself.",
            ),
            Self::NotRestored { obstacle, has_triggers: _ } => Fix::suggestion(
                match obstacle {
                    Some(Obstacle::Directory(_)) => {
                        "Mount it, or correct its permissions. Then run:"
                    }
                    Some(Obstacle::Settings(_)) => {
                        "Correct the error in `.watchmanconfig`. Then run:"
                    }
                    Some(Obstacle::Watch(_)) => "Once the cause is gone, run:",
                    None => "To watch it again, run:",
                },
                [watch_exactly],
            ),
            Self::OnlySaved => {
                Fix::suggestion("If it should be watched, run:", [watch_exactly])
            }
            Self::UnreadableParts { .. } => Fix::suggestion(
                "Change the permissions, or list directories in `ignore_dirs` of the \
                 `.watchmanconfig` there. Only list those whose files no client needs, because \
                 changes in them are never reported. To see examples, run:",
                [command("root-status")],
            ),
            Self::NoEvents { .. } => Fix::advice(
                "Keep the files on a local disk if you can, or list directories in `ignore_dirs` \
                 of the `.watchmanconfig` there. Only list those whose files no client needs, \
                 because changes in them are never reported.",
            ),
            Self::SlowLinks { .. } => Fix::advice(
                "If a tool such as a package manager creates them, and no client needs them, list \
                 the tool's directory in `ignore_dirs` of the `.watchmanconfig` there. Changes in \
                 it are never reported then.",
            ),
            Self::FailedTriggers { .. } => Fix::suggestion(
                "What the command prints is in the daemon's log, unless the trigger redirects \
                 it. To see the saved command and expression, run:",
                [shell.watchman(&[Arg::Is("trigger-list"), Arg::Path(path)])],
            ),
            Self::InvalidSettings(_) => Fix::advice("Correct the file."),
            Self::MistakeInSettings(_) => Fix::advice("Correct the list `ignore_dirs`."),
            Self::SettingsChanged => Fix::suggestion(
                "Watch the directory again. This deletes its triggers, and programs that use it \
                 start from the beginning:",
                ["unwatch", "watch"].map(command),
            ),
            Self::UnknownSettings(_) => {
                Fix::advice("Check that they aren't typing mistakes.")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    Directory(String),
    Settings(String),
    // <llm-prose>
    /// The daemon's reason, for example that the `full-crawls` setting refuses the watch.
    // </llm-prose>
    Watch(String),
}

fn outside(text: &str) -> String {
    Printable::new(text).without_backticks()
}
