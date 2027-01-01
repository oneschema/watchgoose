// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

// <llm-prose>
// Only `bin` is in `PATH`, so a test can't install a service for the person who runs it.
// </llm-prose>
fn service_command(dir: &TempDir, action: &str) -> Command {
    let mut command = Command::new(BINARY);
    command
        .args([action, "--no-watchman"])
        .env_clear()
        .env("HOME", dir.path())
        .env("USER", "tester")
        .env("PATH", dir.path().join("bin"))
        .env("WATCHGOOSE_TEST_VARIABLE", "of this shell");
    command
}

#[test]
fn a_service_that_cant_be_installed_leaves_nothing_behind() {
    let dir = TempDir::new().expect("directory created");
    for action in ["install", "uninstall"] {
        let error = Outcome::of_failure(&mut service_command(&dir, action), 1);
        let expected = ["can't find `systemctl`", "a container can't have a service"];
        assert!(expected.iter().any(|expected| error.contains(expected)), "{error}");
        assert!(!dir.path().join(".config").exists());
    }
}

#[test]
fn a_service_has_no_socket_of_its_own() {
    let dir = TempDir::new().expect("directory created");
    for option in ["--socket=/tmp/other", "--test-state-dir=/tmp/other"] {
        for action in ["install", "uninstall"] {
            let error = Outcome::of_failure(service_command(&dir, action).arg(option), 1);
            assert!(error.contains("Leave out `--socket`"), "{error}");
        }
    }
    let both =
        Outcome::of_failure(service_command(&dir, "install").arg("--no-service"), 2);
    assert!(both.contains("--no-watchman"), "{both}");
}

#[test]
fn the_unit_runs_this_program_with_the_settings_of_the_shell() {
    if ["/run/.containerenv", "/.dockerenv"].iter().any(|file| Path::new(file).exists()) {
        eprintln!("skipped, because a container can't have a service");
        return;
    }
    let dir = TempDir::new().expect("directory created");
    let home = dir.path().to_str().expect("it is UTF-8");
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).expect("directory created");
    // <llm-prose>
    // `watchgoose` removes the unit after this failure, so the script keeps a copy.
    // </llm-prose>
    let unit = format!("{home}/.config/systemd/user/watchgoose.service");
    let script = format!(
        "#!/bin/sh\n\
         case \"$2 $5\" in\n\
         'show FragmentPath') [ ! -e '{unit}' ] || echo '{unit}' ;;\n\
         'enable ') /bin/cp '{unit}' '{home}/copy'; exit 1 ;;\n\
         esac\n"
    );
    fs::write(bin.join("systemctl"), script).expect("file written");
    set_mode(&bin.join("systemctl"), 0o700);
    let mut install = service_command(&dir, "install");
    install.env("GIT_CONFIG_NOSYSTEM", "1").env("JJ_CONFIG", "/100%/jj");
    let error = Outcome::of_failure(&mut install, 1);
    assert!(error.contains("The service isn't installed"), "{error}");
    let copy = fs::read_to_string(dir.path().join("copy")).expect("the unit was there");
    let lines: Vec<_> = copy
        .lines()
        .filter(|line| line.starts_with("Environment=") || line.starts_with("ExecStart="))
        .collect();
    let program = fs::canonicalize(BINARY).expect("the program is there");
    let expected = [
        format!("Environment=\"PATH={home}/bin\""),
        format!("Environment=\"XDG_CONFIG_HOME={home}/.config\""),
        format!("Environment=\"XDG_STATE_HOME={home}/.local/state\""),
        "Environment=\"GIT_CONFIG_NOSYSTEM=1\"".to_owned(),
        "Environment=\"JJ_CONFIG=/100%%/jj\"".to_owned(),
        format!(
            "ExecStart=\"{}\" start --foreground --logfile=- \"--config-file={home}/.config/watchgoose/config.toml\"",
            program.display()
        ),
    ];
    assert_eq!(lines, expected);
}
