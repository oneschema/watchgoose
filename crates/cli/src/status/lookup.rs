// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    error::CommandError,
    registry::{ListedRoot, Registry},
    system::is_missing,
    value::Value,
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{task::JoinHandle, time::timeout};
use watchgoose_sys::names_a_directory;

const LOOKUP_LIMIT: Duration = Duration::from_secs(1);
pub const NO_ANSWER: &str = "the file system doesn't respond";

pub fn path_argument(args: &[Value]) -> Result<PathBuf, CommandError> {
    let path = args
        .get(1)
        .and_then(Value::as_path)
        .ok_or_else(|| CommandError::validation("the first argument has to be a path"))?;
    if !path.is_absolute() {
        let path = path.display();
        return Err(CommandError::validation(format!(
            "path \"{path}\" must be absolute"
        )));
    }
    Ok(path.into_owned())
}

pub async fn within_limit<T, F>(
    caller: &Caller,
    look: F,
) -> Result<Option<T>, CommandError>
where
    F: Future<Output = T>,
{
    Ok(caller.unless_gone(timeout(LOOKUP_LIMIT, look)).await?.ok())
}

// <llm-prose>
/// Opens a root's directory the way a sync does.
///
/// Renaming a directory above the root generates no event on Linux or illumos, so the
/// root's task notices only at its next sync.
// </llm-prose>
#[derive(Debug)]
pub struct RootCheck(JoinHandle<Option<io::Error>>);

impl RootCheck {
    // <llm-prose>
    /// Spawns a task so `daemon-status` checks every root at the same time, taking no
    /// longer than a single unresponsive root.
    // </llm-prose>
    pub fn start(registry: &Registry, root: &Path) -> Self {
        let registry = registry.clone();
        let root = root.to_owned();
        Self(tokio::spawn(async move {
            let opened = registry.look_up(move || fs::read_dir(root).map(drop));
            let opened = timeout(LOOKUP_LIMIT, opened).await;
            let hangs = |_| Err(io::Error::new(io::ErrorKind::TimedOut, NO_ANSWER));
            opened.unwrap_or_else(hangs).err()
        }))
    }

    pub async fn error(self) -> Option<io::Error> {
        self.0.await.expect("the runtime runs until the process exits")
    }
}

// <llm-prose>
/// Returns the innermost watch that contains `path`. A watch that is only in the state
/// file doesn't count, because a watch above it can contain `path`.
// </llm-prose>
pub fn root_of<'a>(listed: &'a [ListedRoot], path: &Path) -> Option<&'a ListedRoot> {
    let above = listed.iter().filter(|listed| {
        listed.why_not_restored().is_none() && path.starts_with(&listed.path)
    });
    above.max_by_key(|listed| listed.path.components().count())
}

// <llm-prose>
/// Resolves symlinks in `path`'s ancestors, keeping a final symlink intact so status
/// commands can report on it.
///
/// A trailing slash like `link/` still resolves the symlink to its directory. When
/// directories are missing, this resolves the closest existing ancestor.
// </llm-prose>
pub async fn resolve_directory(registry: &Registry, path: &Path) -> io::Result<PathBuf> {
    let ends_in_a_name = path.file_name().is_some();
    if !ends_in_a_name || names_a_directory(path) {
        match registry.canonicalize(path).await {
            Err(error) if ends_in_a_name && is_missing(&error) => {}
            resolved => return resolved,
        }
    }
    for directory in path.ancestors().skip(1) {
        match registry.canonicalize(directory).await {
            Ok(resolved) => {
                let rest = path.strip_prefix(directory).expect("it is an ancestor");
                return Ok(resolved.join(rest));
            }
            // <llm-prose>
            // `file_name` is `None` for `..`, so we stop instead of guessing where `..`
            // leads through a missing directory.
            // </llm-prose>
            Err(error) if is_missing(&error) && directory.file_name().is_some() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path.to_owned())
}

// <llm-prose>
/// Uses the resolved path when lookup succeeded, and otherwise falls back to `given` so
/// an unresponsive file system still gets a status.
///
/// Without a lookup we don't know where `..` leads, so any `given` path containing `..`
/// fails with an error.
// </llm-prose>
pub fn found_or_given(
    found: Option<io::Result<PathBuf>>,
    given: &Path,
) -> Result<PathBuf, CommandError> {
    let reason = match found {
        Some(Ok(path)) => return Ok(path),
        Some(Err(error)) => error.to_string(),
        None => NO_ANSWER.to_owned(),
    };
    if given.components().any(|component| component == Component::ParentDir) {
        let given = given.display();
        return Err(CommandError::failed(format!("can't look up {given}: {reason}")));
    }
    Ok(given.to_owned())
}
