// SPDX-License-Identifier: MPL-2.0

use crate::display::human;
use std::{
    fs,
    path::{Path, PathBuf},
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
        let name = format!("99-watchy-{}.conf", self.name());
        system_root.join("etc/sysctl.d").join(name)
    }

    pub fn allowed(self, system_root: &Path) -> Result<u64, String> {
        let allowed = fs::read_to_string(self.path(system_root));
        let allowed = allowed.map_err(|error| error.to_string())?;
        allowed
            .trim()
            .parse()
            .map_err(|_| "the system's answer isn't a number".to_owned())
    }

    #[cfg(target_os = "linux")]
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
}
