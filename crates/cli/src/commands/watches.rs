// SPDX-License-Identifier: MPL-2.0

use super::{
    Command,
    command::{PathArgument, check_count, run},
};
use crate::{
    error::CommandError,
    registry::{IfNotWatched, Project, Resolved},
    root::Root,
    session::{Reply, Session, response},
    system::{WATCHER, bytes_of},
    utf8::LeftOut,
    value::{Object, Value, add_warning},
};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};
use watchy::SyncMode;

// <llm-prose>
/// This option avoids creating a new watch when another watch already reports the
/// directory's contents.
// </llm-prose>
pub const UNLESS_COVERED: &str = "unless_covered";
pub const IS_NEW: &str = "is_new";

pub(super) const COMMANDS: &[Command] = &[
    Command::anyone("watch", PathArgument::Required, run!(watch)),
    Command::anyone("watch-project", PathArgument::Required, run!(watch_project)),
    Command::anyone("watch-list", PathArgument::None, run!(watch_list)),
    Command::owner("watch-del", PathArgument::RequiredAsGiven, run!(watch_del)),
    Command::owner("watch-del-all", PathArgument::None, run!(watch_del_all)),
    Command::owner("get-config", PathArgument::Required, run!(get_config)),
];

async fn watch(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    let Some(options) = args.get(2) else {
        check_count(args, 2)?;
        let root = session.root(args, IfNotWatched::Watch).await?;
        return watch_response(session, &root, None).await;
    };
    check_count(args, 3)?;
    let Some(Value::Bool(true)) = options.get(UNLESS_COVERED) else {
        let error = format!("the options of 'watch' must have '{UNLESS_COVERED}': true");
        return Err(CommandError::validation(error));
    };
    let Resolved { root, is_new } = session.root_unless_covered(&path_of(args)?).await?;
    watch_response(session, &root, Some((IS_NEW, Value::Bool(is_new)))).await
}

fn path_of(args: &[Value]) -> Result<Cow<'_, Path>, CommandError> {
    let path = args[1].as_path();
    path.ok_or_else(|| CommandError::validation("second argument must be a string"))
}

async fn watch_project(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let Project { root, relative_path } = session.project(&path_of(args)?).await?;
    let is_root = relative_path.as_os_str().is_empty();
    let relative_path =
        (!is_root).then(|| ("relative_path", Value::path(&relative_path)));
    watch_response(session, &root, relative_path).await
}

// <llm-prose>
/// Syncing forces a new watch to crawl immediately so an unreadable root fails this
/// command. We use `SyncMode::Events` because the answer contains no files, leaving
/// uncovered paths to the client's next query.
// </llm-prose>
async fn watch_response(
    session: &Session,
    root: &Root,
    field: Option<(&str, Value)>,
) -> Result<Reply, CommandError> {
    let synced = session.caller.unless_gone(root.update(SyncMode::Events, None)).await?;
    let view = synced.map_err(|error| {
        CommandError::RootResolve(format!(
            "unable to resolve root {}: {error}",
            root.path().display()
        ))
    })?;
    let mut answer = response([
        ("watch", Value::path(root.path())),
        ("watcher", Value::text(WATCHER)),
    ]);
    answer.extend(field.map(|(name, value)| (name.to_owned(), value)));
    root.add_warning(&view, &mut answer);
    let registry = &session.host.registry;
    session.caller.unless_gone(registry.wait_for_save()).await??;
    registry.add_save_warning(&mut answer);
    Ok(answer.into())
}

async fn watch_list(session: &mut Session, _: &[Value]) -> Result<Reply, CommandError> {
    Ok(roots_response(session, &session.host.registry.paths().await?).into())
}

fn roots_response(session: &Session, roots: &[PathBuf]) -> Object {
    let (listed, left_out): (Vec<_>, Vec<_>) = roots
        .iter()
        .partition(|root| session.caller.accepted.include(&bytes_of(root.as_os_str())));
    let listed = listed.into_iter().map(|root| Value::path(root)).collect();
    let mut answer = response([("roots", Value::Array(listed))]);
    let left_out = LeftOut { roots: left_out.len(), ..LeftOut::default() };
    add_warning(&mut answer, left_out.warning());
    answer
}

async fn watch_del(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let registry = &session.host.registry;
    let limit = session.host.environment.limits.abandoned;
    let forgotten = match args[1].as_path() {
        Some(path) => {
            let forget = registry.forget_watch(&path, "watch-del");
            session.caller.unless_gone_for(limit, forget).await??
        }
        None => None,
    };
    let (path, ended) = match forgotten {
        Some(path) => (path, true),
        // <llm-prose>
        // This usually fails with the error the client expects. If another client just
        // started watching the directory, it succeeds and we end that watch.
        // </llm-prose>
        None => {
            let root = session.root(args, IfNotWatched::Fail).await?;
            let path = root.path().to_owned();
            let ended = registry.forget_watch(&path, "watch-del").await?.is_some();
            (path, ended)
        }
    };
    let mut answer =
        response([("watch-del", Value::Bool(ended)), ("root", Value::path(&path))]);
    registry.add_save_warning(&mut answer);
    Ok(answer.into())
}

async fn watch_del_all(
    session: &mut Session,
    _: &[Value],
) -> Result<Reply, CommandError> {
    let ended = session.host.registry.end_all("watch-del-all").await?;
    let mut answer = roots_response(session, &ended);
    session.host.registry.add_save_warning(&mut answer);
    Ok(answer.into())
}

async fn get_config(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 2)?;
    let root = session.root(args, IfNotWatched::Fail).await?;
    let config = root.config().file.clone();
    Ok(response([("config", Value::Object(config))]).into())
}
