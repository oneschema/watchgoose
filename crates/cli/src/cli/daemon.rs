// SPDX-License-Identifier: MPL-2.0

use super::{
    imp::DAEMON_LABEL,
    launch::{
        Location, load_config,
        spawn::{LOCKED, READY},
    },
};
use crate::{
    environment::Limits,
    heap,
    lock::LockError,
    logging::{FINISH_TIMEOUT, LogOutput, Threshold},
    old_config::OldFile,
    paths::Persistence,
    server::{Server, ServerError},
    system::{
        exit_after, give_up_inherited_files, leave_terminal, open_log, open_null,
        permanent_dir, priority_problem, raise_file_limit, redirect_output,
    },
};
use gander::OpenFileLimits;
use std::{
    env,
    io::{self, Write},
    num::NonZeroU64,
    panic,
    path::PathBuf,
    process, thread,
    time::Duration,
};
use tracing::{info, info_span, warn};
use watchgoose_sys::open_file_limits;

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

    /// Path to the file that keeps watches and triggers between runs
    #[arg(long, value_name = "PATH")]
    pub statefile: Option<PathBuf>,

    /// Don't read or write the file with saved watches and triggers. An existing file stays as it
    /// is
    #[arg(short = 'n', long)]
    pub no_save_state: bool,

    #[arg(long, value_name = "MS", hide = true)]
    pub test_own_files_period: Option<NonZeroU64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartedBy {
    CommandLineTool,
    SomethingElse,
}

