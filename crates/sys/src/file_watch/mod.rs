// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "illumos")]
mod illumos;
mod imp;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(test, unix))]
mod tests;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "illumos")]
pub use illumos::{FileCalls, NativeQueue};
#[cfg(target_os = "linux")]
pub use linux::{FileCalls, NativeQueue};
#[cfg(target_os = "macos")]
pub use macos::{FileCalls, NativeQueue};
#[cfg(windows)]
pub use windows::{FileCalls, NativeQueue};
