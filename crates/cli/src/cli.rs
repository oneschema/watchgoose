// SPDX-License-Identifier: MPL-2.0

mod daemon;
pub mod launch;
mod watchman;
mod watchy;

use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

const DAEMON_LABEL: &str = "main";

pub fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().collect();
    let (program, args) = match args.as_slice() {
        [] => (OsStr::new("watchy"), &[][..]),
        [program, args @ ..] => (program.as_os_str(), args),
    };
    if is_watchman(program) {
        return watchman::main("watchman", args);
    }
    match args {
        [first, args @ ..] if first == "watchman" => {
            watchman::main("watchy watchman", args)
        }
        // <llm-prose>
        // Service managers, `spawn_daemon`, and `start-daemon-with` commands launch the
        // daemon with `watchy --foreground` and options in any order.
        // </llm-prose>
        args if watchman::runs_the_daemon(args) => watchman::main("watchy", args),
        args => watchy::main(args),
    }
}

fn is_watchman(program: &OsStr) -> bool {
    let name = Path::new(program).file_name().unwrap_or(program);
    ["watchman", "watchman.exe"]
        .iter()
        .any(|watchman| name.eq_ignore_ascii_case(watchman))
}

fn print_help(help: &clap::Error) -> io::Result<()> {
    help.print()?;
    io::stdout().flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_name_watchman_means_watchman() {
        for program in ["watchman", "/usr/bin/watchman", "./watchman", "Watchman.EXE"] {
            assert!(is_watchman(OsStr::new(program)), "{program}");
        }
        for program in ["watchy", "", "/", "watchman/watchy", "watchman2", "my-watchman"]
        {
            assert!(!is_watchman(OsStr::new(program)), "{program}");
        }
    }
}
