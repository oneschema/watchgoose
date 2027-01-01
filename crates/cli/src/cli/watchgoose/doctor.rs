// SPDX-License-Identifier: MPL-2.0

use super::output::{Failure, Format, Output};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Location, load_config, spawn::daemon_args},
    },
    display::{
        doctor::{
            Question, write_fixes, write_question, write_report, write_verbose_report,
        },
        time::Clock,
    },
    doctor::{
        Examination, LookLimits,
        answer::DoctorAnswer,
        fix::Change,
        problem::Reader,
        report::{FixOutcome, FixReport, FixResult, Report, Topic},
        within,
    },
    runtime::{self, Workers},
    sysctl::Way,
    terminal,
};
use std::{
    io::{self, Write},
    path::PathBuf,
};
use tokio::runtime::Handle;
use watchgoose_types::paths::PathBytes;

#[derive(Debug, clap::Args)]
pub struct DoctorOptions {
    /// Fix what watchgoose can fix, after asking about each change
    #[arg(long)]
    fix: bool,

    /// Accept all fixes without asking. This will not run commands that require `sudo`
    #[arg(long, requires = "fix")]
    yes: bool,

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
    let DoctorOptions { fix, yes, verbose, test_system_root } = options;
    if fix && !yes && output.format == Format::Json {
        let message =
            "`--json` can't ask questions, so use `--yes` with it, or leave out `--fix`";
        return Err(Failure::Mistake(message.to_owned()));
    }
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
    let after = if fix {
        doctor.fix(&report, yes)?
    } else {
        doctor.show(&report)?;
        report
    };
    if after.is_all_well() { Ok(()) } else { Err(Failure::ProblemsFound) }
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
        let paths = within(self.limits.files, {
            let location = self.location.clone();
            move || {
                let paths = location.find_paths(&DaemonOptions::default())?;
                Ok::<_, String>((paths, location.config_file()?))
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
            daemon_args: daemon_args(&self.location, &paths, config_file.as_deref()),
            paths,
            config: self.runtime.block_on(config),
            names_socket: self.location.socket.is_some(),
        };
        Ok(self.runtime.block_on(examination.run()))
    }

    fn reader(&self) -> Reader<'_> {
        Reader { shell: self.output.shell(self.home.as_ref()), clock: &self.clock }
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

    fn fix(&self, report: &Report, agrees_to_all: bool) -> Result<Report, Failure> {
        if self.output.format == Format::Text {
            self.show(report)?;
        }
        let mut results: Vec<FixResult> = Vec::new();
        for check in &report.checks {
            let Some(change) = check.change(self.reader()) else { continue };
            let same = results.iter().find(|result| result.change == change);
            let outcome = match same {
                Some(same) => same.outcome.clone(),
                None => self.ask_and_apply(check.topic, &change, agrees_to_all)?,
            };
            results.push(FixResult { check: check.clone(), change, outcome });
        }
        // <llm-prose>
        // A failed fix can still have changed something, for example the file in
        // `/etc/sysctl.d`, but not the limit itself.
        // </llm-prose>
        let is_changed = results.iter().any(|result| match result.outcome {
            FixOutcome::Fixed | FixOutcome::Failed(_) => true,
            FixOutcome::NoEffect
            | FixOutcome::Declined
            | FixOutcome::LeftToAdministrator => false,
        });
        let after = if is_changed { self.examine()? } else { report.clone() };
        for result in &mut results {
            let is_still_there = after.checks.iter().any(|check| {
                (check.topic, &check.subject)
                    == (result.check.topic, &result.check.subject)
                    && check.needs_fix()
            });
            if result.outcome == FixOutcome::Fixed && is_still_there {
                result.outcome = FixOutcome::NoEffect;
            }
        }
        let fixes = FixReport { results, after };
        match self.output.format {
            Format::Text => self.output.text(&fixes, write_fixes)?,
            Format::Json => Output::json(&DoctorAnswer::of_fixes(&fixes, self.reader()))?,
        }
        Ok(fixes.after)
    }

    fn ask_and_apply(
        &self,
        topic: Topic,
        change: &Change,
        agrees_to_all: bool,
    ) -> Result<FixOutcome, Failure> {
        let (way, refused) = match change {
            Change::RaiseLimit(sysctl) if !sysctl.is_permitted(&self.system_root) => {
                (Way::WithSudo, FixOutcome::LeftToAdministrator)
            }
            Change::RaiseLimit(_) | Change::MakePrivate(_) => {
                (Way::Directly, FixOutcome::Declined)
            }
        };
        if agrees_to_all && way == Way::WithSudo {
            return Ok(refused);
        }
        if self.output.format == Format::Text {
            self.output.text(&Question { topic, change, way }, write_question)?;
        }
        if !agrees_to_all && !ask()? {
            return Ok(refused);
        }
        let applied = change.apply(&self.system_root, way);
        Ok(applied.map_or_else(FixOutcome::Failed, |()| FixOutcome::Fixed))
    }
}

fn ask() -> Result<bool, Failure> {
    let failed = |error: io::Error| format!("can't ask for your answer: {error}");
    let mut stdout = io::stdout().lock();
    stdout.write_all(b"  Do this? [y/N] ").map_err(failed)?;
    stdout.flush().map_err(failed)?;
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer).map_err(failed)? == 0 {
        stdout.write_all(b"\n").map_err(failed)?;
    }
    Ok(["y", "yes"].contains(&answer.trim().to_ascii_lowercase().as_str()))
}
