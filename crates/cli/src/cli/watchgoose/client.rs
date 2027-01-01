// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser,
    build::{VERSION as PROGRAM_VERSION, program_modified},
    conversation::{Conversation, ConversationError},
    display::{
        build::build,
        command_line::{Arg, Shell},
    },
    pdu::{Encoding, ReadError},
    system::ToolStream,
    terminal,
    utf8::AcceptedStrings,
    value::{Object, Value},
};
use serde::de::DeserializeOwned;
use std::{fmt::Display, path::Path};
use watchgoose_types::{
    hello::{HelloAnswer, Incompatible, OtherProgram, Remedy, RequestOptions},
    version::ProtocolVersion,
};

pub struct DaemonClient<'a> {
    conversation: Conversation<'a>,
    encoding: Encoding,
    socket: &'a Path,
    shell: Shell<'a>,
    hello: Option<Hello>,
}

impl<'a> DaemonClient<'a> {
    pub fn new(
        stream: &'a ToolStream,
        encoding: Encoding,
        socket: &'a Path,
        shell: Shell<'a>,
    ) -> Self {
        let conversation = Conversation::new(stream);
        Self { conversation, encoding, socket, shell, hello: None }
    }

    pub fn ask_versioned(&mut self, mut request: Vec<Value>) -> Result<Object, String> {
        let version = match &self.hello {
            Some(hello) => hello.version,
            None => self.negotiate()?,
        };
        let options = RequestOptions::from(version);
        request.push(bser::to_value(&options).map_err(|error| error.to_string())?);
        let answer = self.ask(request)?;
        let answered = answer.get("protocol_version").and_then(Value::as_unsigned);
        if answered != Some(version.0.into()) {
            return Err(self.unreadable(&"it's in another version of the protocol"));
        }
        Ok(answer)
    }

    fn negotiate(&mut self) -> Result<ProtocolVersion, String> {
        let hello = self.exchange(vec![Value::text("watchgoose-hello")])?;
        if let Some(error) = hello.get("error").and_then(Value::as_str) {
            return Err(match OtherProgram::from_hello_error(error) {
                Some(other) => {
                    format!("can't use the daemon on {}: {other}", self.socket.display())
                }
                None => without_type(error).to_owned(),
            });
        }
        let hello: HelloAnswer = self.decode(hello)?;
        let version =
            Incompatible::pick_version(PROGRAM_VERSION, &hello).map_err(|error| {
                let clock = terminal::clock();
                let daemon = build(&hello.daemon_version, hello.program_modified, &clock);
                let program = build(PROGRAM_VERSION, program_modified(), &clock);
                format!(
                    "{}\nThe daemon is {daemon}\nThis program is {program}",
                    self.with_remedy(&error)
                )
            })?;
        self.hello = Some(Hello { version, daemon_version: hello.daemon_version });
        Ok(version)
    }

    pub fn decode<T: DeserializeOwned>(&self, answer: Object) -> Result<T, String> {
        bser::from_value(&Value::Object(answer)).map_err(|error| self.unreadable(&error))
    }

    fn unreadable<E: Display>(&self, error: &E) -> String {
        let incompatible = Incompatible::UnreadableAnswer {
            program_version: PROGRAM_VERSION.to_owned(),
            daemon_version: self.hello.as_ref().map(|hello| hello.daemon_version.clone()),
        };
        format!("{}\nThe error is: {error}", self.with_remedy(&incompatible))
    }

    fn with_remedy(&self, incompatible: &Incompatible) -> String {
        // <llm-prose>
        // We don't know which build is newer, and only `doctor` checks what might block a
        // restart.
        // </llm-prose>
        if let Incompatible::OtherBuild { .. } = incompatible {
            let doctor = self.shell.watchgoose(&[Arg::Is("doctor")]);
            return format!(
                "{incompatible}. Before you restart the daemon, run `{doctor}`"
            );
        }
        match incompatible.remedy() {
            Remedy::RestartDaemon => {
                let [stop, start] = self.shell.restart();
                format!(
                    "{incompatible}: run `{stop}`, and then `{start}`. If a service manager runs \
                     your daemon, restart it there instead"
                )
            }
            Remedy::UpdateProgram => incompatible.to_string(),
        }
    }

    pub fn ask(&mut self, request: Vec<Value>) -> Result<Object, String> {
        let answer = self.exchange(request)?;
        match answer.get("error").and_then(Value::as_str) {
            Some(error) => Err(without_type(error).to_owned()),
            None => Ok(answer),
        }
    }

    fn exchange(&mut self, request: Vec<Value>) -> Result<Object, String> {
        let request = Value::Array(request);
        if self.encoding.accepted_strings() == AcceptedStrings::OnlyUtf8
            && !request.is_utf8()
        {
            return Err(
                "the path isn't UTF-8, so `--json` can't be used with it".to_owned()
            );
        }
        let answer = self.conversation.exchange(&request, self.encoding);
        let answer = answer.map_err(|error| match &error {
            ConversationError::Receive(ReadError::Json(_) | ReadError::Bser(_)) => {
                self.unreadable(&error)
            }
            ConversationError::Receive(
                ReadError::Io(_) | ReadError::Truncated | ReadError::TooLong { .. },
            )
            | ConversationError::Send(_)
            | ConversationError::Closed => error.to_string(),
        })?;
        let object = answer.as_object().cloned();
        object.ok_or_else(|| self.unreadable(&"the response isn't an object"))
    }
}

#[derive(Clone, Debug)]
struct Hello {
    version: ProtocolVersion,
    daemon_version: String,
}

// <llm-prose>
/// Strips the `watchman::` error type and `failed to resolve root: ` prefix. Watchman's
/// clients match on both, and the phrase can occur twice, but neither tells people
/// anything.
// </llm-prose>
fn without_type(error: &str) -> &str {
    let typed = error.strip_prefix("watchman::").and_then(|error| error.split_once(": "));
    let message = typed.map_or(error, |(_, message)| message);
    message.rsplit_once("failed to resolve root: ").map_or(message, |(_, reason)| reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_shown_without_what_is_only_for_clients() {
        let resolve = "watchman::RootResolveError: failed to resolve root: ";
        let nested =
            format!("{resolve}unable to resolve root /a: failed to resolve root: why");
        assert_eq!(without_type(&nested), "why");
        assert_eq!(without_type(&format!("{resolve}/a is a file")), "/a is a file");
        let query = "watchman::QueryParseError: failed to parse query: why";
        assert_eq!(without_type(query), "failed to parse query: why");
        assert_eq!(without_type("why"), "why");
    }
}
