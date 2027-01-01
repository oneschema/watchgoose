// SPDX-License-Identifier: MPL-2.0

mod imp;
pub mod subscription;

pub use imp::{
    DaemonStart, Host, Lease, Reply, Session, StateArgs, WATCHMAN_VERSION, response,
};

#[cfg(all(test, target_os = "linux"))]
mod random;

#[cfg(all(test, target_os = "linux"))]
mod testing;

#[cfg(all(test, target_os = "linux"))]
mod tests;
