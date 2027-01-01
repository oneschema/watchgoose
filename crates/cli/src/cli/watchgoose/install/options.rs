// SPDX-License-Identifier: MPL-2.0

use super::{
    super::output::{Failure, Output},
    watchman::{Problem, Watchman},
};
use crate::{
    cli::{launch::Location, service},
    conversions,
    display::answers::{InstallationAnswer, PartStatus, SkipReason, write_installation},
};
use std::path::PathBuf;

#[derive(Debug, clap::Args)]
pub struct InstallOptions {
    /// Only make watchgoose available as `watchman`, or undo that. The service stays as
    /// it is
    #[arg(long, conflicts_with = "no_watchman")]
    no_service: bool,

    /// Only install or remove the service. `watchman` stays as it is
    #[arg(long, conflicts_with = "watchman_dir")]
    no_watchman: bool,

    /// Absolute path to the directory for `watchman` (default: the directory containing
    /// `watchgoose`)
    #[arg(long, value_name = "DIR")]
    watchman_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
}

impl InstallOptions {
    pub fn run(
        &self,
        action: Action,
        location: &Location,
        output: &Output,
    ) -> Result<(), Failure> {
        let dir = self.watchman_dir.as_deref();
        if let Some(dir) = dir.filter(|dir| !dir.is_absolute() || !dir.is_dir()) {
            return Err(Failure::Mistake(format!(
                "--watchman-dir={} has to be the absolute path of a directory that exists",
                dir.display()
            )));
        }
        let mut answer = InstallationAnswer::unchanged();
        let watchman = match Watchman::locate(dir) {
            _ if self.no_watchman => None,
            Ok(watchman) => {
                answer.watchman.file = Some(conversions::path(&watchman.file));
                Some(Ok(watchman))
            }
            Err(problem) => Some(Err(problem)),
        };
        match action {
            Action::Install => self.install(watchman, location, answer, output),
            Action::Uninstall => self.uninstall(watchman, location, answer, output),
        }
    }

    // <llm-prose>
    /// Checks everything that can be known in advance before changing anything, so that a
    /// refused `watchman` doesn't leave half an installation behind.
    // </llm-prose>
    fn install(
        &self,
        watchman: Option<Result<Watchman<'_>, Problem>>,
        location: &Location,
        mut answer: InstallationAnswer,
        output: &Output,
    ) -> Result<(), Failure> {
        let checked = watchman.map(|found| {
            let found = found?;
            found.check()?;
            Ok(found)
        });
        let watchman = match checked.transpose() {
            Ok(watchman) => watchman,
            Err((reason, mut problem)) => {
                answer.watchman.status = PartStatus::Failed;
                answer.watchman.reason = Some(reason);
                if !self.no_service {
                    answer.service.status = PartStatus::Skipped;
                    problem = format!("{problem}\n\n{NOTHING_CHANGED}");
                }
                return fail(&answer, problem, output);
            }
        };
        if !self.no_service {
            match service::install(location) {
                Ok(service) => answer.service = service,
                Err(error) => {
                    answer.service.status = PartStatus::Failed;
                    if watchman.is_some() {
                        answer.watchman.status = PartStatus::Skipped;
                        answer.watchman.reason = Some(SkipReason::ServiceFailed);
                    }
                    return fail(
                        &answer,
                        format!("{error}\n\n{WITHOUT_SERVICE}"),
                        output,
                    );
                }
            }
        }
        if let Some(watchman) = watchman {
            match watchman.install() {
                Ok(status) => answer.watchman.status = status,
                Err((reason, mut problem)) => {
                    answer.watchman.status = PartStatus::Failed;
                    answer.watchman.reason = Some(reason);
                    if !self.no_service {
                        problem = format!("{problem}\n\n{WITH_SERVICE}");
                    }
                    return fail(&answer, problem, output);
                }
            }
        }
        output.answer(&answer, write_installation)
    }

    fn uninstall(
        &self,
        watchman: Option<Result<Watchman<'_>, Problem>>,
        location: &Location,
        mut answer: InstallationAnswer,
        output: &Output,
    ) -> Result<(), Failure> {
        if !self.no_service {
            match service::uninstall(location) {
                Ok(service) => answer.service = service,
                Err(error) => {
                    answer.service.status = PartStatus::Failed;
                    if watchman.is_some() {
                        answer.watchman.status = PartStatus::Skipped;
                        answer.watchman.reason = Some(SkipReason::ServiceFailed);
                    }
                    return fail(&answer, error, output);
                }
            }
        }
        let Some(watchman) = watchman else {
            return output.answer(&answer, write_installation);
        };
        match watchman.and_then(|found| found.uninstall()) {
            Ok(status) => {
                answer.watchman.status = status;
                output.answer(&answer, write_installation)
            }
            // <llm-prose>
            // Somebody else's `watchman` isn't a failure, because everything that
            // watchgoose installed is gone.
            // </llm-prose>
            Err((reason @ SkipReason::NotOurs, problem))
                if !self.no_service && self.watchman_dir.is_none() =>
            {
                answer.watchman.status = PartStatus::Skipped;
                answer.watchman.reason = Some(reason);
                output.answer(&answer, write_installation)?;
                output.warn()(&problem);
                Ok(())
            }
            Err((reason, problem)) => {
                answer.watchman.status = PartStatus::Failed;
                answer.watchman.reason = Some(reason);
                fail(&answer, problem, output)
            }
        }
    }
}

fn fail(
    answer: &InstallationAnswer,
    problem: String,
    output: &Output,
) -> Result<(), Failure> {
    output.answer(answer, write_installation)?;
    Err(Failure::Failed(problem))
}

const NOTHING_CHANGED: &str = "Nothing was changed. To install only the service, run \
                               `watchgoose install --no-watchman`";
const WITH_SERVICE: &str = "The service is installed and running. To leave it alone when you run \
                            this command again, pass in `--no-service`. To install only the \
                            service, pass in `--no-watchman`";
const WITHOUT_SERVICE: &str = "To use watchgoose without a service, run `watchgoose \
                               start`. To only let programs find it as `watchman`, run \
                               `watchgoose install --no-service`";
