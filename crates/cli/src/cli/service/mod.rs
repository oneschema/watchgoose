// SPDX-License-Identifier: MPL-2.0

mod common;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
#[cfg_attr(target_os = "linux", expect(dead_code))]
mod launchd;
#[cfg(target_os = "illumos")]
mod smf;
#[cfg(target_os = "linux")]
mod systemd;
#[cfg(target_os = "linux")]
mod unit;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub use launchd::{install, start_installed, stop_installed, uninstall};
#[cfg(target_os = "illumos")]
pub use smf::{install, start_installed, stop_installed, uninstall};
#[cfg(target_os = "linux")]
pub use systemd::{install, start_installed, stop_installed, uninstall};
#[cfg(windows)]
pub use windows::{install, start_installed, stop_installed, supervise, uninstall};
