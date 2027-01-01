// SPDX-License-Identifier: MPL-2.0

mod imp;

pub(super) use imp::StateSync;

#[cfg(all(test, target_os = "linux"))]
mod tests;
