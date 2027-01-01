// SPDX-License-Identifier: MPL-2.0

use super::Stream;

// <llm-prose>
/// Any user can listen on a socket or create a named pipe, so we verify ownership before
/// sending anything.
// </llm-prose>
#[derive(Debug)]
pub(in crate::daemon) enum Opened {
    Ours(Stream),
    NotOurs { reason: String },
}
