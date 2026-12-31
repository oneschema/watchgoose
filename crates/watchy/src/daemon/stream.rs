// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(super) use unix::*;
#[cfg(windows)]
pub(super) use windows::*;

// <llm-prose>
/// Any user can listen on a socket or create a named pipe, so we verify ownership before
/// sending anything.
// </llm-prose>
#[derive(Debug)]
pub(super) enum Opened {
    Ours(Stream),
    NotOurs { reason: String },
}
