// SPDX-License-Identifier: MPL-2.0

mod background;
mod container;
mod files;
mod listener;
mod names;
mod own_file;
mod peer;
mod signals;
mod state_dir;
mod stream;

pub use background::{
    exit_after, give_up_inherited_files, open_log, open_null, priority_problem,
    raise_file_limit, redirect_output,
};
pub use files::{canonicalize, lock_path, open_and_lock, permanent_dir};
pub use listener::{AddressError, ListenError, Listener, check_address};
pub use names::{bytes_of, shown_path};
pub use own_file::OwnFile;
pub use peer::peer_of;
pub use signals::{StopSignal, StopSignals};
pub use state_dir::{
    StateDirError, check_state_file, default_address, prepare_state_dir,
};
#[cfg(test)]
pub use stream::pair;
pub use stream::{Stream, ToolStream, connect, finish, has_left};

#[cfg(target_os = "linux")]
pub const WATCHER: &str = "inotify";
#[cfg(target_os = "macos")]
pub const WATCHER: &str = "fsevents";
#[cfg(target_os = "illumos")]
pub const WATCHER: &str = "portfs";

pub const ADDRESS_FIELD: &str = "unix_domain";
