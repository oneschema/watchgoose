// SPDX-License-Identifier: MPL-2.0

use super::check_known;
use crate::{
    doctor::{
        facts::{Daemon, DaemonProcess, Facts, OtherDaemon},
        problem::{Builds, Problem},
        report::{Check, Finding, Fine, Subject, Topic},
        restart::{Restart, daemon_version},
    },
    registry::SavedPaths,
    system::DirectoryState,
};
use watchy_types::{
    daemon_status::DaemonStatus, root_status::RootState, stat::Timestamp,
};

impl Facts {
    pub(super) fn check_daemon(&self) -> Vec<Check> {
        let mut checks = vec![Check::new(Topic::Daemon, self.check_running())];
        checks
            .extend(self.check_build().map(|finding| Check::new(Topic::Build, finding)));
        match &self.other_daemons {
            Some(Ok(others)) => checks.extend(check_other_daemons(others)),
            Some(Err(why)) => {
                let unknown = Finding::Unknown(why.clone());
                checks.push(Check::new(Topic::OtherDaemons, unknown));
            }
            None => {}
        }
        if let Some(state) = &self.state_directory {
            checks.push(check_known(Topic::StateDirectory, state, check_state_directory));
        }
        checks.push(Check::new(Topic::SavedWatches, self.check_saved_watches()));
        checks.push(Check::new(Topic::Settings, self.check_settings()));
        checks
    }

    fn check_running(&self) -> Finding {
        match &self.daemon {
            Daemon::Running { status, .. } => Fine::Running(status.process_id).into(),
            Daemon::Incompatible { .. } => Fine::RunningIncompatible.into(),
            Daemon::NotRunning
                if self.saved_paths().iter().any(|saved| saved.has_triggers) =>
            {
                Problem::TriggersNeedDaemon.into()
            }
            Daemon::NotRunning => Fine::NotRunning.into(),
            Daemon::NotListening(owner) => Problem::NotListening(*owner).into(),
            Daemon::Silent { why, process } => {
                Problem::Silent { why: why.clone(), process: *process }.into()
            }
            Daemon::CantConnect(error) => Problem::CantConnect(error.clone()).into(),
            Daemon::SeesOtherFiles => Problem::SeesOtherFiles.into(),
            Daemon::OtherProgram { socket, answer } => {
                Problem::OtherProgram { socket: socket.clone(), answer: answer.clone() }
                    .into()
            }
        }
    }

    fn check_build(&self) -> Option<Finding> {
        match &self.daemon {
            Daemon::Running { status, process, save_warning: _ } => {
                Some(self.compare_builds(status, process))
            }
            Daemon::Incompatible { error, process: _, program_modified } => {
                let problem = Problem::Incompatible {
                    error: error.clone(),
                    builds: program_modified
                        .is_some()
                        .then(|| self.builds(daemon_version(error), *program_modified)),
                    restart: Restart::new(self),
                };
                Some(problem.into())
            }
            Daemon::NotRunning
            | Daemon::NotListening(_)
            | Daemon::Silent { .. }
            | Daemon::CantConnect(_)
            | Daemon::SeesOtherFiles
            | Daemon::OtherProgram { .. } => None,
        }
    }

    fn compare_builds(&self, status: &DaemonStatus, process: &DaemonProcess) -> Finding {
        let daemon = status.daemon_version.clone();
        let program = self.program_version;
        if daemon != program {
            let restart = Restart::new(self);
            return Problem::OtherVersion { daemon, program, restart }.into();
        }
        if process.was_replaced {
            return Problem::ProgramReplaced(Restart::new(self)).into();
        }
        match &self.program_modified {
            Err(why) => Finding::Unknown(why.clone()),
            Ok(modified) if *modified == status.program_modified => {
                Fine::SameVersion(daemon).into()
            }
            Ok(_) => {
                let builds = self.builds(&daemon, status.program_modified);
                let restart = Restart::new(self);
                Problem::OtherBuild { builds, restart }.into()
            }
        }
    }

