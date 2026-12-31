// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser,
    json::Style,
    pdu::{Encoding, MessageReader, ReadError, write_message},
    system::ToolStream,
    value::Value,
};
use std::io;
use thiserror::Error;
use watchy_types::hello::InstanceId;

pub const JSON: Encoding = Encoding::Json(Style::Compact);
pub const BSER: Encoding = Encoding::Bser(bser::Version::V2 { capabilities: 0 });

pub fn request(command: &str, args: &[Value]) -> Value {
    Value::Array([&[Value::text(command)], args].concat())
}

#[derive(Debug, Error)]
pub enum ConversationError {
    #[error("can't send the command to the daemon: {0}")]
    Send(io::Error),
    #[error("can't read the daemon's answer: {0}")]
    Receive(#[from] ReadError),
    #[error("the daemon closed the connection")]
    Closed,
}

impl From<ConversationError> for String {
    fn from(error: ConversationError) -> Self {
        error.to_string()
    }
}

pub struct Conversation<'a> {
    stream: &'a ToolStream,
    reader: MessageReader<&'a ToolStream>,
}

impl<'a> Conversation<'a> {
    pub fn new(stream: &'a ToolStream) -> Self {
        Self { stream, reader: MessageReader::new(stream, bser::Sender::Daemon) }
    }

    pub fn exchange(
        &mut self,
        request: &Value,
        encoding: Encoding,
    ) -> Result<Value, ConversationError> {
        write_message(&mut &*self.stream, request, encoding)
            .map_err(ConversationError::Send)?;
        self.receive()
    }

    // <llm-prose>
    /// Returns `None` if the peer isn't a watchy daemon.
    ///
    /// Watchman ignores `shutdown-server` options, so check this on the same connection
    /// before sending `only_if_saved`.
    // </llm-prose>
    pub fn instance_id(
        &mut self,
        encoding: Encoding,
    ) -> Result<Option<InstanceId>, ConversationError> {
        let hello = self.exchange(&request("watchy-hello", &[]), encoding)?;
        let id = hello.get("instance_id").and_then(Value::as_str);
        Ok(id.map(|id| InstanceId(id.to_owned())))
    }

    pub fn receive(&mut self) -> Result<Value, ConversationError> {
        let message = self.reader.read()?.ok_or(ConversationError::Closed)?;
        Ok(message.value)
    }
}
