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
    /// The `watchgoose` command-line tool couldn't be started, for example because it
    /// isn't on `PATH`.
    // </llm-prose>
    #[error(
        "can't run `watchgoose`, which finds the daemon: {reason}; install it with \
         `cargo install --locked watchgoose-cli`, or add its directory to PATH"
    )]
    NoProgram { reason: String },
    // <llm-prose>
    /// `watchgoose` ran, but reported an error (such as an invalid config) or returned
    /// output that couldn't be parsed. `reason` says which.
    // </llm-prose>
    #[error("the program `watchgoose` failed: {reason}")]
    ProgramFailed { reason: String },
    // <llm-prose>
    /// Nothing is listening on the socket.
    // </llm-prose>
    #[error(
        "watchgoose isn't running on {}. Run `watchgoose start` (with `--socket` if that \
         isn't its default socket), then try again",
        socket.display()
    )]
    NotRunning { socket: PathBuf },
    // <llm-prose>
    /// Gander couldn't verify that the daemon belongs to you, for example because another
    /// user owns the socket. Nothing was sent to it.
    // </llm-prose>
    #[error("the daemon on {} can't be trusted: {reason}", socket.display())]
    NotOurs { socket: PathBuf, reason: String },
    // <llm-prose>
    /// Your program and the daemon can't communicate.
    ///
    /// For example, they may share no protocol version or come from different development
    /// builds of watchgoose, in which case `reason` says what to update or restart.
    /// Another program can also be listening on the socket, and then `reason` contains
    /// its answer. To replace the daemon with the installed one, run `watchgoose stop`
    /// and then `watchgoose start`.
    // </llm-prose>
    #[error("can't use the daemon on {}: {reason}", socket.display())]
    Incompatible { socket: PathBuf, reason: String },
    // <llm-prose>
    /// The daemon and your program see different `/` directories.
    // </llm-prose>
    #[error(
        "the daemon on {} sees a different file system than this program, so its responses would \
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
