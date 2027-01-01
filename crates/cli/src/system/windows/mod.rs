// SPDX-License-Identifier: MPL-2.0

mod background;
mod command;
mod errors;
mod files;
mod imp;
mod inspect;
mod job;
mod lifetime;
mod names;
mod own_file;
mod pipe;
mod process;
mod signals;
mod terminal;

pub use background::{
    exit_after, give_up_inherited_files, leave_terminal, open_log, open_null,
    priority_problem, raise_file_limit, redirect_output, spawn_in_background,
    stop_sharing_handles,
};
pub use command::{
    ArgsRoom, ChildExits, CommandId, RunningCommand, check_command, outcome_of,
    program_in,
};
pub use errors::{describe_watch_limit, is_permanent, is_start_retryable};
pub use files::{
    StateDirError, access_time_of, canonicalize, check_state_file, config_homes,
    dir_for_socket, find_state_dir, is_known_to_be_canonical, lock_path, open_and_lock,
    open_if_special, open_without_waiting, permanent_dir, plain_path,
    prepare_private_dir, prepare_state_dir, sync_dir,
};
pub use imp::{ADDRESS_FIELD, WATCHER, check_vantage, peer_of, vantage_fields};
pub use inspect::{directory_state, is_program, lock_owner};
pub use lifetime::{SharedLifetime, leave_console_events_to_child};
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
pub use terminal::{device_name, owner_names, terminal_width};
