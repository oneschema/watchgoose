// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser::{self, DecodeError},
    build::VERSION,
    commands::{Command, Protocol},
    error::CommandError,
    peer::Client,
    session::{Mode, Reply, Session, response},
    utf8::AcceptedStrings,
    value::Value,
};
use serde::Serialize;
use watchy::{mounts::root_directory, wire::Wire};
use watchy_types::{
    error::{OtherBuild, RequestError, UnsupportedVersion},
    hello::{HelloAnswer, InstanceId, RequestOptions},
    version::{ProtocolVersion, SchemaFingerprint},
};

pub async fn hello(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if args.len() > 1 {
        return Err(CommandError::validation("too many arguments for 'watchy-hello'"));
    }
    let start = match &session.host.mode {
        Mode::Daemon { start, .. } => start.clone(),
        Mode::CommandLine => return Err(CommandError::not_a_daemon()),
    };
    let root = root_directory()
        .map_err(|error| CommandError::failed(format!("can't look at /: {error}")))?;
    typed(&HelloAnswer {
        protocol_versions: ProtocolVersion::ALL.to_vec(),
        daemon_version: VERSION.to_owned(),
        instance_id: start.instance_id,
        fingerprint: ProtocolVersion::LATEST.fingerprint(),
        root_directory: root.to_message(),
        program_modified: start.program_modified,
    })
}

// <llm-prose>
/// Call this before checking the rest of the request.
///
/// If a request was written for another instance (possibly another version), the program
/// should learn that the instance is gone. Other users get only the permission error, and
/// a duplicate `instance_id` doesn't identify one instance.
// </llm-prose>
pub fn refuse_if_replaced(request: &Value, session: &Session) -> Option<Reply> {
    let Mode::Daemon { start, .. } = &session.host.mode else { return None };
    match session.peer.client {
        Client::Owner => {}
        Client::OtherUser => return None,
    }
    if session.duplicate_key.as_deref() == Some("instance_id") {
        return None;
    }
    let args = request.as_array()?;
    args.first()?.as_str().filter(|name| name.starts_with("watchy-"))?;
    let InstanceId(ours) = &start.instance_id;
    let asked = args.get(1)?.as_object()?.get("instance_id")?.as_str()?;
    if asked == ours {
        return None;
    }
    let error = "the daemon that this request is for has been replaced".to_owned();
    let refusal = failed(error, &RequestError::OtherInstance);
    Some(refusal.unwrap_or_else(Reply::from))
}

pub async fn answer(command: &Command, session: &mut Session, args: &[Value]) -> Reply {
    let RequestOptions { protocol_version, fingerprint } =
        match request_options(command, args) {
            Ok(options) => options,
            Err(error) => return error.into(),
        };
    let version = protocol_version.unwrap_or(ProtocolVersion::INITIAL);
    let ours = version.fingerprint();
    let (version, result) = match fingerprint {
        _ if !ProtocolVersion::ALL.contains(&version) => {
            (ProtocolVersion::LATEST, unsupported(version))
        }
        Some(requested) if ours.as_ref() != Some(&requested) => {
            (version, other_build(OtherBuild { requested, supported: ours }))
        }
        Some(_) | None => {
            session.protocol_version = version;
            (version, (command.run)(session, args).await)
        }
    };
    let mut reply = result.unwrap_or_else(Reply::from);
    // <llm-prose>
    // The encoder drops any field that has a non-UTF-8 string, and a JSON client wouldn't
    // notice, so we check for non-UTF-8 strings first and answer with an error instead.
    // </llm-prose>
    let is_complete = reply.messages_mut().iter().all(|message| {
        let mut strings = message.values();
        session.caller.accepted == AcceptedStrings::Any || strings.all(Value::is_utf8)
    });
    if !is_complete {
        let error = "the answer has a path that isn't UTF-8, and JSON can't hold it. Use BSER \
                     instead";
        reply = CommandError::failed(error).into();
    }
    for message in reply.messages_mut() {
        message.insert("protocol_version".to_owned(), Value::Int(version.0.into()));
        if let Some(SchemaFingerprint(fingerprint)) = version.fingerprint() {
            message.insert("fingerprint".to_owned(), Value::Text(fingerprint));
        }
    }
    reply
}

fn request_options(
    command: &Command,
    args: &[Value],
) -> Result<RequestOptions, CommandError> {
    let name = command.name;
    let options = 1 + usize::from(command.has_path());
    if args.len() > options + 1 {
        return Err(CommandError::failed(format!("too many arguments for '{name}'")));
    }
    let decode = match command.protocol {
        // <llm-prose>
        // Native requests mix options with other fields in one object, so we ignore extra
        // fields here and let the handler check for unknown ones.
        // </llm-prose>
        Protocol::Native => bser::from_value::<RequestOptions>,
        Protocol::Status | Protocol::Watchman => bser::from_request,
    };
    let options = args.get(options).map(decode).transpose().map_err(|error| {
        CommandError::validation(format!("invalid options for '{name}': {error}"))
    })?;
    Ok(options.unwrap_or_default())
}

fn unsupported(requested: ProtocolVersion) -> Result<Reply, CommandError> {
    let error = format!(
        "this daemon is watchy {VERSION}, which doesn't speak version {requested} of the protocol. \
         Send `watchy-hello` to find out which versions it speaks"
    );
    let unsupported =
        UnsupportedVersion { requested, supported: ProtocolVersion::ALL.to_vec() };
    failed(error, &RequestError::UnsupportedVersion(unsupported))
}

fn other_build(details: OtherBuild) -> Result<Reply, CommandError> {
    let error = format!(
        "this daemon is another development build of watchy {VERSION} than the client, and their \
         messages differ. Restart the daemon, so that it's from the same build"
    );
    failed(error, &RequestError::OtherBuild(details))
}

pub fn typed<T: Serialize>(message: &T) -> Result<Reply, CommandError> {
    let Value::Object(fields) = bser::to_value(message).map_err(cannot_encode)? else {
        return Err(CommandError::failed("the answer isn't an object"));
    };
    let mut answer = response([]);
    answer.extend(fields);
    Ok(answer.into())
}

pub fn failed(error: String, details: &RequestError) -> Result<Reply, CommandError> {
    let details = bser::to_value(details).map_err(cannot_encode)?;
    Ok(response([("error", Value::Text(error)), ("watchy_error", details)]).into())
}

pub fn cannot_encode(error: DecodeError) -> CommandError {
    CommandError::failed(format!("the answer can't be encoded: {error}"))
}
