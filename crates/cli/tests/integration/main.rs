// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
// Tests of logic shared across operating systems run only on Linux because they need
// exact file lists.
// </llm-prose>

#[cfg_attr(not(target_os = "linux"), expect(dead_code))]
mod harness;
#[cfg(unix)]
mod lifecycle;
#[cfg(target_os = "linux")]
mod protocol;
#[cfg(target_os = "linux")]
mod threads;
#[cfg(windows)]
mod windows;
