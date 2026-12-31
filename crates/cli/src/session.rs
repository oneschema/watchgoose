// SPDX-License-Identifier: MPL-2.0

use crate::{
    commands::Command,
    environment::Environment,
    error::CommandError,
    events::EventSender,
    logging::{Log, Threshold},
    paths::LogTarget,
    peer::{ClientId, Peer},
    server::{ClientList, StopRequest},
    value::{Object, Value, object},
};
use std::sync::Arc;
use tracing::{debug, info};

// <llm-prose>
/// Clients compare this against the Watchman release that introduced a feature to decide
/// whether they can use it.
// </llm-prose>
pub const WATCHMAN_VERSION: &str = "2026.12.14.00";

pub struct Session {
    pub id: ClientId,
    pub host: Host,
    pub peer: Peer,
    pub duplicate_key: Option<String>,
    events: EventSender,
}

impl Session {
    pub fn new(id: ClientId, host: Host, peer: Peer, events: EventSender) -> Self {
        Self { id, host, peer, duplicate_key: None, events }
    }

    // <llm-prose>
    /// Runs one command and returns its answer messages in order.
    ///
    /// The caller sends them only after this returns, so a client that doesn't read can't
    /// delay what the command does for other clients.
    // </llm-prose>
    pub async fn answer(&mut self, request: &Value) -> Reply {
        let result = match Command::parse(request, self) {
            Ok((command, args)) => {
                debug!("dispatch_command: {}", command.name);
                match &self.duplicate_key {
                    Some(key) => Err(CommandError::duplicate_key(key)),
                    None => command.answer(self, args).await,
                }
            }
            Err(error) => Err(error),
        };
        result.unwrap_or_else(Reply::from)
    }

    pub async fn set_log_threshold(&self, threshold: Threshold) {
        let log = match &self.host.mode {
            Mode::Daemon { log, .. } => log,
            Mode::CommandLine => return,
        };
        match threshold {
            Threshold::Off => log.unsubscribe(self.id).await,
            Threshold::Errors | Threshold::Everything => {
                log.subscribe(self.id, threshold, self.events.clone()).await;
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        match &self.host.mode {
            Mode::Daemon { log, .. } => log.forget(self.id),
            Mode::CommandLine => {}
        }
    }
}

#[derive(Clone, Debug)]
pub struct Host {
    pub environment: Arc<Environment>,
    pub log: LogTarget,
    pub mode: Mode,
}

#[derive(Clone, Debug)]
pub enum Mode {
    Daemon { stop: StopRequest, log: Log, clients: ClientList },
    CommandLine,
}

#[derive(Debug)]
pub enum Reply {
    Messages(Vec<Object>),
}

impl Reply {
    pub fn into_messages(self) -> Vec<Object> {
        match self {
            Self::Messages(messages) => messages,
        }
    }
}

impl From<Object> for Reply {
    fn from(message: Object) -> Self {
        Self::Messages(vec![message])
    }
}

impl From<CommandError> for Reply {
    fn from(error: CommandError) -> Self {
        info!("send_error_response: {error}");
        response([("error", Value::Text(error.to_string()))]).into()
    }
}

pub fn response<const N: usize>(entries: [(&str, Value); N]) -> Object {
    let mut response = object(entries);
    response.insert("version".to_owned(), Value::text(WATCHMAN_VERSION));
    response
}
