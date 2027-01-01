// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Handles the native commands that only `Gander::connect_watchgoose` sends.
// </llm-prose>

use crate::{
    bser,
    error::{CommandError, WatchError},
    protocol::{cannot_encode, failed},
    registry::{DaemonExiting, IfNotWatched, RootInUse},
    root::{SyncError, count_paths},
    session::{Lease, Reply, Session},
    utf8::AcceptedStrings,
    value::Value,
};
use gander::{
    Errno, Error as LibraryError, RelPath, Wait,
    mounts::SeenRoot,
    wire::{BadMessage, Wire, error_to_message},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::BTreeSet, fmt::Display, future::pending, path::PathBuf};
use tokio::task::block_in_place;
use watchgoose_types::{
    error::RequestError,
    query,
    request::{Answer, Request, RootRequest, WatchRequest, WatchedTree},
    sync::{self, LookAgain},
    version::ProtocolVersion,
    watch::StartedWatch,
};

const MANY_PATHS: usize = 1_000;

pub async fn reply<F>(answer: F) -> Result<Reply, CommandError>
where
    F: Future<Output = Result<Vec<u8>, Refusal>>,
{
    match answer.await {
        Ok(message) => Ok(Reply::Encoded(message)),
        Err(Refusal::Command(error)) => Err(error),
        Err(Refusal::Request { text, error }) => failed(text, &error),
    }
}

pub enum Refusal {
    Command(CommandError),
    Request { text: String, error: RequestError },
}

impl From<CommandError> for Refusal {
    fn from(error: CommandError) -> Self {
        Self::Command(error)
    }
}

impl From<BadMessage> for Refusal {
    fn from(error: BadMessage) -> Self {
        Self::Command(invalid(error))
    }
}

impl From<LibraryError> for Refusal {
    fn from(error: LibraryError) -> Self {
        let text = error.to_string();
        match error_to_message(error) {
            Some(error) => Self::Request { text, error },
            None => Self::Command(CommandError::failed(text)),
        }
    }
}

fn invalid<E: Display>(error: E) -> CommandError {
    CommandError::validation(format!("invalid request: {error}"))
}

pub async fn watch(session: &mut Session, args: &[Value]) -> Result<Vec<u8>, Refusal> {
    let WatchRequest { path, mounts } = request(session, args)?;
    let path = PathBuf::from_message(path)?;
    let mounts = BTreeSet::from_iter(Vec::<RelPath>::from_message(mounts)?);
    let cant_watch = |reason: String, error: Option<Errno>| {
        let path = path.clone();
        Refusal::from(LibraryError::CantWatch { path, reason, error })
    };
    let registry = session.host.registry.clone();
    let watching = registry.find_or_watch(&path, IfNotWatched::Watch);
    let watched = session.caller.unless_gone(watching).await?;
    let watched = watched.map_err(|WatchError { error, errno }| match error {
        CommandError::RootResolve(reason) => cant_watch(reason, errno),
        CommandError::Failed(_)
        | CommandError::Validation(_)
        | CommandError::QueryParse(_)
        | CommandError::QueryExec(_)
        | CommandError::SourceControl(_) => cant_watch(error.to_string(), errno),
    })?;
    let root = watched.root;
    let looking = registry.look_up({
        let root = root.path().to_owned();
        move || SeenRoot::look_at(&root, mounts)
    });
    let SeenRoot { directory, mounts } = session.caller.unless_gone(looking).await??;
    let rules = root.library().ignore_rules().cloned();
    let started = StartedWatch {
        target: WatchedTree {
            root: root.path().to_owned().to_message(),
            watch: root.watch_id(),
        },
        directory: directory.to_message(),
        mounts: mounts.to_message(),
        ignore_rules: rules.expect("the daemon watches with rules").to_message(),
    };
    session.lease = Some(Lease { root, version: session.protocol_version });
    encode(session.protocol_version, started)
}

// <llm-prose>
/// Returns `None` when the daemon is exiting, so the program sees only the connection
/// close, as when the daemon is killed.
// </llm-prose>
pub async fn lease_end(session: &Session) -> Option<Vec<u8>> {
    let Some(Lease { root, version }) = &session.lease else {
        return pending().await;
    };
    encode(*version, root.end_for_program().await?.to_message()).ok()
}

pub async fn query(session: &mut Session, args: &[Value]) -> Result<Vec<u8>, Refusal> {
    let (root, query::Search { query, doubts }) = find_root(session, args).await?;
    let query = Wire::from_message(query)?;
    let doubts = Wire::from_message(doubts)?;
    let result = root.query_for_program(query, doubts, &session.caller);
    let result = session.caller.unless_gone(result).await?;
    let result = known_to_be_watched(session, &root, result).await?;
    let is_large = count_paths(&result.changes) >= MANY_PATHS;
    let encode = || encode(session.protocol_version, result.to_message());
    if is_large { block_in_place(encode) } else { encode() }
}

