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

pub const JSON: Encoding = Encoding::Json(Style::Compact);
pub const BSER: Encoding = Encoding::Bser(bser::Version::V2 { capabilities: 0 });

pub fn request(command: &str, args: &[Value]) -> Value {
    Value::Array([&[Value::text(command)], args].concat())
}

#[derive(Debug, Error)]
pub enum ConversationError {
    #[error("can't send the command to the daemon: {0}")]
    Send(io::Error),
    #[error("can't read the daemon's response: {0}")]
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

    pub fn receive(&mut self) -> Result<Value, ConversationError> {
        let message = self.reader.read()?.ok_or(ConversationError::Closed)?;
        Ok(message.value)
    }
}
