// SPDX-License-Identifier: MPL-2.0

use super::{
    build::build,
    human,
    page::{Lead, Options, Page, Text},
    printable::Printable,
    theme::Level,
    triggers,
};
use owo_colors::Style;
#[cfg(test)]
use schemars::JsonSchema;
use serde::Serialize;
use std::fmt;
use watchy_types::{
    paths::PathBytes,
    root_status::{RootState, RootStatus, TreeState},
    stat::Timestamp,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct WatchAnswer {
    pub path: PathBytes,
    pub root: PathBytes,
    pub is_new: bool,
}

pub fn write_watch(
    out: &mut dyn fmt::Write,
    answer: &WatchAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let WatchAnswer { path, root, is_new } = answer;
    let mut page = Page::new(out, options);
    let styles = page.styles();
    let text = Text::new().word(styles.path, page.path(path));
    let text = if path != root {
        text.plain("is in")
            .word(styles.path, page.path(root))
            .attached(Style::new(), ",")
            .plain("which is watched already")
    } else if *is_new {
        text.words(styles.fine, "is watched now")
    } else {
        text.plain("is watched already")
    };
    page.line(page.marked(0, Level::Fine), &text)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct UnwatchAnswer {
    pub root: PathBytes,
    // <llm-prose>
    /// This is `None` when the count isn't known. With `--json`, it isn't requested.
    // </llm-prose>
    #[serde(skip)]
    pub deleted_triggers: Option<u64>,
}

pub fn write_unwatch(
    out: &mut dyn fmt::Write,
    UnwatchAnswer { root, deleted_triggers }: &UnwatchAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let path = Text::new().word(page.styles().path, page.path(root));
    page.line(page.marked(0, Level::Fine), &path.plain("isn't watched any more"))?;
    let text = match deleted_triggers {
        Some(0) | None => return Ok(()),
        Some(1) => "Its trigger was deleted.".to_owned(),
        Some(triggers) => {
            format!("Its {} triggers were deleted.", human::number(*triggers))
        }
    };
    page.line(Lead::indent(2), &Text::new().plain(&text))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct ListAnswer {
    pub roots: Vec<ListedRoot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct ListedRoot {
    pub path: PathBytes,
    pub files: Option<u64>,
    pub failed_triggers: Option<u64>,
}

impl From<RootStatus> for ListedRoot {
    fn from(RootStatus { path, state }: RootStatus) -> Self {
        let watched = match state {
            RootState::Watched(watched) => watched,
            RootState::NotWatched | RootState::Restoring | RootState::Ended(_) => {
                return Self { path, files: None, failed_triggers: None };
            }
        };
        let failed = watched.triggers.iter().filter(|it| triggers::failure(it).is_some());
        Self {
            path,
            files: match watched.tree {
                TreeState::FirstRead(_) => None,
                TreeState::Read(_) | TreeState::Failing(_) => Some(watched.size.files),
            },
            failed_triggers: Some(failed.count() as u64),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct StartAnswer {
    pub socket: PathBytes,
    pub is_new: bool,
}

pub fn write_start(
    out: &mut dyn fmt::Write,
    StartAnswer { socket, is_new }: &StartAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let styles = page.styles();
    let text = Text::new().words(styles.heading, "watchy");
    let text = if *is_new {
        text.words(styles.fine, "is running now")
    } else {
        text.plain("is running already")
    };
    page.line(page.marked(0, Level::Fine), &text)?;
    let socket = Text::new().plain("Its socket is").word(Style::new(), page.path(socket));
    page.line(Lead::indent(2), &socket)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct StopAnswer {
    pub was_running: bool,
}

pub fn write_stop(
    out: &mut dyn fmt::Write,
    StopAnswer { was_running }: &StopAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let (level, text) = if *was_running {
        (Level::Fine, "has stopped")
    } else {
        (Level::Note, "wasn't running")
    };
    let headline = Text::new().words(page.styles().heading, "watchy").plain(text);
    page.line(page.marked(0, level), &headline)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct SocketAnswer {
    pub socket: PathBytes,
}

// <llm-prose>
/// Never shortens the path to `~`, so `$(watchy socket)` works in a shell.
// </llm-prose>
pub fn write_socket(
    out: &mut dyn fmt::Write,
    SocketAnswer { socket }: &SocketAnswer,
    _: &Options<'_>,
) -> fmt::Result {
    writeln!(out, "{}", Printable::path(socket, None).as_str())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct InstallationAnswer {
    pub service: ServicePart,
    pub watchman: WatchmanPart,
}

impl InstallationAnswer {
    pub fn unchanged() -> Self {
        let kind = if cfg!(windows) { "copy" } else { "symlink" };
        Self {
            service: ServicePart::new(PartStatus::Disabled),
            watchman: WatchmanPart {
                status: PartStatus::Disabled,
                file: None,
                kind,
                reason: None,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct ServicePart {
    pub status: PartStatus,
    pub file: Option<PathBytes>,
    #[serde(skip)]
    pub kind: &'static str,
    #[serde(skip)]
    pub notes: Vec<String>,
}

impl ServicePart {
    pub fn new(status: PartStatus) -> Self {
        Self { status, file: None, kind: "service", notes: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct WatchmanPart {
    pub status: PartStatus,
    pub file: Option<PathBytes>,
    pub kind: &'static str,
    pub reason: Option<SkipReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PartStatus {
    Installed,
    AlreadyInstalled,
    Removed,
    Absent,
    Disabled,
    Skipped,
    Failed,
}

impl PartStatus {
    pub fn of_install(is_new: bool) -> Self {
        if is_new { Self::Installed } else { Self::AlreadyInstalled }
    }

    pub fn of_uninstall(was_installed: bool) -> Self {
        if was_installed { Self::Removed } else { Self::Absent }
    }

    fn describe(self, verbs: [&'static str; 4]) -> Option<(Level, &'static str)> {
        let [installed, already_installed, removed, absent] = verbs;
        match self {
            Self::Installed => Some((Level::Fine, installed)),
            Self::AlreadyInstalled => Some((Level::Fine, already_installed)),
            Self::Removed => Some((Level::Fine, removed)),
            Self::Absent => Some((Level::Note, absent)),
            Self::Disabled | Self::Skipped | Self::Failed => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    CannotCreate,
    CannotDelete,
    NotFirstInPath,
    NotInPath,
    NotOurs,
    OtherWatchman,
    PackageDirectory,
    ServiceFailed,
    UnknownProgram,
}

pub fn write_installation(
    out: &mut dyn fmt::Write,
    InstallationAnswer { service, watchman }: &InstallationAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let styles = page.styles();
    let line = |page: &mut Page<'_>, status: PartStatus, verbs, style, text| {
        let Some((level, verb)) = status.describe(verbs) else { return Ok(()) };
        let text = Text::new().plain(verb).word(style, text);
        page.line(page.marked(0, level), &text.attached(Style::new(), "."))
    };
    let verbs = [
        "Installed and started the",
        "There is already a running",
        "Stopped and removed the",
        "There was no",
    ];
    line(&mut page, service.status, verbs, Style::new(), Printable::new(service.kind))?;
    for note in &service.notes {
        page.line(Lead::indent(2), &Text::new().prose(styles, note))?;
    }
    if let Some(file) = &watchman.file {
        let verbs = ["Created", "There is already", "Deleted", "There was no"];
        let file = page.path(file);
        line(&mut page, watchman.status, verbs, styles.path, file)?;
    }
    if watchman.status == PartStatus::Installed && watchman.kind == "copy" {
        page.plain(
            2,
            "Each time you update watchy, delete that copy and run this command again.",
        )?;
    }
    if [PartStatus::Removed, PartStatus::Absent]
        .iter()
        .any(|status| [service.status, watchman.status].contains(status))
    {
        page.plain(0, "Your settings, saved watches and triggers are unchanged.")?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct VersionAnswer {
    pub version: String,
    pub program_modified: Option<Timestamp>,
}

pub fn write_version(
    out: &mut dyn fmt::Write,
    VersionAnswer { version, program_modified }: &VersionAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    writeln!(out, "watchy {}", build(version, *program_modified, &options.clock))
}
