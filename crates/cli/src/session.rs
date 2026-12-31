// SPDX-License-Identifier: MPL-2.0

pub mod subscription;

use crate::{
    caller::Caller,
    commands::Command,
    environment::Environment,
    error::CommandError,
    events::EventSender,
    logging::{Log, Threshold},
    paths::LogTarget,
    peer::{Client, ClientId, Peer},
    query::DEFAULT_SYNC_TIMEOUT,
    registry::{IfNotWatched, Project, Registry, Resolved, RootInUse},
    root::SyncError,
    server::{ClientList, StopRequest},
    value::{Object, Value, object},
};
use iddqd::IdOrdMap;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use subscription::Subscription;
use tokio::time;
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
    pub caller: Caller,
    pub duplicate_key: Option<String>,
    events: EventSender,
    subscriptions: IdOrdMap<Subscription>,
}

impl Session {
    pub fn new(
        id: ClientId,
        host: Host,
        peer: Peer,
        caller: Caller,
        events: EventSender,
    ) -> Self {
        Self {
            id,
            host,
            peer,
            caller,
            duplicate_key: None,
            events,
            subscriptions: IdOrdMap::new(),
        }
    }

    // <llm-prose>
    /// Runs one command and returns its answer messages in order.
    ///
    /// The caller sends them only after this returns, so a client that doesn't read can't
    /// delay what the command does for other clients.
    // </llm-prose>
    pub async fn answer(&mut self, request: &Value) -> Reply {
        self.caller.asked = Instant::now();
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

    // <llm-prose>
    /// Resolves the root like `root`, timing out after `sync_timeout` in `options`
    /// (measured from when the request arrived).
    // </llm-prose>
    pub async fn root_in_time(
        &self,
        args: &[Value],
        if_not_watched: IfNotWatched,
        options: Option<&Value>,
    ) -> Result<RootInUse, CommandError> {
        let options = options.and_then(Value::as_object);
        let timeout = options.and_then(|options| options.get("sync_timeout"));
        // <llm-prose>
        // A `sync_timeout` of zero means not waiting for a sync, so finding the root uses
        // the default timeout. The command itself reports invalid values.
        // </llm-prose>
        let timeout = timeout.and_then(Value::as_unsigned).filter(|ms| *ms > 0);
        let timeout = timeout.map_or(DEFAULT_SYNC_TIMEOUT, Duration::from_millis);
        let left = timeout.saturating_sub(self.caller.asked.elapsed());
        let root = time::timeout(left, self.root(args, if_not_watched)).await;
        root.unwrap_or_else(|_| {
            let error = SyncError::TimedOut(timeout);
            Err(CommandError::query_exec(format!("synchronization failed: {error}")))
        })
    }

    pub async fn root(
        &self,
        args: &[Value],
        if_not_watched: IfNotWatched,
    ) -> Result<RootInUse, CommandError> {
        let path = args
            .get(1)
            .ok_or_else(|| {
                CommandError::RootResolve("wrong number of arguments".to_owned())
            })?
            .as_path()
            .ok_or_else(|| {
                CommandError::RootResolve(
                    "invalid value for argument 1, expected a string naming the root dir"
                        .to_owned(),
                )
            })?;
        self.find_root(if_not_watched, async |if_not_watched| {
            self.host.registry.resolve(&path, if_not_watched).await
        })
        .await
    }

    pub async fn project(&self, path: &Path) -> Result<Project, CommandError> {
        self.find_root(IfNotWatched::Watch, async |if_not_watched| {
            self.host.registry.resolve_project(path, if_not_watched).await
        })
        .await
    }

    pub async fn root_unless_covered(
        &self,
        path: &Path,
    ) -> Result<Resolved, CommandError> {
        self.find_root(IfNotWatched::Watch, async |if_not_watched| {
            self.host.registry.resolve_unless_covered(path, if_not_watched).await
        })
        .await
    }

    async fn find_root<T, F>(
        &self,
        if_not_watched: IfNotWatched,
        find: F,
    ) -> Result<T, CommandError>
    where
        F: AsyncFnOnce(IfNotWatched) -> Result<T, CommandError>,
    {
        let if_not_watched = match self.peer.client {
            Client::Owner => if_not_watched,
            Client::OtherUser => IfNotWatched::Fail,
        };
        let limit = self.host.environment.limits.abandoned;
        let found = self.caller.unless_gone_for(limit, find(if_not_watched)).await?;
        found.map_err(|error| match (self.peer.client, error) {
            (Client::OtherUser, CommandError::RootResolve(reason)) => {
                CommandError::RootResolve(format!(
                    "{reason} (this may be because you are not the process owner)"
                ))
            }
            (Client::Owner | Client::OtherUser, error) => error,
        })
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
    pub registry: Registry,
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

#[cfg(all(test, target_os = "linux"))]
mod testing;
#[cfg(all(test, target_os = "linux"))]
mod tests;
