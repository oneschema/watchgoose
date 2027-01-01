// SPDX-License-Identifier: MPL-2.0

use super::{watchgoose, watchman};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

pub(super) const DAEMON_LABEL: &str = "main";

pub fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().collect();
    let (program, args) = match args.as_slice() {
        [] => (OsStr::new("watchgoose"), &[][..]),
        [program, args @ ..] => (program.as_os_str(), args),
    };
    #[cfg(windows)]
    super::starter::run_if_starter(args);
    if is_watchman(program) {
        return watchman::main("watchman", args);
    }
    match args {
        [first, args @ ..] if first == "watchman" => {
            watchman::main("watchgoose watchman", args)
        }
        args => watchgoose::main(args),
    }
}

pub fn is_watchman(program: &OsStr) -> bool {
    let name = Path::new(program).file_name().unwrap_or(program);
    ["watchman", "watchman.exe"]
        .iter()
        .any(|watchman| name.eq_ignore_ascii_case(watchman))
}

pub(super) fn print_help(help: &clap::Error) -> io::Result<()> {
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
        for program in
            ["watchgoose", "", "/", "watchman/watchgoose", "watchman2", "my-watchman"]
        {
            assert!(!is_watchman(OsStr::new(program)), "{program}");
        }
    }
}
