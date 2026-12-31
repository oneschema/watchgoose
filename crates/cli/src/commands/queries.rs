// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, parse_freshness, run, sync_failed};
use crate::{
    caller::Caller,
    clock::{ClockSpec, InvalidClock},
    error::CommandError,
    query::{Freshness, Query, legacy_args::check_legacy_args},
    registry::IfNotWatched,
    root::{ClockOutput, Root},
    session::{Mode, Reply, Session, response},
    value::{Object, Value, add_warning},
};
use std::sync::Arc;

pub(super) const COMMANDS: &[Command] = &[
    Command::anyone("clock", PathArgument::Required, run!(clock)),
    Command::anyone("query", PathArgument::Required, run!(query)).or_command_line(),
    Command::anyone("since", PathArgument::Required, run!(since)),
    Command::anyone("find", PathArgument::Required, run!(find)),
];

async fn clock(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if !(2..=3).contains(&args.len()) {
        return Err(CommandError::failed("wrong number of arguments to 'clock'"));
    }
    let mut freshness = Freshness::AllowStale;
    if let Some(options) = args.get(2) {
        let options = options.as_object().ok_or_else(|| {
            CommandError::failed(
                "the third argument to 'clock' must be an optional object",
            )
        })?;
        if let Some(value) = options.get("sync_timeout") {
            freshness = parse_freshness(value).ok_or_else(|| {
                CommandError::failed(
                    "the sync_timeout option passed to 'clock' must be an integer",
                )
            })?;
        }
    }
    let root = session.root_in_time(args, IfNotWatched::Fail, args.get(2)).await?;
    let ClockOutput { clock, warning } =
        root.synced_clock(freshness, session.caller.asked).await.map_err(sync_failed)?;
    let mut answer = response([("clock", Value::text(clock.to_string()))]);
    add_warning(&mut answer, warning);
    Ok(answer.into())
}

async fn query(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if args.len() != 3 {
        return Err(CommandError::failed(
            "wrong number of arguments for 'query', expected 3",
        ));
    }
    let if_not_watched = match session.host.mode {
        Mode::Daemon { .. } => IfNotWatched::Fail,
        Mode::CommandLine => IfNotWatched::Watch,
    };
    let root = session.root_in_time(args, if_not_watched, args.get(2)).await?;
    let query = Query::parse(query_object(&args[2])?, root.case())?;
    query_response(&root, query, &session.caller).await
}

pub(super) fn query_object(value: &Value) -> Result<&Object, CommandError> {
    value
        .as_object()
        .ok_or_else(|| CommandError::query_parse("the query must be an object"))
}

async fn since(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if args.len() < 3 {
        return Err(CommandError::failed("not enough arguments for 'since'"));
    }
    let root = session.root_in_time(args, IfNotWatched::Fail, None).await?;
    let since = args[2].as_string().ok_or(InvalidClock::Malformed);
    let since = since.and_then(|_| ClockSpec::parse(&args[2]));
    let since = since.map_err(|error| match error {
        InvalidClock::Malformed => {
            CommandError::failed("expected argument 2 to be a valid clockspec")
        }
        error @ (InvalidClock::Name(_)
        | InvalidClock::Revision(_)
        | InvalidClock::SavedState) => CommandError::failed(error.to_string()),
    })?;
    check_legacy_args(args, 3)?;
    let mut query = Query::from_patterns(&args[3..], root.case())?;
    query.since = Some(since);
    query_response(&root, query, &session.caller).await
}

async fn query_response(
    root: &Arc<Root>,
    query: Query,
    caller: &Caller,
) -> Result<Reply, CommandError> {
    let output = root.query(&Arc::new(query), caller).await?;
    let mut answer = response([
        ("is_fresh_instance", Value::Bool(output.is_fresh_instance)),
        ("clock", output.clock_value()),
        ("files", output.files.into()),
        ("debug", Value::object([("cookie_files", Value::Array(Vec::new()))])),
    ]);
    add_warning(&mut answer, output.warning);
    Ok(answer.into())
}

async fn find(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if args.len() < 2 {
        return Err(CommandError::failed("not enough arguments for 'find'"));
    }
    let root = session.root_in_time(args, IfNotWatched::Fail, None).await?;
    check_legacy_args(args, 2)?;
    let query = Query::from_patterns(&args[2..], root.case())?;
    let output = root.query(&Arc::new(query), &session.caller).await?;
    let mut answer = response([
        ("clock", Value::text(output.clock.to_string())),
        ("files", output.files.into()),
    ]);
    add_warning(&mut answer, output.warning);
    Ok(answer.into())
}
