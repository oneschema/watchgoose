// SPDX-License-Identifier: MPL-2.0

use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InotifyLimit {
    Watches,
}

impl InotifyLimit {
    pub fn name(self) -> &'static str {
        match self {
            Self::Watches => "max_user_watches",
        }
    }

    pub fn path(self, system_root: &Path) -> PathBuf {
        system_root.join("proc/sys/fs/inotify").join(self.name())
    }

    pub fn allowed(self, system_root: &Path) -> Result<u64, String> {
        let allowed = fs::read_to_string(self.path(system_root));
        let allowed = allowed.map_err(|error| error.to_string())?;
        allowed
            .trim()
            .parse()
            .map_err(|_| "the system's answer isn't a number".to_owned())
    }
}
