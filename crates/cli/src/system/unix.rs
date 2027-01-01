// SPDX-License-Identifier: MPL-2.0

mod background;
mod command;
mod container;
mod errors;
mod files;
mod inspect;
mod listener;
mod names;
mod own_file;
mod peer;
mod process;
mod signals;
mod state_dir;
mod stream;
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
#[cfg(target_os = "linux")]
pub use container::{Container, has_limits_of_host};
pub use container::{check_vantage, vantage_fields};
pub use errors::{describe_watch_limit, is_permanent, is_start_retryable};
#[cfg(any(target_os = "illumos", target_os = "linux", target_os = "macos"))]
pub use files::state_home;
pub use files::{
    access_time_of, canonicalize, config_home, is_known_to_be_canonical, lock_path,
    open_and_lock, open_if_special, open_without_waiting, permanent_dir, plain_path,
    prepare_private_dir, sync_dir,
};
pub use inspect::{directory_state, is_program, lock_owner};
pub use listener::{AddressError, ListenError, Listener, check_address};
pub use names::{HAS_BACKSLASH_SEPARATORS, bytes_of, name_from, shown_path};
pub use own_file::OwnFile;
pub use peer::peer_of;
pub use process::StoppingProcess;
pub use signals::{StopSignal, StopSignals, prepare_signals};
pub use state_dir::{
    StateDirError, check_state_file, default_address, dir_for_socket, find_state_dir,
    prepare_state_dir,
};
#[cfg(test)]
pub use stream::pair;
pub use stream::{Stream, ToolStream, connect, finish, has_left};
pub use terminal::{device_name, owner_names, terminal_width};

#[cfg(target_os = "linux")]
pub const WATCHER: &str = "inotify";
#[cfg(target_os = "macos")]
pub const WATCHER: &str = "fsevents";
#[cfg(target_os = "illumos")]
pub const WATCHER: &str = "portfs";

pub const ADDRESS_FIELD: &str = "unix_domain";
