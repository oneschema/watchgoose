// SPDX-License-Identifier: MPL-2.0

use crate::display::human;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LEAST_WATCHES: u64 = 1024 * 1024;
const LEAST_INSTANCES: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InotifyLimit {
    Watches,
    Instances,
}

impl InotifyLimit {
    pub fn name(self) -> &'static str {
        match self {
            Self::Watches => "max_user_watches",
            Self::Instances => "max_user_instances",
        }
    }

    pub fn path(self, system_root: &Path) -> PathBuf {
        system_root.join("proc/sys/fs/inotify").join(self.name())
    }

    // <llm-prose>
    /// `sysctl` loads these files in name order and the last wins, so the filename starts
    /// with `99-`.
    // </llm-prose>
    pub fn file(self, system_root: &Path) -> PathBuf {
        let name = format!("99-watchgoose-{}.conf", self.name());
        system_root.join("etc/sysctl.d").join(name)
    }

    pub fn allowed(self, system_root: &Path) -> Result<u64, String> {
        let allowed = fs::read_to_string(self.path(system_root));
        let allowed = allowed.map_err(|error| error.to_string())?;
        allowed
            .trim()
            .parse()
            .map_err(|_| "the system's response isn't a number".to_owned())
    }

    pub fn configured(self, system_root: &Path) -> Option<u64> {
        let setting = fs::read_to_string(self.file(system_root)).ok()?;
        let (name, value) = setting.trim().split_once('=')?;
        let is_ours = name.trim() == format!("fs.inotify.{}", self.name());
        value.trim().parse().ok().filter(|_| is_ours)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sysctl {
    pub limit: InotifyLimit,
    pub value: u64,
}

impl Sysctl {
    // <llm-prose>
    /// Derives the value from `needed`, not the current limit, so repeated `--fix` runs
    /// don't raise it further.
    // </llm-prose>
    pub fn raise(limit: InotifyLimit, needed: u64) -> Self {
        let least = match limit {
            InotifyLimit::Watches => LEAST_WATCHES,
            InotifyLimit::Instances => LEAST_INSTANCES,
        };
        // <llm-prose>
        // The kernel keeps these in an `int`.
        // </llm-prose>
        let most = i32::MAX.cast_unsigned().into();
        let value = needed.saturating_mul(2).max(least).min(most);
        Self { limit, value }
    }

    pub fn change(self) -> String {
        format!(
            "raise `fs.inotify.{}` to {}",
            self.limit.name(),
            human::number(self.value)
        )
    }

    pub fn setting(self) -> String {
        format!("fs.inotify.{}={}", self.limit.name(), self.value)
    }

    pub fn effect(self) -> &'static str {
        match self.limit {
            InotifyLimit::Watches => {
                "New watches can use the higher limit immediately. At its next background check, \
                 watchgoose will try again to watch the directories it couldn't watch."
            }
            InotifyLimit::Instances => "Programs can use it at once.",
        }
    }

    pub fn is_permitted(self, system_root: &Path) -> bool {
        OpenOptions::new().write(true).open(self.limit.path(system_root)).is_ok()
    }

    // <llm-prose>
    /// Applies the same change as `commands`, but refuses to lower a limit raised while
    /// the prompt was waiting.
    // </llm-prose>
    pub fn apply(self, system_root: &Path, way: Way) -> Result<(), String> {
        let allowed = self.limit.allowed(system_root)?;
        let highest = allowed.max(self.limit.configured(system_root).unwrap_or(0));
        if highest >= self.value {
            let highest = human::number(highest);
            return Err(format!(
                "the limit is set to {highest} by now, so it wasn't changed"
            ));
        }
        match way {
            Way::Directly => self.write(system_root),
            Way::WithSudo => self.write_with_sudo(),
        }
    }

    fn write(self, system_root: &Path) -> Result<(), String> {
        let file = self.limit.file(system_root);
        fs::write(&file, format!("{}\n", self.setting()))
            .map_err(|error| format!("can't write {}: {error}", file.display()))?;
        let limit = self.limit.path(system_root);
        fs::write(&limit, self.value.to_string())
            .map_err(|error| format!("can't write {}: {error}", limit.display()))
    }

    fn write_with_sudo(self) -> Result<(), String> {
        let file = self.limit.file(Path::new("/"));
        let mut tee = Command::new("sudo");
        tee.arg("tee").arg(&file).stdin(Stdio::piped()).stdout(Stdio::null());
        run(&mut tee, format!("{}\n", self.setting()).as_bytes())?;
        let mut sysctl = Command::new("sudo");
        sysctl.args(["sysctl", "-p"]).arg(&file).stdin(Stdio::null());
        run(sysctl.stdout(Stdio::null()), b"")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Directly,
    WithSudo,
}

fn run(command: &mut Command, input: &[u8]) -> Result<(), String> {
    let failed = |error: io::Error| format!("can't run `sudo`: {error}");
    let mut child = command.spawn().map_err(failed)?;
    let written = child.stdin.take().map_or(Ok(()), |mut stdin| stdin.write_all(input));
    let status = child.wait().map_err(failed)?;
    if !status.success() {
        return Err(format!("`sudo` ended with {status}"));
    }
    written.map_err(|error| format!("`sudo` didn't read the new setting: {error}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_doesnt_read_its_input_has_failed() {
        // <llm-prose>
        // 16 MiB exceeds a pipe's buffer, so `write_all` can't succeed.
        // </llm-prose>
        let input = vec![b'x'; 16 << 20];
        let mut command = Command::new("true");
        let error = run(command.stdin(Stdio::piped()), &input);
        let error = error.expect_err("nobody reads the input");
        assert!(error.starts_with("`sudo` didn't read"), "{error}");
    }
}
