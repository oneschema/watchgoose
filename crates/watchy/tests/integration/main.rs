// SPDX-License-Identifier: MPL-2.0

mod backend;
mod case;
#[cfg(unix)]
mod conformance;
mod helpers;
mod ignore;
mod ignore_choices;
#[cfg(unix)]
mod lifetime_model;
#[cfg(target_os = "linux")]
mod lifetimes;
mod lost_roots;
#[cfg(target_os = "linux")]
mod mount_over_root;
#[cfg(target_os = "linux")]
mod mounts;
#[cfg(target_os = "linux")]
mod namespace;
#[cfg(target_os = "macos")]
mod registrations;
mod runtimes;
mod snapshots;
mod statistics;
mod waits;
