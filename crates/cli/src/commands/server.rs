// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, run};
use crate::{
    build::VERSION,
    error::CommandError,
    expr::TERMS,
    fields::ALL_FIELDS,
    session::{Mode, Reply, Session, response},
    system::{ADDRESS_FIELD, WATCHER, vantage_fields},
    value::{Value, add_warning},
};
use tracing::info;
use watchy_types::units::ProcessId;

pub(super) const COMMANDS: &[Command] = &[
    Command::anyone("version", PathArgument::None, run!(version)).or_command_line(),
    Command::anyone("list-capabilities", PathArgument::None, run!(list_capabilities))
        .or_command_line(),
    Command::anyone("get-sockname", PathArgument::None, run!(get_sockname))
        .or_command_line(),
    Command::owner("get-pid", PathArgument::None, run!(get_pid)),
    Command::owner("shutdown-server", PathArgument::None, run!(shutdown_server)),
];

const OTHER_CAPABILITIES: &[&str] = &[
    "bser-v2",
    "clock-sync-timeout",
    "dedup_results",
    "glob_generator",
    "relative_root",
    "scm-git",
    "scm-jj",
    "scm-since",
    "suffix-set",
    "watchy_directory_changes",
    "wildmatch",
    "wildmatch-multislash",
];
pub const CONFIG_FIELD: &str = "watchy_config";
pub const ONLY_IF_SAVED: &str = "only_if_saved";

async fn version(_: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    let build = Value::Text(format!("watchy {VERSION}"));
    let mut answer = response([("buildinfo", build)]);
    let Some(options) = args.get(1) else { return Ok(answer.into()) };
    let options = options.as_object().ok_or_else(|| {
        CommandError::failed("the argument to 'version' must be an object")
    })?;
    let names = |key: &str| {
        let Some(names) = options.get(key) else { return Ok(Vec::new()) };
        names.as_str_list().ok_or_else(|| {
            CommandError::failed(format!("'{key}' must be an array of strings"))
        })
    };
    let optional = names("optional")?;
    let required = names("required")?;
    if optional.is_empty() && required.is_empty() {
        return Ok(answer.into());
    }
    let supported = capabilities();
    let is_supported = |name: &str| supported.iter().any(|known| known == name);
    let checked = optional
        .iter()
        .chain(&required)
        .map(|name| ((*name).to_owned(), Value::Bool(is_supported(name))))
        .collect();
    answer.insert("capabilities".to_owned(), Value::Object(checked));
    let mut missing = required;
    missing.retain(|name| !is_supported(name));
    missing.sort_unstable();
    missing.dedup();
    // <llm-prose>
    // Watchman reports missing capabilities in an `error` field rather than returning
    // `Err`, keeping the version and `capabilities` in the answer.
    // </llm-prose>
    if !missing.is_empty() {
        let message = format!(
            "client required capabilities [{}] not supported by this server",
            missing.join(", ")
        );
        answer.insert("error".to_owned(), Value::Text(message));
    }
    Ok(answer.into())
}

async fn list_capabilities(_: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    let names = capabilities().into_iter().map(Value::Text).collect();
    Ok(response([("capabilities", Value::Array(names))]).into())
}

fn capabilities() -> Vec<String> {
    let commands = Command::all().map(|command| format!("cmd-{}", command.name));
    let fields = ALL_FIELDS.iter().map(|(name, _)| format!("field-{name}"));
    let terms = TERMS.iter().map(|name| format!("term-{name}"));
    let others = OTHER_CAPABILITIES.iter().map(|name| (*name).to_owned());
    commands
        .chain(fields)
        .chain(terms)
        .chain(others)
        .chain([format!("watcher-{WATCHER}")])
        .collect()
}

async fn get_sockname(session: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    let socket = Value::path(&session.host.environment.socket);
    let mut answer = response([("sockname", socket.clone()), (ADDRESS_FIELD, socket)]);
    answer.extend(vantage_fields());
    let config = session.host.environment.config.path.as_deref();
    answer.insert(CONFIG_FIELD.to_owned(), config.map_or(Value::Null, Value::path));
    Ok(answer.into())
}

async fn get_pid(_: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    Ok(response([("pid", Value::Int(ProcessId::current().0.into()))]).into())
}

async fn shutdown_server(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let only_if_saved = parse_only_if_saved(args)?;
    let registry = &session.host.registry;
    match &session.host.mode {
        Mode::Daemon { stop, .. } => {
            if only_if_saved {
                registry.stop_once_saved(stop.clone()).await?;
            }
            info!("shutdown-server was requested, exiting!");
            // <llm-prose>
            // This waits until the daemon has removed its socket, so once the client gets
            // our answer, its next command can't reach this daemon.
            // </llm-prose>
            stop.send_and_wait().await;
        }
        Mode::CommandLine => {}
    }
    let mut answer = response([("shutdown-server", Value::Bool(true))]);
    add_warning(&mut answer, registry.save_before_exit().await);
    Ok(answer.into())
}

// <llm-prose>
/// Rejects unrecognized options so a client that misspells `only_if_saved` won't stop a
/// daemon that can't save its watches.
// </llm-prose>
pub fn parse_only_if_saved(args: &[Value]) -> Result<bool, CommandError> {
    let problem = match args {
        [_] => return Ok(false),
        [_, Value::Object(options)] => {
            let unknown = options.keys().find(|name| *name != ONLY_IF_SAVED);
            match (unknown, options.get(ONLY_IF_SAVED)) {
                (Some(name), _) => format!("unknown option '{name}'"),
                (None, Some(Value::Bool(only_if_saved))) => return Ok(*only_if_saved),
                (None, Some(_)) => format!("'{ONLY_IF_SAVED}' must be true or false"),
                (None, None) => "the object has no option".to_owned(),
            }
        }
        [_, _] => "the options must be an object".to_owned(),
        [] | [_, _, _, ..] => "too many arguments".to_owned(),
    };
    Err(CommandError::validation(format!(
        "invalid options for 'shutdown-server': {problem}. Send {{\"{ONLY_IF_SAVED}\": true}}, \
         {{\"{ONLY_IF_SAVED}\": false}} or no options"
    )))
}
