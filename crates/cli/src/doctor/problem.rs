// SPDX-License-Identifier: MPL-2.0

mod directory;
mod limit;

pub use directory::{DirectoryProblem, Obstacle};
pub use limit::LimitUse;

use super::{
    facts::OtherDaemon,
    fix::{Change, Fix},
    restart::Restart,
};
use crate::{
    conversions,
    display::{
        build::build,
        command_line::{Arg, CommandLine, Shell},
        human,
        printable::Printable,
        time::Clock,
    },
    registry::NewerState,
};
use std::path::{Path, PathBuf};
use watchy_types::{
    config::ConfigFile, hello::Incompatible, paths::PathBytes, stat::Timestamp,
    units::ProcessId,
};

const NO_ANSWERS: &str = "Programs that use watchy get no answers, or have to look at all files \
                          themselves.";
const OLD_DAEMON: &str = "What has changed in the newer version doesn't apply until the daemon runs \
                          it too.";
const NO_GIT_HOOK: &str = "Don't use Git's `fsmonitor-watchman` sample hook with watchy, because \
                           `git status` can miss changes.";

// <llm-prose>
/// `None` means the settings have no config file path at all (`UserConfig::path` is
/// `None`). A missing config file is `Some(ConfigFile { exists: false, .. })`, because
/// `UserConfig::read` keeps its path.
// </llm-prose>
pub type SettingsFile = Option<ConfigFile>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    TriggersNeedDaemon,
    NotListening(Option<ProcessId>),
    Silent { why: String, process: Option<ProcessId> },
    CantConnect(String),
    SeesOtherFiles,
    OtherProgram { socket: PathBuf, answer: String },
    OtherVersion { daemon: String, program: &'static str, restart: Restart },
    ProgramReplaced(Restart),
    OtherBuild { builds: Builds, restart: Restart },
    Incompatible { error: Incompatible, builds: Option<Builds>, restart: Restart },
    OtherDaemon(OtherDaemon),
    OthersCanRead(PathBuf),
    OthersCanWrite(PathBuf),
    OfAnotherUser(PathBuf),
    CantSave(String),
    StateFileGone,
    WatchesOfNewerVersion(NewerState),
    DamagedWatches(String),
    InvalidSettings(String),
    CantStart(String),
    LostRestriction(String),
    SettingsChanged { file: SettingsFile, restart: Restart },
    OtherSettingsFile { used: SettingsFile, ours: SettingsFile, restart: Restart },
    LimitWasRaised { allowed: u64, refused: u64 },
    LimitReached(LimitUse),
    LimitNearlyReached(LimitUse),
    NoWatchman,
    RealWatchman(PathBuf),
    OtherWatchyAsWatchman(PathBuf),
    OtherWatchy { first: PathBuf, this: PathBuf, is_daemon_running: bool },
    UnknownProgram { name: &'static str, path: PathBuf },
    Directory { path: PathBytes, problem: DirectoryProblem },
}

impl Problem {
    pub fn severity(&self) -> Severity {
        match self {
            Self::TriggersNeedDaemon
            | Self::OtherBuild { .. }
            | Self::OtherDaemon(_)
            | Self::LimitWasRaised { .. }
            | Self::NoWatchman
            | Self::RealWatchman(_)
            | Self::UnknownProgram { .. } => Severity::Note,
            Self::OtherVersion { .. }
            | Self::ProgramReplaced(_)
            | Self::OthersCanRead(_)
            | Self::StateFileGone
            | Self::LostRestriction(_)
            | Self::SettingsChanged { .. }
            | Self::OtherSettingsFile { .. }
            | Self::LimitNearlyReached(_)
            | Self::OtherWatchyAsWatchman(_)
            | Self::OtherWatchy { .. } => Severity::Warning,
            Self::NotListening(_)
            | Self::Silent { .. }
            | Self::CantConnect(_)
            | Self::SeesOtherFiles
            | Self::OtherProgram { .. }
            | Self::Incompatible { .. }
            | Self::OthersCanWrite(_)
            | Self::OfAnotherUser(_)
            | Self::CantSave(_)
            | Self::WatchesOfNewerVersion(_)
            | Self::DamagedWatches(_)
            | Self::InvalidSettings(_)
            | Self::CantStart(_)
            | Self::LimitReached(_) => Severity::Problem,
            Self::Directory { path: _, problem } => problem.severity(),
        }
    }

    pub fn describe(&self, reader: Reader<'_>) -> Description {
        let (what, meaning) = match self {
            Self::TriggersNeedDaemon => (
                "The daemon is stopped. Saved triggers won't run until it starts.".to_owned(),
                "They don't hear about changes until then.",
            ),
            Self::NotListening(process) => (
                format!(
                    "A daemon{} is there, but doesn't accept connections. Either it's just \
                     starting or ending, or it has lost its socket.",
                    human::in_parentheses(*process)
                ),
                NO_ANSWERS,
            ),
            Self::Silent { why, process: _ } => (
                format!(
                    "The daemon accepts connections, but doesn't answer as it should: {why}."
                ),
                NO_ANSWERS,
            ),
            Self::CantConnect(error) => {
                (format!("The socket of the daemon can't be used: {error}."), NO_ANSWERS)
            }
            Self::OtherProgram { socket, answer } => (
                format!(
                    "A program that listens on {} answered, but it doesn't know watchy's \
                     protocol. It said: {answer}.",
                    reader.file(socket)
                ),
                NO_ANSWERS,
            ),
            Self::SeesOtherFiles => (
                "The daemon sees a different file system than this program, for example because \
                 only one of them runs in a container or a sandbox."
                    .to_owned(),
                NO_ANSWERS,
            ),
            Self::OtherVersion { daemon, program, restart: _ } => (
                format!(
                    "The daemon is watchy {daemon}, and this program is watchy {program}."
                ),
                "What has changed in the newer version isn't in both of them yet.",
            ),
            Self::ProgramReplaced(_) => (
                "The daemon's program was replaced after the daemon had started.".to_owned(),
                OLD_DAEMON,
            ),
            Self::OtherBuild { builds, restart: _ } => {
                (builds.describe(reader.clock), "One of them can be older.")
            }
            Self::Incompatible { error, builds, restart: _ } => {
                let mut what = describe_incompatible(error);
                if let Some(builds) = builds {
                    what = format!("{what} {}", builds.describe(reader.clock));
                }
                (what, "Commands such as `watchy list` don't work with this daemon.")
            }
            Self::OtherDaemon(OtherDaemon { process, program, socket }) => {
                let at = match socket {
                    Some(socket) => format!("Its socket is {}", reader.path(socket)),
                    None => "Its socket couldn't be found, for example because it's in a \
                             container"
                        .to_owned(),
                };
                (
                    format!(
                        "Process {process} is a watchy daemon too. {at}, and its program is {}.",
                        reader.path(program)
                    ),
                    "It has its own watches, and doesn't affect the other daemon.",
                )
            }
            Self::OthersCanRead(path) => (
                format!("Other users can look into {}.", reader.file(path)),
                "They can see which directories you watch, and the names of files in the log.",
            ),
            Self::OthersCanWrite(path) => (
                format!("Other users can write to {}.", reader.file(path)),
                "Watchy refuses to use it, because somebody else could add triggers, which are \
                 commands that run as you.",
            ),
            Self::OfAnotherUser(path) => (
                format!("{} belongs to another user.", reader.file(path)),
                "Watchy refuses to use it, so no daemon can start.",
            ),
            Self::CantSave(warning) => (
                format!("{warning}."),
                "So `watchy doctor --fix` doesn't restart the daemon.",
            ),
            Self::StateFileGone => (
                "The file with your watches and triggers is gone.".to_owned(),
                "The daemon still has them, but if it crashes, they are lost.",
            ),
            Self::WatchesOfNewerVersion(newer) => (
                format!(
                    "The saved watches are from a newer version of watchy, in {}.",
                    newer.found
                ),
                "This version doesn't start a daemon, so that they aren't lost.",
            ),
            Self::DamagedWatches(why) => (
                format!("The list of saved watches can't be read: {why}."),
                "The next daemon only restores the watches and triggers that it can read.",
            ),
            Self::InvalidSettings(error) => (
                format!("Your settings can't be used: {error}."),
                "A daemon that runs keeps its old settings, and a new one doesn't start.",
            ),
            Self::CantStart(why) => (
                format!("{why}."),
                "No daemon can start. If one is running, it can't be restarted.",
            ),
            Self::LostRestriction(lost) => (
                format!("{lost}."),
                "Watchy can watch more directories than you once allowed.",
            ),
            Self::SettingsChanged { file, restart: _ } => (
                format!("{} has changed since the daemon started.", reader.config(file)),
                "The daemon only reads its settings when it starts.",
            ),
            Self::OtherSettingsFile { used, ours, restart: _ } => (
                format!(
                    "The daemon has its settings from {}, and not from {}.",
                    reader.config(used),
                    reader.config(ours)
                ),
                "The daemon only reads its settings when it starts.",
            ),
            Self::LimitWasRaised { allowed, refused } => (
                format!(
                    "{} couldn't be watched, but the limit is {} now, which is enough.",
                    human::count(*refused, "directory", "directories"),
                    human::number(*allowed)
                ),
                "Until then, queries are slower.",
            ),
            Self::LimitReached(limit) => (
                format!(
                    "{} So {} couldn't be watched.",
                    limit.describe(),
                    human::count(limit.refused, "directory", "directories")
                ),
                "Watchy looks at the rest itself before each answer, so queries are slower, and \
                 subscriptions hear about changes there late.",
            ),
            Self::LimitNearlyReached(limit) => (limit.describe(), limit.meaning()),
            Self::NoWatchman => (
                "There is no `watchman` in your `PATH`, so programs that are made for Watchman \
                 don't find watchy."
                    .to_owned(),
                "They look at all files themselves, or don't work.",
            ),
            Self::RealWatchman(path) => (
                format!(
                    "The first `watchman` in your `PATH`, {}, is Watchman, so programs that are \
                     made for it don't use watchy.",
                    reader.file(path)
                ),
                "Both can run at the same time.",
            ),
            Self::OtherWatchyAsWatchman(path) => (
                format!(
                    "The first `watchman` in your `PATH`, {}, is another build of watchy than \
                     this program.",
                    reader.file(path)
                ),
                "Programs such as `jj` start the daemon with that build, and this program with \
                 its own.",
            ),
            Self::OtherWatchy { first, this, is_daemon_running } => (
                format!(
                    "The `watchy` in your `PATH`, {}, and this program, {}, are different \
                     builds.",
                    reader.file(first),
                    reader.file(this)
                ),
                if *is_daemon_running {
                    "Only one of them fits the daemon that is running."
                } else {
                    "The daemon that one of them starts doesn't fit the other."
                },
            ),
            Self::UnknownProgram { name, path } => (
                format!(
                    "The first `{name}` in your `PATH`, {}, is a script or an unknown program. \
                     Doctor doesn't run it, so it can't say what it does.",
                    reader.file(path)
                ),
                "This is normal for wrappers and version managers.",
            ),
            Self::Directory { path, problem } => problem.describe(&reader.path(path)),
        };
        Description { what, meaning }
    }

    pub fn fix(&self, reader: Reader<'_>) -> Fix {
        let shell = reader.shell;
        match self {
            Self::TriggersNeedDaemon => Fix::suggestion(
                "To start it now, run:",
                [shell.watchy(&[Arg::Is("start")])],
            ),
            Self::NotListening(process) | Self::Silent { why: _, process } => {
                match process {
                    Some(process) if cfg!(unix) => Fix::suggestion(
                        "If this is still so in a minute, end it:",
                        [CommandLine::kill(*process)],
                    ),
                    Some(_) | None => Fix::advice(
                        "If this is still so in a minute, end the process of the daemon.",
                    ),
                }
            }
            Self::CantConnect(_) => {
                Fix::advice("Make sure that the socket belongs to you.")
            }
            Self::OtherProgram { .. } => Fix::advice(
                "Check which program listens there. It can be Watchman, for example.",
            ),
            // <llm-prose>
            // We can't see what might block a restart on the daemon's side.
            // </llm-prose>
            Self::SeesOtherFiles => Fix::advice(
                "Stop the daemon and start it in the same environment as this program (for \
                 example, both on the host or both in the same container), or run this program in \
                 the same environment as the daemon.",
            ),
            Self::OtherVersion { restart, .. }
            | Self::ProgramReplaced(restart)
            | Self::OtherBuild { restart, .. }
            | Self::Incompatible { restart, .. }
            | Self::SettingsChanged { restart, .. }
            | Self::OtherSettingsFile { restart, .. } => restart.fix(shell),
            Self::OtherDaemon(OtherDaemon { process, program: _, socket }) => {
                let stop = match socket {
                    Some(socket) => {
                        Shell { socket: Some(socket), ..shell }.watchy(&[Arg::Is("stop")])
                    }
                    None => CommandLine::kill(*process),
                };
                Fix::suggestion(
                    "That's fine if you use it. Otherwise, you can stop it:",
                    [stop],
                )
            }
            Self::OthersCanRead(path) => {
                Fix::Automatic(Change::MakePrivate(path.clone()))
            }
            Self::OthersCanWrite(path) => Fix::advice(format!(
                "Look at what is in there. If all of it is yours, take away the permissions of \
                 others with `chmod 700`. Otherwise, delete {}.",
                reader.file(path)
            )),
            Self::OfAnotherUser(_) => Fix::advice(
                "This can happen after running watchy with `sudo`. If the directory is yours, an \
                 administrator can give it back to you with `chown`.",
            ),
            Self::CantSave(_) => Fix::advice(
                "If the disk is full or the file can't be written, correct that first. If another \
                 program changed the file, restart the daemon, which then uses the watches and \
                 triggers in the file.",
            ),
            Self::StateFileGone => Fix::advice(
                "The daemon writes the file again as soon as you watch another directory, or \
                 add a trigger.",
            ),
            Self::WatchesOfNewerVersion(newer) => Fix::advice(format!(
                "Install the newer version again. To start without the watches and their \
                 triggers, move {} away.",
                reader.file(&newer.path)
            )),
            Self::DamagedWatches(_) => Fix::advice(
                "Watch your directories again, and set up their triggers. The daemon keeps a copy \
                 of a damaged list, with `.bad` added to its name.",
            ),
            Self::InvalidSettings(_) => Fix::advice("Correct the file."),
            Self::CantStart(_) => {
                Fix::advice("Correct the setting, or make the program executable.")
            }
            Self::LostRestriction(_) => {
                Fix::advice("Add the setting to your `config.toml`.")
            }
            Self::LimitWasRaised { .. } => Fix::advice(
                "Wait for watchy's next background check, which will try watching those \
                 directories again.",
            ),
            Self::LimitReached(limit) | Self::LimitNearlyReached(limit) => limit.fix(),
            Self::RealWatchman(path) => Fix::advice(format!(
                "To let programs such as `jj` use watchy, create a symlink called `watchman` \
                 that points to `watchy`, in a directory that comes before {} in your `PATH`. \
                 {NO_GIT_HOOK}",
                reader.file(path.parent().unwrap_or(path))
            )),
            Self::NoWatchman => Fix::advice(format!(
                "To let programs such as `jj` use watchy, create a symlink called `watchman` \
                 that points to `watchy`, in the first directory of your `PATH` that you can \
                 write to. {NO_GIT_HOOK}"
            )),
            Self::OtherWatchyAsWatchman(_) => Fix::advice(format!(
                "If you don't want this, make `watchman` a symlink to the `watchy` that you use. \
                 {NO_GIT_HOOK}"
            )),
            Self::OtherWatchy { .. } => {
                Fix::advice("If you don't want this, keep only one of them.")
            }
            Self::UnknownProgram { name, path: _ } => {
                Fix::advice(format!("To see what it is, run `{name} --version`."))
            }
            Self::Directory { path, problem } => problem.fix(path, shell),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Note,
    Warning,
    Problem,
}

// <llm-prose>
/// Both fields are whole sentences with commands and settings in backticks.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub what: String,
    pub meaning: &'static str,
}

fn describe_incompatible(error: &Incompatible) -> String {
    match error {
        Incompatible::NoCommonVersion { program, daemon } => format!(
            "The daemon is watchy {}, and this program is watchy {}. They have no version of the \
             protocol in common.",
            daemon.version, program.version
        ),
        Incompatible::OtherBuild { daemon_version, .. } => format!(
            "The daemon is another development build of watchy {daemon_version} than this \
             program."
        ),
        Incompatible::UnreadableAnswer { .. } => {
            "This program doesn't understand the answers of the daemon.".to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Builds {
    pub daemon_version: String,
    pub daemon_modified: Option<Timestamp>,
    pub program_version: &'static str,
    pub program_modified: Option<Timestamp>,
}

impl Builds {
    fn describe(&self, clock: &Clock) -> String {
        format!(
            "The daemon is watchy {}, and this program is watchy {}.",
            build(&self.daemon_version, self.daemon_modified, clock),
            build(self.program_version, self.program_modified, clock),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    pub shell: Shell<'a>,
    pub clock: &'a Clock,
}

impl Reader<'_> {
    pub fn path(self, path: &PathBytes) -> String {
        Printable::path(path, self.shell.home).without_backticks()
    }

    pub fn file(self, path: &Path) -> String {
        self.path(&conversions::path(path))
    }

    fn config(self, file: &SettingsFile) -> String {
        match file {
            Some(ConfigFile { path: Some(path), exists: _ }) => self.path(path),
            Some(ConfigFile { path: None, exists: _ }) => "another file".to_owned(),
            None => "no file".to_owned(),
        }
    }
}
