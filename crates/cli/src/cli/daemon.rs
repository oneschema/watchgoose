// SPDX-License-Identifier: MPL-2.0

use super::{DAEMON_LABEL, launch::Location};
use crate::{
    environment::Limits,
    heap,
    logging::{FINISH_TIMEOUT, LogOutput, Threshold},
    server::Server,
    system::{
        exit_after, give_up_inherited_files, open_log, open_null, permanent_dir,
        priority_problem, raise_file_limit, redirect_output,
    },
};
use std::{
    env, io::Write, num::NonZeroU64, panic, path::PathBuf, process, thread,
    time::Duration,
};
use tracing::{info_span, warn};

const PANIC_LIMITS: PanicLimits =
    PanicLimits { all: Duration::from_secs(2), log: FINISH_TIMEOUT };

#[derive(Clone, Debug, Default, clap::Args)]
pub struct DaemonOptions {
    /// Path to the daemon's log file, or `-` for stderr
    #[arg(short = 'o', long, value_name = "PATH")]
    pub logfile: Option<PathBuf>,

    /// How much the daemon logs: 0 is nothing, 1 is errors and 2 is everything
    #[arg(
        long,
        value_name = "LEVEL",
        default_value = "1",
        value_parser = Threshold::from_number,
        allow_negative_numbers = true
    )]
    pub log_level: Threshold,

    /// Write the daemon's process ID to this file, and lock it
    #[arg(long, value_name = "PATH")]
    pub pidfile: Option<PathBuf>,

    /// Path to the file that keeps watches between runs
    #[arg(long, value_name = "PATH")]
    pub statefile: Option<PathBuf>,

    #[arg(long, value_name = "MS", hide = true)]
    pub test_own_files_period: Option<NonZeroU64>,
}

pub fn run_daemon(location: &Location, options: &DaemonOptions) -> Result<(), String> {
    heap::configure();
    let log_output = LogOutput::install(options.log_level);
    exit_on_panic(log_output.clone(), PANIC_LIMITS);
    let closed = give_up_inherited_files();
    let _span = info_span!("main", label = %DAEMON_LABEL).entered();
    let paths = location.paths(options)?;
    paths.check_separate().map_err(|error| error.to_string())?;
    let mut problems = Vec::from_iter(priority_problem());
    if let Err(error) = closed {
        problems.push(format!(
            "files that were open when the daemon started may stay open: {error}"
        ));
    }
    if let Err(error) = raise_file_limit() {
        problems.push(format!("the limit on open files can't be raised: {error}"));
    }
    // <llm-prose>
    // We open the log file now, but leave stderr alone until the daemon is ready so
    // whoever started it can read startup errors.
    // </llm-prose>
    let log = open_log(&paths.log)?;
    let null = open_null()?;
    let mut limits = Limits::default();
    if let Some(period) = options.test_own_files_period {
        limits.own_files = Duration::from_millis(period.get());
    }
    let server = match Server::start(paths, limits, options.log_level) {
        Ok(server) => server,
        Err(error) => {
            let message = error.to_string();
            if let Some(log) = &log {
                // <llm-prose>
                // The caller prints this error only to stderr, not to the log file.
                // </llm-prose>
                let _ = writeln!(&*log, "{message}");
            }
            return Err(message);
        }
    };
    permanent_dir()
        .and_then(env::set_current_dir)
        .map_err(|error| format!("can't leave the current directory: {error}"))?;
    redirect_output(null, log)?;
    log_output.send_to(server.log().clone());
    // <llm-prose>
    // Logging these earlier would have sent them only to the old stderr.
    // </llm-prose>
    for problem in problems {
        warn!("{problem}");
    }
    server.run();
    log_output.finish(FINISH_TIMEOUT);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct PanicLimits {
    // <llm-prose>
    /// Deadline to end the process even if something blocks. This must be in whole
    /// seconds.
    // </llm-prose>
    all: Duration,
    log: Duration,
}

// <llm-prose>
/// Tokio catches task panics, which would leave some clients waiting forever. Setting
/// `panic = "abort"` isn't enough because Cargo ignores it in tests, including for the
/// daemon that integration tests run.
// </llm-prose>
fn exit_on_panic(log_output: LogOutput, limits: PanicLimits) {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        // <llm-prose>
        // `report` and `finish` can block (for example, on a full stderr pipe), so we arm
        // a hard deadline first.
        // </llm-prose>
        let timer = thread::Builder::new().spawn(move || {
            thread::sleep(limits.all);
            process::abort();
        });
        if timer.is_err() {
            exit_after(limits.all);
        }
        // <llm-prose>
        // We call `report` first so a panic in `finish` can't abort before reporting.
        // Don't lock stderr here, because a blocked thread can hold its lock.
        // </llm-prose>
        report(info);
        log_output.finish(limits.log);
        process::abort();
    }));
}
