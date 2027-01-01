// SPDX-License-Identifier: MPL-2.0

use super::stream::{self, Opened, Stream};
use crate::{
    connect_error::ConnectError,
    error::{Error, describe},
    mounts::root_directory,
    runtime::on_pool,
    wire::{BadMessage, Wire, error_from_message},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    error::Error as StdError,
    fmt, io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use watchgoose_core::stat::FileId;
use watchgoose_types::{
    bser::{MAGIC_V2, MAX_REQUEST_LEN, MessageLen, V2_PREFIX_LEN, decode_len},
    error::RequestError,
    hello::{HelloAnswer, Incompatible, InstanceId, OtherProgram},
    request::{Answer, Request},
    version::ProtocolVersion,
};

const PROGRAM_VERSION: &str = env!("CARGO_PKG_VERSION");
const LONG_ANSWER: usize = 256 * 1024;
const MIN_READ: usize = 64 * 1024;
// <llm-prose>
/// After the prefix, the body length takes at least two bytes.
// </llm-prose>
const SHORTEST_HEADER: usize = V2_PREFIX_LEN + 2;
const NOT_RUNNING: [io::ErrorKind; 2] =
    [io::ErrorKind::NotFound, io::ErrorKind::ConnectionRefused];
const GONE: [io::ErrorKind; 6] = [
    io::ErrorKind::NotFound,
    io::ErrorKind::ConnectionRefused,
    io::ErrorKind::ConnectionReset,
    io::ErrorKind::NotConnected,
    io::ErrorKind::BrokenPipe,
    io::ErrorKind::UnexpectedEof,
];

const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
// <llm-prose>
// Every Unix system we support uses 24 for `EMFILE`.
// </llm-prose>
const EMFILE: i32 = 24;

#[derive(Debug)]
pub(super) struct Daemon {
    socket: PathBuf,
    instance_id: InstanceId,
    pub(super) protocol_version: ProtocolVersion,
}

impl Daemon {
    pub(super) async fn connect(socket: PathBuf) -> Result<Self, ConnectError> {
        let failed = |error: io::Error| {
            let socket = socket.clone();
            if NOT_RUNNING.contains(&error.kind()) {
                ConnectError::NotRunning { socket }
            } else {
                ConnectError::Failed { socket, reason: error.to_string() }
            }
        };
        let mut stream = match stream::connect(&socket).await.map_err(failed)? {
            Opened::Ours(stream) => stream,
            Opened::NotOurs { reason } => {
                return Err(ConnectError::NotOurs { socket, reason });
            }
        };
        let answer =
            exchange(&mut stream, &["watchgoose-hello"]).await.map_err(failed)?;
        let incompatible =
            |reason| ConnectError::Incompatible { socket: socket.clone(), reason };
        let unreadable = |error| failed(io::Error::other(error));
        if let Some(error) = decode::<Refusal>(&answer).map_err(unreadable)?.error {
            return Err(match OtherProgram::from_hello_error(&error) {
                Some(other) => incompatible(other.to_string()),
                None => failed(io::Error::other(error)),
            });
        }
        let hello: HelloAnswer = decode(&answer).map_err(unreadable)?;
        let protocol_version = Incompatible::pick_version(PROGRAM_VERSION, &hello);
        let protocol_version =
            protocol_version.map_err(|error| incompatible(error.to_string()))?;
        let theirs = Option::<FileId>::from_message(hello.root_directory);
        let theirs = theirs.map_err(unreadable)?;
        let ours = root_directory().map_err(failed)?;
        if theirs != ours {
            return Err(ConnectError::OtherFileSystem { socket });
        }
        Ok(Self { socket, instance_id: hello.instance_id, protocol_version })
    }

    pub(super) async fn ask<Q, M, T>(
        &self,
        command: &str,
        request: Q,
        convert: fn(M) -> Result<T, BadMessage>,
    ) -> Result<(T, Stream), Failure>
    where
        Q: Serialize,
        M: DeserializeOwned + 'static,
        T: Send + 'static,
    {
        let request = Request {
            protocol_version: self.protocol_version,
            instance_id: self.instance_id.clone(),
            request,
        };
        let failed = |error: io::Error| self.failure(&error);
        let mut stream = match stream::connect(&self.socket).await.map_err(failed)? {
            Opened::Ours(stream) => stream,
            Opened::NotOurs { reason } => return Err(self.gone(reason)),
        };
        let answer = exchange(&mut stream, &(command, request)).await.map_err(failed)?;
        let is_long = answer.len() >= LONG_ANSWER;
        let version = self.protocol_version;
        let read = move || {
            let decoded = decode_answer(&answer, version)?;
            // <llm-prose>
            // Answers can list many files, so we release the raw buffer before
            // converting.
            // </llm-prose>
            drop(answer);
            convert(decoded).map_err(Failure::bad_answer)
        };
        let answer = if is_long {
            on_pool(read).await.map_err(|_| Failure::RuntimeGone)?
        } else {
            read()
        };
        match answer {
            Ok(answer) => Ok((answer, stream)),
            // <llm-prose>
            // Our original daemon wouldn't reject its own instance ID, version, or build,
            // so another daemon must have replaced it.
            // </llm-prose>
            Err(Failure::Refused(
                RequestError::OtherInstance
                | RequestError::UnsupportedVersion(_)
                | RequestError::OtherBuild(_),
            )) => Err(self.gone("another daemon has taken its place")),
            Err(Failure::Refused(RequestError::Exiting)) => {
                Err(self.gone("it is exiting"))
            }
            Err(error) => Err(error),
        }
    }

    fn gone<R: Into<String>>(&self, reason: R) -> Failure {
        Failure::Gone { socket: self.socket.clone(), reason: reason.into() }
    }

    pub(super) fn failure(&self, error: &io::Error) -> Failure {
        if cfg!(unix) && error.raw_os_error() == Some(EMFILE) {
            let reason = "this program has too many open files to connect to it, and each \
                          waiting subscription and each tree that it watches needs one; \
                          raise the program's limit on open files";
            return Failure::Other { reason: reason.to_owned() };
        }
        let reason = error.to_string();
        let is_closed_pipe =
            cfg!(windows) && error.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED);
        if is_closed_pipe || GONE.contains(&error.kind()) {
            self.gone(reason)
        } else {
            Failure::Other { reason }
        }
    }
}

