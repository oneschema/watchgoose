// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
// Tests of logic shared across operating systems run only on Linux because they need
// exact file lists.
// </llm-prose>

#[cfg(target_os = "linux")]
mod answers;
#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod connect;
#[cfg(target_os = "linux")]
mod connections;
#[cfg(target_os = "linux")]
mod containers;
mod events;
#[cfg_attr(not(target_os = "linux"), expect(dead_code))]
mod harness;
#[cfg(unix)]
mod lifecycle;
#[cfg(unix)]
mod processes;
#[cfg(target_os = "linux")]
mod promises;
#[cfg(target_os = "linux")]
mod protocol;
#[cfg(target_os = "linux")]
mod queries;
#[cfg(target_os = "linux")]
mod restore;
#[cfg(unix)]
mod roots;
#[cfg(target_os = "linux")]
mod scm;
#[cfg(target_os = "linux")]
mod subscriptions;
#[cfg(target_os = "linux")]
mod threads;
#[cfg(target_os = "linux")]
mod triggers;
#[cfg(target_os = "linux")]
mod watchy;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_triggers;
