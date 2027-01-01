// SPDX-License-Identifier: MPL-2.0

use super::Stream;
use crate::{
    peer::{Client, Peer},
    system::Warn,
    value::{Object, Value},
};
use std::{io, path::Path};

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
