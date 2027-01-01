// SPDX-License-Identifier: MPL-2.0

mod backend;
mod case;
#[cfg(unix)]
mod conformance;
mod deltas;
mod entries;
mod file_costs;
mod files;
#[cfg(target_os = "linux")]
mod full_crawls;
mod helpers;
mod ignore;
mod ignore_choices;
#[cfg(feature = "daemon")]
mod index;
#[cfg(unix)]
mod lifetime_model;
#[cfg(target_os = "linux")]
mod lifetimes;
mod local;
mod local_files;
mod local_subscriptions;
mod lost_roots;
mod mirror;
#[cfg(target_os = "linux")]
mod mount_over_root;
#[cfg(target_os = "linux")]
mod mounts;
#[cfg(target_os = "linux")]
mod namespace;
mod queries;
#[cfg(target_os = "macos")]
mod registrations;
mod runtimes;
mod snapshots;
mod statistics;
mod subscriptions;
#[cfg(unix)]
mod unix_queries;
mod waits;
#[cfg(windows)]
mod windows;
