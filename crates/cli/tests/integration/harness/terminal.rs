// SPDX-License-Identifier: MPL-2.0

use super::watchgoose;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use std::{
    fs::File,
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

pub fn terminal_tool(dir: &Path) -> Command {
    let mut command = watchgoose(dir);
    command.env("LC_ALL", "C.UTF-8").env("TERM", "xterm").env_remove("NO_COLOR");
    command
}

// <llm-prose>
/// Opens a pty and returns our side and the side a program writes to.
// </llm-prose>
pub fn open_terminal() -> (File, File) {
    let terminal = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("pty opened");
    grantpt(&terminal).expect("pty granted");
    unlockpt(&terminal).expect("pty unlocked");
    let name = ptsname(&terminal, Vec::new()).expect("the pty has a name");
    let name = name.into_string().expect("it is UTF-8");
    let tool = File::options().write(true).open(name).expect("pty opened");
    (File::from(terminal), tool)
}

// <llm-prose>
/// Reads until no file descriptors remain open on the program's side. `Command` still
/// keeps one after `spawn`.
// </llm-prose>
pub fn read_terminal(mut terminal: File) -> String {
    let mut printed = Vec::new();
    let mut buffer = [0; 4096];
    while let Ok(len @ 1..) = terminal.read(&mut buffer) {
        printed.extend_from_slice(&buffer[..len]);
    }
    String::from_utf8(printed).expect("it is UTF-8")
}

pub fn in_terminal(command: &mut Command) -> (bool, String) {
    let (terminal, stdout) = open_terminal();
    let child = command.stdout(Stdio::from(stdout)).stderr(Stdio::piped()).spawn();
    let child = child.expect("command started");
    command.stdout(Stdio::null());
    let printed = read_terminal(terminal).replace("\r\n", "\n");
    let output = child.wait_with_output().expect("command ran");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    (output.status.success(), printed)
}

// <llm-prose>
/// Splits `text` into words without color escapes or backticks.
///
/// We also drop `·` separators because wrapping a line at one removes it.
// </llm-prose>
pub fn words(text: &str) -> Vec<String> {
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, sequence)) = rest.split_once("\u{1b}[") {
        plain.push_str(before);
        rest = sequence.split_once('m').expect("it is a color").1;
    }
    plain.push_str(rest);
    let plain = plain.replace('`', "");
    plain.split_whitespace().filter(|word| *word != "·").map(str::to_owned).collect()
}
