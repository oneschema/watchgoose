// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;
use thiserror::Error;

// <llm-prose>
/// Why connecting to the daemon failed.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ConnectError {
    // <llm-prose>
    /// Nothing is listening on the socket.
    // </llm-prose>
    #[error("no daemon is running on {}", socket.display())]
    NotRunning { socket: PathBuf },
    // <llm-prose>
    /// Watchy couldn't verify that the daemon belongs to you, for example because another
    /// user owns the socket. Nothing was sent to it.
    // </llm-prose>
    #[error("the daemon on {} can't be trusted: {reason}", socket.display())]
    NotOurs { socket: PathBuf, reason: String },
    // <llm-prose>
    /// Your program and the daemon can't communicate.
    ///
    /// For example, they may share no protocol version or come from different development
    /// builds of watchy, in which case `reason` says what to update or restart. Another
    /// program can also be listening on the socket, and then `reason` contains its
    /// answer. Run `watchy stop` to stop the daemon.
    // </llm-prose>
    #[error("can't use the daemon on {}: {reason}", socket.display())]
    Incompatible { socket: PathBuf, reason: String },
    // <llm-prose>
    /// The daemon and your program see different `/` directories.
    // </llm-prose>
    #[error(
        "the daemon on {} sees a different file system than this program, so its answers would \
         be about other files; if one of the two runs in a container or sandbox, start both on \
         the same side",
        socket.display()
    )]
    OtherFileSystem { socket: PathBuf },
    // <llm-prose>
    /// Connecting to the daemon or completing the first exchange failed.
    // </llm-prose>
    #[error("can't talk to the daemon on {}: {reason}", socket.display())]
    Failed { socket: PathBuf, reason: String },
}
