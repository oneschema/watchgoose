// SPDX-License-Identifier: MPL-2.0

use super::{Command, run};
use crate::{
    error::CommandError,
    heap,
    peer::Client,
    session::{Mode, Reply, Session, response},
    value::Value,
};
use watchy_types::{daemon_status::ProcessMemory, units::ByteSize};

pub(super) const COMMANDS: &[Command] = &[
    Command::owner("debug-drop-privs", run!(debug_drop_privs)),
    Command::anyone("debug-status", run!(debug_status)),
];

async fn debug_drop_privs(
    session: &mut Session,
    _: &[Value],
) -> Result<Reply, CommandError> {
    session.peer.client = Client::OtherUser;
    Ok(response([("owner", Value::Bool(false))]).into())
}

async fn debug_status(session: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    let clients = match &session.host.mode {
        Mode::Daemon { clients, .. } => clients.get().await,
        Mode::CommandLine => Vec::new(),
    };
    let answer = response([
        ("clients", Value::Array(clients)),
        ("watchy_process", process_memory()),
    ]);
    Ok(answer.into())
}

fn process_memory() -> Value {
    let Some(ProcessMemory { now, peak }) = heap::process_memory() else {
        return Value::object([]);
    };
    let bytes = |ByteSize(bytes)| Value::Int(bytes.cast_signed());
    Value::object([("memory_bytes", bytes(now)), ("peak_memory_bytes", bytes(peak))])
}
