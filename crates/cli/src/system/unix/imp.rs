// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
pub const WATCHER: &str = "inotify";
#[cfg(target_os = "macos")]
pub const WATCHER: &str = "fsevents";
#[cfg(target_os = "illumos")]
pub const WATCHER: &str = "portfs";

pub const ADDRESS_FIELD: &str = "unix_domain";