pub async fn sync(session: &mut Session, args: &[Value]) -> Result<Vec<u8>, Refusal> {
    let (root, sync::Sync { mode, timeout }) = find_root(session, args).await?;
    let mode = root.mode_for_program(Wire::from_message(mode)?);
    let sync = root.library().sync(mode, Wire::from_message(timeout)?);
    let synced = session.caller.unless_gone(sync).await?;
    encode(
        session.protocol_version,
        known_to_be_watched(session, &root, synced).await?.to_message(),
    )
}

pub async fn wait(session: &mut Session, args: &[Value]) -> Result<Vec<u8>, Refusal> {
    let (root, sync::Wait { after, settle, timeout }) = find_root(session, args).await?;
    let wait = Wait {
        after: Wire::from_message(after)?,
        settle: Wire::from_message(settle)?,
        timeout: Wire::from_message(timeout)?,
    };
    let outcome = root.library().wait(wait);
    let outcome = session.daemon_exits.run_until_cancelled(outcome);
    let outcome = session.caller.unless_gone(outcome).await?.ok_or_else(exiting)?;
    encode(
        session.protocol_version,
        known_to_be_watched(session, &root, outcome).await?.to_message(),
    )
}

pub async fn look_again(
    session: &mut Session,
    args: &[Value],
) -> Result<Vec<u8>, Refusal> {
    let (root, LookAgain { paths }) = find_root(session, args).await?;
    let paths = Vec::<RelPath>::from_message(paths)?;
    let look = root.library().look_again(paths);
    let accepted = session.caller.unless_gone(look).await?;
    encode(
        session.protocol_version,
        known_to_be_watched(session, &root, accepted).await?.to_message(),
    )
}

// <llm-prose>
/// The daemon ends the watch of a lost root here for a program that uses
/// `Gander::connect_watchgoose`, so later calls fail with the same reason. It does the
/// same when a Watchman client's command finds the root lost.
// </llm-prose>
async fn known_to_be_watched<T>(
    session: &Session,
    root: &RootInUse,
    result: Result<T, LibraryError>,
) -> Result<T, Refusal> {
    let error = match result {
        Ok(answer) => return Ok(answer),
        Err(error) => error,
    };
    let lost = SyncError::from(error.clone());
    if lost.ends_watch() {
        let reason = match session.host.registry.end_watch(root, &lost).await {
            Ok(_) => root.end_for_program().await,
            Err(DaemonExiting) => None,
        };
        let error = reason.map_or(LibraryError::GanderStopped, |reason| {
            LibraryError::WatchEnded { root: root.path().to_owned(), reason }
        });
        return Err(error.into());
    }
    Err(error.into())
}

async fn find_root<T: DeserializeOwned>(
    session: &Session,
    args: &[Value],
) -> Result<(RootInUse, T), Refusal> {
    let RootRequest { target, question } = request(session, args)?;
    Ok((find_tree(session, target).await?, question))
}

async fn find_tree(session: &Session, tree: WatchedTree) -> Result<RootInUse, Refusal> {
    let WatchedTree { root: path, watch } = tree;
    let path = PathBuf::from_message(path)?;
    let root = session.caller.unless_gone(session.host.registry.find(&path)).await?;
    let root = root.map_err(CommandError::from)?;
    let root = root.filter(|root| root.watch_id() == watch);
    root.ok_or_else(|| {
        not_watched(session, format!("{} isn't watched any more", path.display()))
    })
}

fn not_watched(session: &Session, text: String) -> Refusal {
    if session.daemon_exits.is_cancelled() {
        return exiting();
    }
    Refusal::Request { text, error: RequestError::NotWatched }
}

fn exiting() -> Refusal {
    Refusal::Request {
        text: "the daemon is exiting".to_owned(),
        error: RequestError::Exiting,
    }
}

fn request<T: DeserializeOwned>(session: &Session, args: &[Value]) -> Result<T, Refusal> {
    // <llm-prose>
    // Answers include paths, and JSON can't represent every path.
    // </llm-prose>
    match session.caller.accepted {
        AcceptedStrings::Any => {}
        AcceptedStrings::OnlyUtf8 => {
            return Err(Refusal::Command(CommandError::validation(
                "this command has to be sent as BSER",
            )));
        }
    }
    let request = args.get(1).unwrap_or(&Value::Null);
    let request: Request<T> = bser::from_request(request).map_err(invalid)?;
    Ok(request.request)
}

fn encode<T: Serialize>(version: ProtocolVersion, answer: T) -> Result<Vec<u8>, Refusal> {
    let answer = Answer {
        protocol_version: Some(version),
        answer: Some(answer),
        error: None,
        watchgoose_error: None,
    };
    Ok(bser::encode_typed(&answer).map_err(cannot_encode)?)
}
