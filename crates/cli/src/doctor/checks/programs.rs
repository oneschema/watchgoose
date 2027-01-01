// SPDX-License-Identifier: MPL-2.0

use super::imp::check_known;
use crate::doctor::{
    facts::{Daemon, Facts},
    problem::Problem,
    programs::{Program, ProgramKind, Programs},
    report::{Check, Finding, Fine, Topic},
};

impl Facts {
    pub(super) fn check_programs(&self) -> Vec<Check> {
        vec![
            check_known(Topic::Watchman, &self.programs, |programs| {
                check_watchman(programs.watchman.as_ref())
            }),
            check_known(Topic::Programs, &self.programs, |programs| {
                check_watchgoose(programs, &self.daemon)
            }),
        ]
    }
}

fn check_watchman(watchman: Option<&Program>) -> Finding {
    let Some(Program { path, kind }) = watchman else {
        return Problem::NoWatchman.into();
    };
    let path = path.clone();
    match kind {
        ProgramKind::ThisProgram => Fine::WatchmanIsThis(path).into(),
        ProgramKind::SameAsWatchgoose => Fine::WatchmanIsWatchgoose(path).into(),
        ProgramKind::Watchman => Problem::RealWatchman(path).into(),
        ProgramKind::OtherWatchgoose => Problem::OtherWatchgooseAsWatchman(path).into(),
        ProgramKind::Other => Problem::UnknownProgram { name: "watchman", path }.into(),
    }
}

fn check_watchgoose(programs: &Programs, daemon: &Daemon) -> Finding {
    let this = programs.this.clone();
    let Some(Program { path, kind }) = &programs.watchgoose else {
        return Fine::NoWatchgoose { this }.into();
    };
    let path = path.clone();
    match kind {
        ProgramKind::ThisProgram => Fine::WatchgooseIsThis(path).into(),
        ProgramKind::OtherWatchgoose => {
            let is_daemon_running = match daemon {
                Daemon::NotRunning | Daemon::OtherProgram { .. } => false,
                Daemon::NotListening(_)
                | Daemon::Silent { .. }
                | Daemon::CantConnect(_)
                | Daemon::SeesOtherFiles
                | Daemon::Incompatible { .. }
                | Daemon::Running { .. } => true,
            };
            Problem::OtherWatchgoose { first: path, this, is_daemon_running }.into()
        }
        ProgramKind::Watchman | ProgramKind::SameAsWatchgoose | ProgramKind::Other => {
            Problem::UnknownProgram { name: "watchgoose", path }.into()
        }
    }
}
