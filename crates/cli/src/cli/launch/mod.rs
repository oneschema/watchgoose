// SPDX-License-Identifier: MPL-2.0

mod launcher;
pub mod spawn;

pub use launcher::{
    LaunchError, Launcher, Location, SPAWN_TIMEOUT, Started, load_config,
};