// <llm-prose>
// `Gone` means this daemon can't handle future requests either, so the program must
// reconnect. `Other` affects only a single request.
// </llm-prose>
#[derive(Debug)]
pub(super) enum Failure {
    Gone { socket: PathBuf, reason: String },
    Refused(RequestError),
    RuntimeGone,
    Other { reason: String },
}

impl Failure {
    pub(super) fn bad_answer<E: fmt::Display>(error: E) -> Self {
        Self::Other { reason: format!("the response can't be read: {error}") }
    }

    pub(super) fn about(self, root: &Path, timeout: Option<Duration>) -> Error {
        match self {
            Self::Gone { socket, reason } => Error::DaemonGone { socket, reason },
            Self::Refused(error) => error_from_message(error, root, timeout)
                .unwrap_or_else(|error| Self::bad_answer(error).about(root, timeout)),
            Self::RuntimeGone => Error::GanderStopped,
            Self::Other { reason } => Error::DaemonFailed { reason },
        }
    }
}

#[derive(Debug, Deserialize)]
struct Refusal {
    error: Option<String>,
}

async fn exchange<T: Serialize>(stream: &mut Stream, request: &T) -> io::Result<Vec<u8>> {
    let request = serde_bser::ser::serialize(Vec::new(), request);
    let request = request.map_err(io::Error::other)?;
    if request.len() > MAX_REQUEST_LEN {
        return Err(io::Error::other(format!(
            "the request is longer than {MAX_REQUEST_LEN} bytes"
        )));
    }
    stream.write_all(&request).await?;
    drop(request);
    read_answer(stream).await
}

