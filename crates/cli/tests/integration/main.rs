// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
// Tests of logic shared across operating systems run only on Linux because they need
// exact file lists.
// </llm-prose>

#[cfg(target_os = "linux")]
mod answers;
#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod compat_script;
#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod connect;
mod connect_everywhere;
#[cfg(target_os = "linux")]
mod connections;
#[cfg(target_os = "linux")]
mod containers;
#[cfg(target_os = "linux")]
mod contract;
#[cfg(target_os = "linux")]
mod doctor;
mod events;
#[cfg(target_os = "linux")]
mod full_crawls;
#[cfg_attr(not(target_os = "linux"), expect(dead_code))]
mod harness;
#[cfg(target_os = "linux")]
#[expect(dead_code)]
#[path = "../../../gander/tests/integration/helpers.rs"]
mod helpers;
mod install;
#[cfg(unix)]
mod lifecycle;
#[cfg(target_os = "linux")]
#[expect(dead_code)]
#[path = "../../../gander/tests/integration/mirror.rs"]
mod mirror;
#[cfg(unix)]
mod processes;
#[cfg(target_os = "linux")]
mod promises;
#[cfg(target_os = "linux")]
mod protocol;
#[cfg(target_os = "linux")]
mod queries;
#[cfg(target_os = "linux")]
mod release_script;
#[cfg(target_os = "linux")]
mod restore;
#[cfg(unix)]
mod roots;
#[cfg(target_os = "linux")]
mod scm;
#[cfg(target_os = "linux")]
mod status;
#[cfg(target_os = "linux")]
mod subscriptions;
#[cfg(target_os = "linux")]
mod threads;
#[cfg(target_os = "linux")]
mod triggers;
#[cfg(target_os = "linux")]
mod watchgoose;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_triggers;
