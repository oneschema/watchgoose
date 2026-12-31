// SPDX-License-Identifier: MPL-2.0

mod background;
mod command;
mod errors;
mod files;
mod inspect;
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
    priority_problem, raise_file_limit, redirect_output, signal_of, spawn_in_background,
    stop_sharing_handles,
};
pub use command::{
    ArgsRoom, ChildExits, CommandId, RunningCommand, check_command, outcome_of,
    program_in,
};
pub use errors::{describe_watch_limit, is_permanent, is_start_retryable};
pub use files::{
    StateDirError, access_time_of, canonicalize, check_state_file, config_home,
    dir_for_socket, find_state_dir, is_known_to_be_canonical, lock_path, open_and_lock,
    open_if_special, open_without_waiting, permanent_dir, plain_path,
    prepare_private_dir, prepare_state_dir, sync_dir,
};
pub use inspect::{directory_state, is_program, lock_owner};
pub use names::{HAS_BACKSLASH_SEPARATORS, bytes_of, name_from, shown_path};
pub use own_file::OwnFile;
#[cfg(test)]
pub use pipe::pair;
pub use pipe::{
    AddressError, ListenError, Listener, Stream, ToolStream, check_address, connect,
    default_address, finish, has_left,
};
pub use process::StoppingProcess;
pub use signals::{StopSignal, StopSignals, prepare_signals};
use std::{io, path::Path};
pub use terminal::{device_name, owner_names, terminal_width};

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
