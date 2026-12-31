// SPDX-License-Identifier: MPL-2.0

use super::programs::Programs;
use crate::{
    lock::LockOwner,
    registry::{SavedPath, SavedPaths},
    sysctl::InotifyLimit,
    system::DirectoryState,
};
use std::path::PathBuf;
use watchy_types::{
    config::{DaemonConfig, IgnoreSource, RootConfig, Setting, SettingSource},
    daemon_status::DaemonStatus,
    hello::{Incompatible, InstanceId},
    paths::PathBytes,
    root_status::{RootState, RootStatus, TreeState},
    stat::Timestamp,
    units::ProcessId,
};

// <llm-prose>
/// The `Err` value is a phrase explaining why the fact is unknown.
// </llm-prose>
pub type Known<T> = Result<T, String>;

#[derive(Clone, Debug)]
pub struct Facts {
    pub program_modified: Known<Option<Timestamp>>,
    pub program_version: &'static str,
    pub daemon: Daemon,
    pub other_daemons: Option<Known<Vec<OtherDaemon>>>,
    pub state_directory: Option<Known<DirectoryState>>,
    pub saved_watches: Known<SavedPaths>,
    pub inotify: Option<Inotify>,
    pub programs: Known<Programs>,
    pub config: Known<Result<DaemonConfig, String>>,
    // <llm-prose>
    /// The inner error explains why the program named by `start-daemon-with` can't start
    /// a daemon.
    // </llm-prose>
    pub site_spawner: Known<Result<(), String>>,
    pub lost_restriction: Known<Option<String>>,
    pub roots: Vec<Root>,
}

impl Facts {
    pub fn saved_paths(&self) -> &[SavedPath] {
        self.saved_watches.as_ref().map_or(&[], SavedPaths::as_slice)
    }
}

#[derive(Clone, Debug)]
pub enum Daemon {
    NotRunning,
    NotListening(Option<ProcessId>),
    Silent {
        why: String,
        process: Option<ProcessId>,
    },
    CantConnect(String),
    SeesOtherFiles,
    OtherProgram {
        socket: PathBuf,
        answer: String,
    },
    Incompatible {
        error: Incompatible,
        process: DaemonProcess,
        program_modified: Option<Timestamp>,
    },
    Running {
        status: Box<DaemonStatus>,
        process: DaemonProcess,
        // <llm-prose>
        /// Warning that watches can't be saved. We request status with BSER because with
        /// JSON, `warning` could also be about non-UTF-8 paths.
        // </llm-prose>
        save_warning: Option<String>,
    },
}

impl Daemon {
    pub fn silent(why: String, owner: LockOwner) -> Self {
        let process = match owner {
            LockOwner::Daemon(owner) => owner,
            LockOwner::Nobody => None,
        };
        Self::Silent { why, process }
    }

    pub fn status(&self) -> Option<&DaemonStatus> {
        let Self::Running { status, .. } = self else { return None };
        Some(status)
    }

    pub fn roots(&self) -> &[RootStatus] {
        self.status().map_or(&[], |status| &status.roots)
    }

    pub fn save_warning(&self) -> Option<&str> {
        let Self::Running { save_warning, .. } = self else { return None };
        save_warning.as_deref()
    }

    // <llm-prose>
    /// Returns true only when we know for sure that the daemon uses our state file.
    ///
    /// We know that only if the daemon has the exact arguments we would pass, which is
    /// what `is_restartable` records. A daemon started in another way, for example by
    /// systemd, can use our state file too, but this function returns false for any other
    /// daemon because it can use another state file or have none.
    // </llm-prose>
    pub fn has_our_state_file(&self) -> bool {
        self.process().is_restartable
    }

    pub fn process(&self) -> DaemonProcess {
        match self {
            Self::Running { process, .. } | Self::Incompatible { process, .. } => {
                process.clone()
            }
            Self::NotListening(id) | Self::Silent { process: id, .. } => {
                DaemonProcess { id: *id, ..DaemonProcess::default() }
            }
            Self::NotRunning
            | Self::CantConnect(_)
            | Self::SeesOtherFiles
            | Self::OtherProgram { .. } => DaemonProcess::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonProcess {
    pub id: Option<ProcessId>,
    pub instance_id: Option<InstanceId>,
    pub was_replaced: bool,
    pub is_restartable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inotify {
    pub is_host_limit: bool,
    pub watches: Known<InotifyLimitFacts>,
    pub instances: Known<InotifyLimitFacts>,
}

impl Inotify {
    pub fn limit(&self, limit: InotifyLimit) -> &Known<InotifyLimitFacts> {
        match limit {
            InotifyLimit::Watches => &self.watches,
            InotifyLimit::Instances => &self.instances,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InotifyLimitFacts {
    pub used: u64,
    pub allowed: u64,
    // <llm-prose>
    /// The value in the file that `--fix` writes.
    // </llm-prose>
    pub configured: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherDaemon {
    pub process: ProcessId,
    pub program: PathBytes,
    pub socket: Option<PathBytes>,
}

#[derive(Clone, Debug)]
pub struct Root {
    pub path: PathBytes,
    // <llm-prose>
    /// `None` when this directory is only in the state file, not the daemon's status.
    // </llm-prose>
    pub state: Option<RootState>,
    pub opened: Known<Result<(), String>>,
    pub project: Known<Result<Project, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub unknown_settings: Vec<String>,
    pub mistake: Option<String>,
    pub settings: RootConfig,
}

pub fn project_settings(config: &RootConfig) -> impl PartialEq {
    let RootConfig {
        always_crawl,
        content_hash_max_items,
        content_hash_warming,
        gc_age_ms,
        gc_interval_ms,
        idle_timeout_ms,
        ignored,
        settle_ms,
        suppress_recrawl_warnings,
    } = config;
    let ignored = ignored.iter();
    let ignored = ignored.filter(|rule| rule.source != IgnoreSource::UserIgnoreDirs);
    (
        of_project(always_crawl),
        of_project(content_hash_max_items),
        of_project(content_hash_warming),
        of_project(gc_age_ms),
        of_project(gc_interval_ms),
        of_project(idle_timeout_ms),
        of_project(settle_ms),
        of_project(suppress_recrawl_warnings),
        ignored.collect::<Vec<_>>(),
    )
}

fn of_project<T>(setting: &Setting<T>) -> Option<&T> {
    (setting.source == SettingSource::Project).then_some(&setting.value)
}

pub fn why_unfinished(state: &RootState) -> Option<&'static str> {
    match state {
        RootState::Restoring => {
            Some("the daemon has just started, and is opening it again")
        }
        RootState::Watched(root) => match root.tree {
            TreeState::FirstRead(_) => {
                Some("the daemon is still reading it for the first time")
            }
            TreeState::Read(_) | TreeState::Failing(_) => None,
        },
        RootState::NotWatched | RootState::Ended(_) => None,
    }
}
