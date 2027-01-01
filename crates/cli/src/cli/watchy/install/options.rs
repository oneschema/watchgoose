// SPDX-License-Identifier: MPL-2.0

use super::{
    super::output::{Failure, Output},
    watchman::Watchman,
};
use crate::{
    cli::{launch::Location, service},
    conversions,
    display::answers::{InstallationAnswer, PartStatus, SkipReason, write_installation},
};
use std::path::PathBuf;

#[derive(Debug, clap::Args)]
pub struct InstallOptions {
    /// Only make watchy available as `watchman`, or undo that. The service stays as it is
    #[arg(long, conflicts_with = "no_watchman")]
    no_service: bool,

    /// Only install or remove the service. `watchman` stays as it is
    #[arg(long, conflicts_with = "watchman_dir")]
    no_watchman: bool,

    /// Absolute path to the directory for `watchman` (default: the directory containing `watchy`)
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
        let mut failure = None;
        let mut warning = None;
        if !self.no_service {
            let changed = match action {
                Action::Install => service::install(location)
                    .map_err(|error| format!("{error}\n\n{WITHOUT_SERVICE}")),
                Action::Uninstall => service::uninstall(location),
            };
            match changed {
                Ok(service) => answer.service = service,
                Err(error) => {
                    answer.service.status = PartStatus::Failed;
                    failure = Some(error);
                }
            }
        }
        let watchman = &mut answer.watchman;
        if self.no_watchman {
            watchman.status = PartStatus::Disabled;
        } else if failure.is_some() {
            watchman.status = PartStatus::Skipped;
            watchman.reason = Some(SkipReason::ServiceFailed);
        } else {
            let changed = Watchman::locate(dir).and_then(|found| {
                watchman.file = Some(conversions::path(&found.file));
                match action {
                    Action::Install => found.install(),
                    Action::Uninstall => found.uninstall(),
                }
            });
            watchman.status = changed.unwrap_or_else(|(reason, mut problem)| {
                watchman.reason = Some(reason);
                let cannot_create = reason == SkipReason::CannotCreate;
                if cannot_create && !self.no_service {
                    problem = format!("{problem}\n\n{WITH_SERVICE}");
                }
                if cannot_create || self.no_service || dir.is_some() {
                    failure = Some(problem);
                    return PartStatus::Failed;
                }
                warning = Some(problem);
                PartStatus::Skipped
            });
        }
        output.answer(&answer, write_installation)?;
        if let Some(warning) = warning {
            output.warn()(&warning);
        }
        failure.map_or(Ok(()), |failure| Err(Failure::Failed(failure)))
    }
}

const WITH_SERVICE: &str = "The service is installed and running. To leave it alone when you run \
                            this command again, pass in `--no-service`. To install only the \
                            service, pass in `--no-watchman`";
const WITHOUT_SERVICE: &str = "To use watchy without a service, run `watchy start`. To only let \
                               programs find it as `watchman`, run `watchy install --no-service`";
