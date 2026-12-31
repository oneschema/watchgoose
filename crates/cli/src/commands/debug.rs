// SPDX-License-Identifier: MPL-2.0

use super::{Command, PathArgument, check_count, run};
use crate::{
    error::CommandError,
    heap,
    peer::Client,
    registry::{IfNotWatched, ListedRoot},
    session::{Mode, Reply, Session, response},
    system::bytes_of,
    utf8::LeftOut,
    value::{Object, Value, add_warning, count},
};
use std::{path::Path, time::Duration};
use watchy_types::{daemon_status::ProcessMemory, units::ByteSize};

pub(super) const COMMANDS: &[Command] = &[
    Command::owner("debug-recrawl", PathArgument::Required, run!(debug_recrawl)),
    Command::owner("debug-ageout", PathArgument::Required, run!(debug_ageout)),
    Command::owner(
        "debug-show-cursors",
        PathArgument::Required,
        run!(debug_show_cursors),
    ),
    Command::owner("debug-contenthash", PathArgument::Required, run!(debug_contenthash)),
    Command::owner("debug-drop-privs", PathArgument::None, run!(debug_drop_privs)),
    Command::anyone("debug-status", PathArgument::None, run!(debug_status)),
    Command::owner(
        "debug-root-status",
        PathArgument::RequiredAsGiven,
        run!(debug_root_status),
    ),
    Command::owner(
        "debug-watcher-info",
        PathArgument::RequiredAsGiven,
        run!(debug_watcher_info),
    ),
];

async fn debug_recrawl(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let root = session.root(args, IfNotWatched::Fail).await?;
    root.recrawl().await?;
    Ok(response([("recrawl", Value::Bool(true))]).into())
}

async fn debug_ageout(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 3)?;
    let root = session.root(args, IfNotWatched::Fail).await?;
    let min_age = args[2].as_unsigned();
    let min_age = min_age.ok_or_else(|| {
        CommandError::failed("the age must be a number of seconds that isn't negative")
    })?;
    root.forget_deleted(Duration::from_secs(min_age))
        .await
        .map_err(CommandError::failed)?;
    Ok(response([("ageout", Value::Bool(true))]).into())
}

async fn debug_show_cursors(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let root = session.root(args, IfNotWatched::Fail).await?;
    let cursors = root.cursors().await;
    let cursors: Object = cursors
        .into_iter()
        .map(|(name, tick)| (name.to_string(), Value::Int(tick.0.cast_signed())))
        .collect();
    Ok(response([("cursors", Value::Object(cursors))]).into())
}

async fn debug_contenthash(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let stats = session.root(args, IfNotWatched::Fail).await?.hash_stats();
    Ok(response([
        ("cacheHit", count(stats.hits)),
        ("cacheMiss", count(stats.misses)),
        ("cacheEvict", count(stats.evictions)),
        ("cacheStore", count(stats.stores)),
        // <llm-prose>
        // Watchman counts every lookup in `cacheLoad`, whereas we report `cacheStore` and
        // exclude hits.
        // </llm-prose>
        ("cacheLoad", count(stats.stores)),
        ("size", count(stats.size)),
    ])
    .into())
}

async fn debug_drop_privs(
    session: &mut Session,
    _: &[Value],
) -> Result<Reply, CommandError> {
    session.peer.client = Client::OtherUser;
    Ok(response([("owner", Value::Bool(false))]).into())
}

async fn debug_status(session: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    let mut roots = Vec::new();
    let mut left_out = LeftOut::default();
    for listed in session.host.registry.list().await? {
        if session.caller.accepted.include(&bytes_of(listed.path.as_os_str())) {
            roots.extend(root_status(&listed).await);
        } else {
            left_out.roots += 1;
        }
    }
    let clients = match &session.host.mode {
        Mode::Daemon { clients, .. } => clients.get().await,
        Mode::CommandLine => Vec::new(),
    };
    let mut answer = response([
        ("roots", Value::Array(roots)),
        ("clients", Value::Array(clients)),
        ("watchy_process", process_memory()),
    ]);
    add_warning(&mut answer, left_out.warning());
    Ok(answer.into())
}

fn process_memory() -> Value {
    let Some(ProcessMemory { now, peak }) = heap::process_memory() else {
        return Value::object([]);
    };
    let bytes = |ByteSize(bytes)| Value::Int(bytes.cast_signed());
    Value::object([("memory_bytes", bytes(now)), ("peak_memory_bytes", bytes(peak))])
}

async fn debug_root_status(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    if let Some(listed) = listed_root(session, args).await?
        && let Some(status) = root_status(&listed).await
    {
        return Ok(response([("root_status", status)]).into());
    }
    let root = session.root(args, IfNotWatched::Fail).await?;
    Ok(response([("root_status", root.status().await)]).into())
}

async fn root_status(listed: &ListedRoot) -> Option<Value> {
    Some(listed.root()?.status().await)
}

async fn debug_watcher_info(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    if let Some(listed) = listed_root(session, args).await?
        && let Some(info) = watcher_info(&listed).await
    {
        return Ok(response([("watcher-debug-info", info)]).into());
    }
    let root = session.root(args, IfNotWatched::Fail).await?;
    Ok(response([("watcher-debug-info", root.watcher_info().await)]).into())
}

async fn watcher_info(listed: &ListedRoot) -> Option<Value> {
    Some(listed.root()?.watcher_info().await)
}

// <llm-prose>
/// Checks the path as given first because the file system may be stuck, and doesn't keep
/// the root from becoming idle.
// </llm-prose>
async fn listed_root(
    session: &Session,
    args: &[Value],
) -> Result<Option<ListedRoot>, CommandError> {
    let Some(path) = args.get(1).and_then(Value::as_path) else { return Ok(None) };
    let find = async |path: &Path| {
        let mut listed = session.host.registry.list().await?.into_iter();
        Ok::<_, CommandError>(listed.find(|listed| listed.path == path))
    };
    if let Some(listed) = find(&path).await? {
        return Ok(Some(listed));
    }
    let resolved = session.host.registry.canonicalize(&path);
    match session.caller.unless_gone(resolved).await? {
        Ok(resolved) => find(&resolved).await,
        Err(_) => Ok(None),
    }
}
