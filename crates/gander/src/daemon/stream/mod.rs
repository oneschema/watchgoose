// SPDX-License-Identifier: MPL-2.0

mod opened;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub(super) use opened::Opened;
#[cfg(unix)]
pub(super) use unix::*;
#[cfg(windows)]
pub(super) use windows::*;
