// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, parse_freshness, run, sync_failed};
use crate::{
    error::CommandError,
    query::Freshness,
    registry::IfNotWatched,
    root::ClockOutput,
    session::{Reply, Session, response},
    value::{Value, add_warning},
};

pub(super) const COMMANDS: &[Command] =
    &[Command::anyone("clock", PathArgument::Required, run!(clock))];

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
