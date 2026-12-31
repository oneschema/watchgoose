// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, check_count, run};
use crate::{
    error::CommandError,
    logging::Threshold,
    session::{Mode, Reply, Session, response},
    value::Value,
};
use tracing::{debug, error};

pub(super) const COMMANDS: &[Command] = &[
    Command::anyone("get-log", PathArgument::None, run!(get_log)),
    Command::anyone("log", PathArgument::None, run!(log)),
    Command::owner("log-level", PathArgument::None, run!(log_level)),
    Command::owner("global-log-level", PathArgument::None, run!(global_log_level)),
];

async fn get_log(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    check_count(args, 1)?;
    Ok(response([("log", Value::path(session.host.log.as_path()))]).into())
}

async fn log(_: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    check_count(args, 3)?;
    let threshold = parse_level(&args[1], "log")?;
    let text = args[2]
        .as_string()
        .ok_or_else(|| CommandError::failed("the text to log must be a string"))?;
    let text = String::from_utf8_lossy(text);
    match threshold {
        Threshold::Everything => debug!("{text}"),
        Threshold::Errors | Threshold::Off => error!("{text}"),
    }
    Ok(response([("logged", Value::Bool(true))]).into())
}

async fn log_level(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    session.set_log_threshold(parse_level(&args[1], "log-level")?).await;
    Ok(response([("log_level", args[1].clone())]).into())
}

async fn global_log_level(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let threshold = parse_level(&args[1], "global-log-level")?;
    match &session.host.mode {
        Mode::Daemon { log, .. } => log.set_stderr_threshold(threshold).await,
        Mode::CommandLine => {}
    }
    Ok(response([("log_level", args[1].clone())]).into())
}

fn parse_level(value: &Value, command: &str) -> Result<Threshold, CommandError> {
    value
        .as_str()
        .and_then(Threshold::from_label)
        .ok_or_else(|| CommandError::failed(format!("invalid log level for '{command}'")))
}
