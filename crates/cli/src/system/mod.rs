// SPDX-License-Identifier: MPL-2.0

mod imp;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub use imp::{DirectoryState, Exit, Lost, Opened, Warn, is_missing, is_not_running};
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;
