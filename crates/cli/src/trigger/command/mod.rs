// SPDX-License-Identifier: MPL-2.0

mod imp;

pub(super) use imp::{Outputs, PipeReader, Prepared, StartError};

#[cfg(all(test, target_os = "linux"))]
mod tests;