pub(super) async fn read_answer(stream: &mut Stream) -> io::Result<Vec<u8>> {
    let mut answer = Vec::new();
    loop {
        // <llm-prose>
        // The watch's end message can follow a `watchgoose-watch` answer immediately, so
        // we must not read past this answer.
        // </llm-prose>
        let missing = match message_len(&answer)? {
            Some(len) if answer.len() == len => return Ok(answer),
            Some(len) => len - answer.len(),
            None => SHORTEST_HEADER.saturating_sub(answer.len()).max(1),
        };
        // <llm-prose>
        // The header length could be wrong, so we don't reserve the full amount upfront.
        // </llm-prose>
        let step = missing.min(answer.len().max(MIN_READ));
        answer.reserve_exact(step);
        let mut piece = (&mut *stream).take(step as u64);
        if piece.read_buf(&mut answer).await? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the daemon has closed the connection without a complete response",
            ));
        }
    }
}

fn message_len(message: &[u8]) -> io::Result<Option<usize>> {
    let Some(rest) = message.get(V2_PREFIX_LEN..) else { return Ok(None) };
    if !message.starts_with(&MAGIC_V2) {
        return Err(invalid_data("the response isn't version 2 of BSER"));
    }
    let len = decode_len(rest).map_err(invalid_data)?;
    Ok(len.map(|MessageLen { prefix, body }| V2_PREFIX_LEN + prefix + body))
}

fn invalid_data<E: Into<Box<dyn StdError + Send + Sync>>>(error: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

pub(super) fn decode_answer<T: DeserializeOwned>(
    message: &[u8],
    version: ProtocolVersion,
) -> Result<T, Failure> {
    let Answer { protocol_version, answer, error, watchgoose_error } =
        match decode(message) {
            Ok(answer) => answer,
            // <llm-prose>
            // If `watchgoose_error` is a reason this version doesn't recognize, `Answer`
            // fails to decode, but we can still return the daemon's `error` text.
            // </llm-prose>
            Err(unreadable) => {
                return Err(match decode(message) {
                    Ok(Refusal { error: Some(reason) }) => Failure::Other { reason },
                    Ok(Refusal { error: None }) | Err(_) => {
                        Failure::bad_answer(unreadable)
                    }
                });
            }
        };
    let is_in_version = protocol_version == Some(version);
    match (answer, error, watchgoose_error) {
        (Some(answer), None, None) if is_in_version => Ok(answer),
        (Some(_), None, None) => {
            Err(Failure::bad_answer("it's in another version of the protocol"))
        }
        // <llm-prose>
        // A replacement daemon refuses a request before checking the version, so we
        // accept errors with any version.
        // </llm-prose>
        (None, Some(_), Some(error)) => Err(Failure::Refused(error)),
        (None, Some(reason), None) => Err(Failure::Other { reason }),
        (Some(_), Some(_), Some(_) | None)
        | (Some(_), None, Some(_))
        | (None, None, Some(_) | None) => {
            Err(Failure::bad_answer("it isn't either a response or an error"))
        }
    }
}

fn decode<T: DeserializeOwned>(message: &[u8]) -> Result<T, BadMessage> {
    serde_bser::from_slice(message).map_err(|error| BadMessage(describe(&error)))
}

#[cfg(all(test, any(target_os = "macos", target_os = "illumos")))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    #[tokio::test]
    async fn a_connection_without_its_daemon_means_that_the_daemon_is_gone() {
        let dir = tempdir().expect("directory created");
        let socket = dir.path().join("socket");
        let listener = UnixListener::bind(&socket).expect("socket bound");
        let stream = Stream::connect(&socket).await.expect("daemon listens");
        drop(listener);
        let error = stream.peer_cred().expect_err("the daemon is gone");
        let daemon = Daemon {
            socket,
            instance_id: InstanceId("gone".to_owned()),
            protocol_version: ProtocolVersion::LATEST,
        };
        let failure = daemon.failure(&error);
        let Failure::Gone { .. } = &failure else { panic!("{failure:?}") };
    }
}
