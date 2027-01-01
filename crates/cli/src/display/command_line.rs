// SPDX-License-Identifier: MPL-2.0

use super::printable::Printable;
use crate::sysctl::Sysctl;
use std::{fmt, path::Path};
use watchgoose_types::{paths::PathBytes, units::ProcessId};

// <llm-prose>
/// A shell command the user can copy. Only this module can construct one, so every path
/// in it is quoted.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandLine(String);

impl CommandLine {
    pub fn kill(process: ProcessId) -> Self {
        Self(format!("kill {process}"))
    }
}

impl fmt::Display for CommandLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Arg<'a> {
    Is(&'static str),
    Path(&'a PathBytes),
}

// <llm-prose>
/// Intentionally lacks `Default` so callers suggesting a command must decide on `socket`.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Shell<'a> {
    // <llm-prose>
    /// Set when the daemon uses a non-default socket, so suggested commands don't reach a
    /// different daemon.
    // </llm-prose>
    pub socket: Option<&'a PathBytes>,
    pub config_file: Option<&'a PathBytes>,
    pub home: Option<&'a PathBytes>,
}

impl Shell<'_> {
    pub fn watchgoose(self, args: &[Arg<'_>]) -> CommandLine {
        self.command("watchgoose", "--socket", args)
    }

    pub fn watchman(self, args: &[Arg<'_>]) -> CommandLine {
        self.command("watchgoose watchman", "--sockname", args)
    }

    fn command(
        self,
        program: &str,
        socket_option: &'static str,
        args: &[Arg<'_>],
    ) -> CommandLine {
        let mut line = program.to_owned();
        let socket =
            self.socket.map(|socket| [Arg::Is(socket_option), Arg::Path(socket)]);
        for arg in socket.iter().flatten().chain(args) {
            line.push(' ');
            match arg {
                Arg::Is(word) => line.push_str(word),
                Arg::Path(path) => line.push_str(&self.quote(path)),
            }
        }
        CommandLine(line)
    }

    pub fn restart(self) -> [CommandLine; 2] {
        [self.watchgoose(&[Arg::Is("stop")]), self.start()]
    }

    // <llm-prose>
    /// Use this instead of `gander(&[Arg::Is("start")])`, which would leave out
    /// `config_file`.
    // </llm-prose>
    pub fn start(self) -> CommandLine {
        let mut args = vec![Arg::Is("start")];
        if let Some(config_file) = self.config_file {
            args.extend([Arg::Is("--config-file"), Arg::Path(config_file)]);
        }
        self.watchgoose(&args)
    }

    fn quote(self, path: &PathBytes) -> String {
        const PLACEHOLDER: &str = "PATH";
        let whole = Printable::path(path, None);
        let whole = whole.as_str();
        // <llm-prose>
        // If `Printable` escaped the path, it would name another file.
        // </llm-prose>
        if path.0 != whole.as_bytes() {
            return PLACEHOLDER.to_owned();
        }
        // <llm-prose>
        // `cmd` on Windows doesn't expand `~`.
        // </llm-prose>
        let home = self.home.filter(|_| !cfg!(windows));
        let short = Printable::path(path, home);
        if short.as_str().chars().all(is_plain) {
            short.as_str().to_owned()
        } else if whole.contains(cant_be_quoted) {
            PLACEHOLDER.to_owned()
        } else if cfg!(windows) {
            format!("\"{whole}\"")
        } else {
            format!("'{}'", whole.replace('\'', r"'\''"))
        }
    }
}

impl Sysctl {
    pub fn commands(self) -> [CommandLine; 2] {
        let file = self.limit.file(Path::new("/"));
        let file = file.display();
        [
            CommandLine(format!("echo {} | sudo tee {file}", self.setting())),
            CommandLine(format!("sudo sysctl -p {file}")),
        ]
    }
}

pub fn quoted_words(words: &[PathBytes]) -> Printable {
    let mut line = Printable::new("");
    for (index, word) in words.iter().enumerate() {
        if index > 0 {
            line.append(&Printable::new(" "));
        }
        line.append(&quoted_word(word));
    }
    line
}

fn quoted_word(PathBytes(word): &PathBytes) -> Printable {
    let lines = word.split(|byte| *byte == b'\n').collect::<Vec<_>>();
    let shown = Printable::path(&PathBytes(lines.join(&b"\\n"[..])), None);
    let text = shown.as_str();
    let is_plain = text.chars().all(is_plain) && !text.is_empty();
    if is_plain && !text.starts_with('~') {
        shown
    } else if cfg!(windows) {
        Printable::new(&format!("\"{}\"", text.replace('"', "\\\"")))
    } else {
        Printable::new(&format!("'{}'", text.replace('\'', r"'\''")))
    }
}

fn is_plain(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || "/._~+-".contains(c)
        || (cfg!(windows) && r"\:".contains(c))
}

// <llm-prose>
/// - Our output wraps commands in backticks, so a backtick would end the command early.
/// - On Windows, no quoting for `"`, `$`, `%`, or `!` works in both `cmd` and PowerShell.
// </llm-prose>
fn cant_be_quoted(c: char) -> bool {
    c == '`' || (cfg!(windows) && "\"$%!".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::process::Command;

    const PLAIN: Shell<'_> = Shell { socket: None, config_file: None, home: None };

    fn path(path: &[u8]) -> PathBytes {
        PathBytes(path.to_vec())
    }

    fn watch(shell: Shell<'_>, name: &[u8]) -> String {
        shell.watchgoose(&[Arg::Is("watch"), Arg::Path(&path(name))]).0
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_reads_the_path_that_is_meant() {
        let home = path(b"/home/me");
        let shell = Shell { socket: None, config_file: None, home: Some(&home) };
        for name in
            ["/home/me/dev", "/home/me/My Project", "/a'b", "/$(x);&|*?[a]\"\\", "/über"]
        {
            let line = watch(shell, name.as_bytes());
            let script = line.replacen("watchgoose watch", "printf %s", 1);
            let mut sh = Command::new("sh");
            sh.args(["-c", &script]).env("HOME", "/home/me");
            let output = sh.output().expect("sh is installed");
            assert_eq!(String::from_utf8_lossy(&output.stdout), name, "{line}");
        }
    }

    #[test]
    fn a_path_that_a_command_cant_have_gets_a_placeholder() {
        for name in [&b"/a\xff"[..], b"/a\nb", b"/a\x1b[31m", b"/a`b"] {
            assert_eq!(watch(PLAIN, name), "watchgoose watch PATH");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_path_works_in_cmd_and_powershell() {
        let home = path(br"C:\Users\me");
        let shell = Shell { socket: None, config_file: None, home: Some(&home) };
        for (name, expected) in [
            (&br"C:\src"[..], r"C:\src"),
            (br"C:\Users\me\dev", r"C:\Users\me\dev"),
            (br"C:\My Project", r#""C:\My Project""#),
            (br"C:\it's (new) & old", r#""C:\it's (new) & old""#),
            (br"C:\100%", "PATH"),
            (br"C:\$HOME", "PATH"),
            (br"C:\a!", "PATH"),
            (b"C:\\a\xed\xa0\x80", "PATH"),
        ] {
            assert_eq!(watch(shell, name), format!("watchgoose watch {expected}"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_is_part_of_the_command() {
        let socket = path(b"/tmp/my sock");
        let shell = Shell { socket: Some(&socket), config_file: None, home: None };
        assert_eq!(
            shell.watchgoose(&[Arg::Is("stop")]).0,
            "watchgoose --socket '/tmp/my sock' stop"
        );
        let config_file = path(b"/my/config.toml");
        assert_eq!(
            Shell { config_file: Some(&config_file), ..shell }.start().0,
            "watchgoose --socket '/tmp/my sock' start --config-file /my/config.toml"
        );
        assert_eq!(
            shell.watchman(&[Arg::Is("version")]).0,
            "watchgoose watchman --sockname '/tmp/my sock' version"
        );
    }
}
