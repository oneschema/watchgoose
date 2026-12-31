// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, parse_freshness, run};
use crate::{
    error::CommandError,
    names::StateName,
    query::Freshness,
    registry::IfNotWatched,
    session::{Reply, Session, StateArgs, response},
    value::{Value, add_warning},
};
use std::time::Duration;

pub(super) const COMMANDS: &[Command] = &[
    Command::owner("state-enter", PathArgument::Required, run!(state_enter)),
    Command::owner("state-leave", PathArgument::Required, run!(state_leave)),
];

const DEFAULT_STATE_SYNC_TIMEOUT: Duration = Duration::from_secs(60);

async fn state_enter(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let root = session.root_in_time(args, IfNotWatched::Fail, args.get(2)).await?;
    let state = parse_state_args(args)?;
    let answer = response([
        ("root", Value::path(root.path())),
        ("state-enter", Value::text(state.name.to_string())),
    ]);
    session.enter_state(root, state).await?;
    Ok(answer.into())
}

async fn state_leave(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let state = parse_state_args(args)?;
    // <llm-prose>
    // The asserted state must end even if the root's file system doesn't respond.
    // </llm-prose>
    let root = match session.root_of_state(args, &state.name).await {
        Some(root) => root,
        None => session.root_in_time(args, IfNotWatched::Fail, args.get(2)).await?,
    };
    let mut answer = response([
        ("root", Value::path(root.path())),
        ("state-leave", Value::text(state.name.to_string())),
    ]);
    if let Some(error) = session.leave_state(root, state).await? {
        let warning = format!(
            "The state has ended, but the synchronization failed: {error}. Subscriptions that \
             drop changes during the state can still report some of them"
        );
        add_warning(&mut answer, Some(warning));
    }
    Ok(answer.into())
}

fn parse_state_args(args: &[Value]) -> Result<StateArgs, CommandError> {
    if args.len() != 3 {
        return Err(CommandError::failed(format!(
            "invalid number of arguments, expected 3, got {}",
            args.len()
        )));
    }
    if let Some(name) = args[2].as_str() {
        return Ok(StateArgs {
            name: parse_state_name(name)?,
            metadata: None,
            sync_timeout: DEFAULT_STATE_SYNC_TIMEOUT,
        });
    }
    let options = args[2].as_object();
    let name = options.and_then(|o| o.get("name")).and_then(Value::as_str);
    let name = name.ok_or_else(|| CommandError::failed("the state must have a name"))?;
    let name = parse_state_name(name)?;
    let sync_timeout = match options.and_then(|o| o.get("sync_timeout")) {
        None => DEFAULT_STATE_SYNC_TIMEOUT,
        Some(value) => match parse_freshness(value) {
            Some(Freshness::Within(timeout)) => timeout,
            // <llm-prose>
            // Like Watchman, we still sync when `sync_timeout` is 0. Otherwise, a
            // subscription that drops changes could drop a write made right before
            // `state-enter`, or send one made right before `state-leave`.
            // </llm-prose>
            Some(Freshness::AllowStale) => DEFAULT_STATE_SYNC_TIMEOUT,
            None => return Err(CommandError::failed("sync_timeout must be >= 0")),
        },
    };
    let metadata = options.and_then(|o| o.get("metadata")).cloned();
    Ok(StateArgs { name, metadata, sync_timeout })
}

pub(super) fn parse_state_name(name: &str) -> Result<StateName, CommandError> {
    StateName::new(name).map_err(CommandError::failed)
}