pub fn run_daemon(
    location: &Location,
    options: &DaemonOptions,
    started_by: StartedBy,
) -> Result<(), String> {
    heap::configure();
    let is_spawned = started_by == StartedBy::CommandLineTool;
    let log_output = LogOutput::install(options.log_level);
    exit_on_panic(log_output.clone(), PANIC_LIMITS);
    let closed = give_up_inherited_files();
    let _span = info_span!("main", label = %DAEMON_LABEL).entered();
    let config = load_config(location.config_file()?.as_deref())?;
    let settings_from = config.describe_source();
    let paths = location.paths(options)?;
    paths.create_dir().map_err(|error| error.to_string())?;
    let persistence =
        if options.no_save_state { Persistence::None } else { Persistence::StateFile };
    paths.check_separate(persistence).map_err(|error| error.to_string())?;
    let old_files = OldFile::find_all();
    let mut problems: Vec<String> =
        old_files.iter().map(|file| file.describe(&config)).collect();
    problems.extend(priority_problem());
    if let Err(error) = closed {
        problems.push(format!(
            "files that were open when the daemon started may stay open, also in the \
             commands of triggers: {error}"
        ));
    }
    if let Err(error) = raise_file_limit() {
        problems.push(format!("the limit on open files can't be raised: {error}"));
    }
    if is_spawned {
        leave_terminal();
    }
    let ready = is_spawned.then(|| io::stdout().lock());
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
    let server =
        match Server::start(paths, config, persistence, limits, options.log_level) {
            Ok(server) => server,
            Err(error) => {
                if let (Some(mut ready), ServerError::Lock(LockError::Held { .. })) =
                    (ready, &error)
                {
                    let _ = ready.write_all(LOCKED).and_then(|()| ready.flush());
                }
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
    // <llm-prose>
    // The command-line tool treats `READY` as startup succeeding, so anything likely to
    // fail must run before this.
    // </llm-prose>
    if let Some(mut ready) = ready {
        match ready.write_all(READY).and_then(|()| ready.flush()) {
            Ok(()) => {}
            // <llm-prose>
            // Whoever ran `watchgoose start` stopped it early, but we keep the daemon
            // running for the next attempt.
            // </llm-prose>
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
            Err(error) => {
                return Err(format!("the daemon can't report that it is ready: {error}"));
            }
        }
    }
    redirect_output(null, log, is_spawned)?;
    log_output.send_to(server.log().clone());
    // <llm-prose>
    // Logging these earlier would have sent them only to the old stderr.
    // </llm-prose>
    for problem in problems {
        warn!("{problem}");
    }
    info!("{settings_from}");
    if cfg!(target_os = "macos") {
        let OpenFileLimits { process: files, system: _ } = open_file_limits();
        info!(
            "The daemon can have {files} files open, and keeps at most {} directories open to \
             hear about changes in them",
            server.directory_limit()
        );
    }
    let result = server.run();
    log_output.finish(FINISH_TIMEOUT);
    result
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        cli::launch::spawn::wait_until,
        logging::Log,
        runtime::{self, Workers, testing::allow_no_new_threads},
    };
    use rustix::{
        fs::{OFlags, fcntl_getfl, fcntl_setfl},
        process::{Signal, geteuid},
    };
    use std::{
        io::Read,
        os::unix::process::ExitStatusExt,
        process::{Command, Stdio},
        time::Instant,
    };

    const PANICS: &str = "WATCHGOOSE_TEST_PANICS";
    const WENT_ON: &[u8] = b"the process went on";
    const MESSAGE: &str = "the test wants this";
    const LAST_LINE: &str = "logged right before the panic";

    #[derive(Clone, Copy, Debug)]
    struct Trouble {
        fills_stderr: bool,
        prevents_threads: bool,
    }

    const TROUBLES: [Trouble; 4] = [
        Trouble { fills_stderr: false, prevents_threads: false },
        Trouble { fills_stderr: true, prevents_threads: false },
        Trouble { fills_stderr: false, prevents_threads: true },
        Trouble { fills_stderr: true, prevents_threads: true },
    ];

    const PATIENCE: Duration = Duration::from_secs(60);

    impl Trouble {
        // <llm-prose>
        /// Only the timeout the test expects to hit is short, so a busy machine won't
        /// change how the process ends.
        // </llm-prose>
        fn limits(self) -> PanicLimits {
            let Self { fills_stderr, prevents_threads } = self;
            let short = Duration::from_secs(1);
            let unless = |is_reached| if is_reached { short } else { 2 * PATIENCE };
            PanicLimits { all: unless(fills_stderr), log: unless(prevents_threads) }
        }
    }

    fn panic_in_this_process(trouble: Trouble) {
        let log_output = LogOutput::install(Threshold::Errors);
        exit_on_panic(log_output.clone(), trouble.limits());
        let runtime = runtime::start(Workers::One).expect("the runtime can start");
        log_output.send_to(Log::start(&runtime, Threshold::Errors));
        if trouble.prevents_threads {
            allow_no_new_threads();
        }
        if trouble.fills_stderr {
            let mut stderr = io::stderr();
            let flags = fcntl_getfl(&stderr).expect("stderr is open");
            fcntl_setfl(&stderr, flags | OFlags::NONBLOCK).expect("flags set");
            while stderr.write(&[b'x'; 4096]).is_ok() {}
            while stderr.write(b"x").is_ok() {}
            fcntl_setfl(&stderr, flags).expect("flags set");
        }
        // <llm-prose>
        // Tokio catches task panics, so without our hook the process would keep going.
        // </llm-prose>
        let task = runtime.spawn(async {
            warn!("{LAST_LINE}");
            panic!("{MESSAGE}");
        });
        runtime.block_on(task).expect_err("the task has panicked");
        let mut stdout = io::stdout();
        stdout.write_all(WENT_ON).expect("stdout is open");
        stdout.flush().expect("stdout is open");
        thread::park();
    }

    #[test]
    fn a_panic_ends_the_process_whatever_else_is_wrong() {
        if let Ok(index) = env::var(PANICS) {
            let index: usize = index.parse().expect("the parent sets an index");
            panic_in_this_process(TROUBLES[index]);
        }
        let limits_threads = cfg!(target_os = "linux") && !geteuid().is_root();
        for (index, trouble) in TROUBLES.into_iter().enumerate() {
            if trouble.prevents_threads && !limits_threads {
                continue;
            }
            let name = "cli::daemon::tests::\
                        a_panic_ends_the_process_whatever_else_is_wrong";
            let program = env::current_exe().expect("the test has a path");
            let mut child = Command::new(program)
                .args(["--exact", "--nocapture", name])
                .env(PANICS, index.to_string())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the test can run itself");
            let deadline = Instant::now() + PATIENCE;
            let status = wait_until(&mut child, deadline).expect("it is a child");
            let Some(status) = status else {
                child.kill().expect("the process is still running");
                panic!("the process ends");
            };
            let Trouble { fills_stderr, prevents_threads } = trouble;
            let signal = if fills_stderr && prevents_threads {
                Signal::ALARM
            } else {
                Signal::ABORT
            };
            assert_eq!(status.signal(), Some(signal.as_raw()), "{trouble:?}: {status}");
            let mut output = Vec::new();
            let mut stdout = child.stdout.take().expect("stdout is a pipe");
            stdout.read_to_end(&mut output).expect("the output can be read");
            let went_on = output.windows(WENT_ON.len()).any(|bytes| bytes == WENT_ON);
            assert!(!went_on, "{trouble:?}");
            if !fills_stderr {
                let stderr = child.stderr.take().expect("stderr is a pipe");
                let stderr = io::read_to_string(stderr).expect("the output is UTF-8");
                assert!(stderr.contains(MESSAGE), "{stderr}");
                assert!(prevents_threads || stderr.contains(LAST_LINE), "{stderr}");
            }
        }
    }
}
