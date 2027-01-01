// SPDX-License-Identifier: MPL-2.0

mod daemon;
mod imp;
pub mod launch;
pub mod service;
mod watchman;
mod watchy;

pub use imp::main;
