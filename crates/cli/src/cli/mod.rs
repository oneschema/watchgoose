// SPDX-License-Identifier: MPL-2.0

mod daemon;
mod imp;
pub mod launch;
pub mod service;
#[cfg(windows)]
mod starter;
mod watchgoose;
mod watchman;

pub use imp::main;
