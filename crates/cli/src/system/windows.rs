// SPDX-License-Identifier: MPL-2.0

mod background;
mod files;
mod names;
mod own_file;
mod pipe;
mod process;
mod signals;
mod terminal;

use crate::{
    peer::{Client, Peer},
    system::Warn,
    value::{Object, Value},
};
pub use background::{
    exit_after, give_up_inherited_files, leave_terminal, open_log, open_null,
    priority_problem, raise_file_limit, redirect_output, spawn_in_background,
    stop_sharing_handles,
};
pub use files::{
    StateDirError, canonicalize, check_state_file, dir_for_socket, lock_path,
    open_and_lock, permanent_dir, prepare_private_dir, prepare_state_dir,
};
pub use names::{bytes_of, shown_path};
pub use own_file::OwnFile;
#[cfg(test)]
pub use pipe::pair;
pub use pipe::{
    AddressError, ListenError, Listener, Stream, ToolStream, check_address, connect,
    default_address, finish, has_left,
};
pub use process::StoppingProcess;
pub use signals::{StopSignal, StopSignals};
use std::{io, path::Path};
pub use terminal::terminal_width;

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

// <llm-prose>
/// Clients in WSL see different files, but they can't connect to a named pipe.
// </llm-prose>
pub fn check_vantage(_answer: &Value, _socket: &Path, _warn: Warn) -> Result<(), String> {
    Ok(())
}

pub fn vantage_fields() -> Object {
    Object::new()
}
