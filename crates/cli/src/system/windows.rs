// SPDX-License-Identifier: MPL-2.0

mod background;
mod files;
mod names;
mod own_file;
mod pipe;
mod signals;

use crate::peer::{Client, Peer};
pub use background::{
    exit_after, give_up_inherited_files, open_log, open_null, priority_problem,
    raise_file_limit, redirect_output,
};
pub use files::{
    StateDirError, canonicalize, check_state_file, lock_path, open_and_lock,
    permanent_dir, prepare_state_dir,
};
pub use names::{bytes_of, shown_path};
pub use own_file::OwnFile;
#[cfg(test)]
pub use pipe::pair;
pub use pipe::{
    AddressError, ListenError, Listener, Stream, ToolStream, check_address, connect,
    default_address, finish, has_left,
};
pub use signals::{StopSignal, StopSignals};
use std::io;

// <llm-prose>
/// Watchman uses the same name.
// </llm-prose>
pub const WATCHER: &str = "win32";

// <llm-prose>
/// Watchman's Python client reads this field from `get-sockname`.
// </llm-prose>
pub const ADDRESS_FIELD: &str = "named_pipe";

// <llm-prose>
/// The pipe lets only its owner connect, so every client is the owner.
// </llm-prose>
pub fn peer_of(_stream: &Stream) -> io::Result<Peer> {
    Ok(Peer { client: Client::Owner, pid: None })
}
