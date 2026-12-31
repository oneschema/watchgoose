// SPDX-License-Identifier: MPL-2.0

use super::output::{Failure, Format, Output};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Location, load_config, spawn::spawn_args},
    },
    display::{
        command_line::Shell,
        doctor::{write_report, write_verbose_report},
        time::Clock,
    },
    doctor::{
        Examination, LookLimits, answer::DoctorAnswer, problem::Reader, report::Report,
        within,
    },
    runtime::{self, Workers},
    terminal,
};
use std::path::PathBuf;
use tokio::runtime::Handle;
use watchy_types::paths::PathBytes;

#[derive(Debug, clap::Args)]
pub struct DoctorOptions {
    /// Also list checks that found no problems. With --json, they are always included
    #[arg(long)]
    verbose: bool,

    #[arg(long, value_name = "DIR", hide = true)]
    test_system_root: Option<PathBuf>,
}

pub fn run(
    options: DoctorOptions,
    location: Location,
    output: &Output,
) -> Result<(), Failure> {
    let DoctorOptions { verbose, test_system_root } = options;
    let runtime = runtime::start(Workers::One)
        .map_err(|error| format!("can't start the Tokio runtime: {error}"))?;
    let (system_root, limits) = match test_system_root {
        Some(root) => (root, LookLimits::LONG),
        None => (PathBuf::from("/"), LookLimits::default()),
    };
    let home = match output.format {
        Format::Text => terminal::home(),
        Format::Json => None,
    };
    let clock = terminal::clock();
    let doctor =
        Doctor { location, output, home, clock, system_root, limits, runtime, verbose };
    let report = doctor.examine()?;
    doctor.show(&report)?;
    if report.is_all_well() { Ok(()) } else { Err(Failure::ProblemsFound) }
}

struct Doctor<'a> {
    location: Location,
    output: &'a Output,
    home: Option<PathBytes>,
    clock: Clock,
    system_root: PathBuf,
    limits: LookLimits,
    runtime: Handle,
    verbose: bool,
}

impl Doctor<'_> {
    fn examine(&self) -> Result<Report, Failure> {
        let options = DaemonOptions::default();
        let paths = within(self.limits.files, {
            let location = self.location.clone();
            let options = options.clone();
            move || {
                Ok::<_, String>((location.find_paths(&options)?, location.config_file()?))
            }
        });
        let (paths, config_file) = self
            .runtime
            .block_on(paths)
            .map_err(|why| format!("can't find the daemon's files: {why}"))??;
        let config = within(self.limits.files, {
            let config_file = config_file.clone();
            move || load_config(config_file.as_deref())
        });
        let examination = Examination {
            system_root: self.system_root.clone(),
            limits: self.limits,
            spawn_args: spawn_args(
                &self.location,
                &paths,
                &options,
                config_file.as_deref(),
            ),
            paths,
            config: self.runtime.block_on(config),
            names_socket: self.location.socket.is_some(),
        };
        Ok(self.runtime.block_on(examination.run()))
    }

    fn reader(&self) -> Reader<'_> {
        let shell =
            Shell { socket: self.output.socket.as_ref(), home: self.home.as_ref() };
        Reader { shell, clock: &self.clock }
    }

    fn show(&self, report: &Report) -> Result<(), Failure> {
        match self.output.format {
            Format::Text if self.verbose => {
                self.output.text(report, write_verbose_report)
            }
            Format::Text => self.output.text(report, write_report),
            Format::Json => Output::json(&DoctorAnswer::new(report, self.reader())),
        }
    }
}