    fn builds(&self, daemon_version: &str, daemon_modified: Option<Timestamp>) -> Builds {
        Builds {
            daemon_version: daemon_version.to_owned(),
            daemon_modified,
            program_version: self.program_version,
            program_modified: self.program_modified.as_ref().copied().unwrap_or_default(),
        }
    }

    fn check_saved_watches(&self) -> Finding {
        if let Some(warning) = self.daemon.save_warning() {
            return Problem::CantSave(warning.to_owned()).into();
        }
        match &self.saved_watches {
            Ok(SavedPaths::Paths(saved)) => Fine::SavedWatches(saved.len() as u64).into(),
            Ok(SavedPaths::NoFile) if !self.has_watches() => Fine::Nothing.into(),
            Ok(SavedPaths::NoFile) if self.daemon.has_our_state_file() => {
                Problem::StateFileGone.into()
            }
            Ok(SavedPaths::NoFile) => Fine::NoStateFile.into(),
            Ok(SavedPaths::Newer(newer)) => {
                Problem::WatchesOfNewerVersion(newer.clone()).into()
            }
            Err(why) => Problem::DamagedWatches(why.clone()).into(),
        }
    }

    fn has_watches(&self) -> bool {
        self.daemon.roots().iter().any(|root| match root.state {
            RootState::Watched(_) | RootState::Restoring => true,
            RootState::NotWatched | RootState::Ended(_) => false,
        })
    }

    fn check_settings(&self) -> Finding {
        let ours = match &self.config {
            Ok(Ok(config)) => config,
            Ok(Err(error)) => return Problem::InvalidSettings(error.clone()).into(),
            Err(why) => return Finding::Unknown(why.clone()),
        };
        if let Ok(Err(why)) = &self.site_spawner {
            return Problem::CantStart(why.clone()).into();
        }
        if let Ok(Some(lost)) = &self.lost_restriction {
            return Problem::LostRestriction(lost.clone()).into();
        }
        if let Some(used) = self.daemon.status().map(|status| &status.config)
            && used.settings != ours.settings
        {
            let is_same_file = used.file.as_ref().map(|file| &file.path)
                == ours.file.as_ref().map(|file| &file.path);
            let used = used.file.clone();
            let ours = ours.file.clone();
            return if is_same_file {
                let restart = Restart::new(self);
                Problem::SettingsChanged { file: ours, restart }.into()
            } else {
                let restart = Restart::with_other_config_file(self);
                Problem::OtherSettingsFile { used, ours, restart }.into()
            };
        }
        if let Err(why) = &self.site_spawner {
            return Finding::Unknown(why.clone());
        }
        if let Err(why) = &self.lost_restriction {
            return Finding::Unknown(why.clone());
        }
        let has_file = ours.file.as_ref().is_some_and(|file| file.exists);
        if has_file { Fine::SettingsInUse } else { Fine::DefaultSettings }.into()
    }
}

fn check_other_daemons(others: &[OtherDaemon]) -> Vec<Check> {
    if others.is_empty() {
        return vec![Check::new(Topic::OtherDaemons, Fine::Nothing)];
    }
    let about = |daemon: &OtherDaemon| {
        let problem = Problem::OtherDaemon(daemon.clone());
        let subject = Subject::Process(daemon.process);
        Check::about(Topic::OtherDaemons, subject, problem)
    };
    others.iter().map(about).collect()
}

fn check_state_directory(state: &DirectoryState) -> Finding {
    match state {
        DirectoryState::Missing => Fine::NoDirectory.into(),
        DirectoryState::Private => Fine::PrivateDirectory.into(),
        DirectoryState::OthersCanRead(path) => {
            Problem::OthersCanRead(path.clone()).into()
        }
        DirectoryState::OthersCanWrite(path) => {
            Problem::OthersCanWrite(path.clone()).into()
        }
        DirectoryState::OfAnotherUser(path) => {
            Problem::OfAnotherUser(path.clone()).into()
        }
    }
}
