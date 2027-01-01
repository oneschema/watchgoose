// SPDX-License-Identifier: MPL-2.0

use super::{
    lookup::{
        NO_ANSWER, RootCheck, found_or_given, path_argument, resolve_directory, root_of,
        within_limit,
    },
    root::{check_status, journal_problem, tree_state},
    spelling::as_listed,
};
use crate::{
    conversions,
    error::CommandError,
    filename::relative_path,
    protocol,
    root::Root,
    session::{Reply, Session},
    utf8::AcceptedStrings,
    value::Value,
};
use gander::{
    FileKind, PathState as Known, RelPath, Stat, Uncovered, Visibility,
    view::{File, Latest, UnixTime, View, Which},
    wire::Wire,
};
use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::task::block_in_place;
use watchgoose_sys::{Link, stat_path};
use watchgoose_types::{
    config::IgnoreRule,
    path_status::{
        self, DeletedPath, Directory, DirectoryContents, Entry, IgnoredPath, InView,
        KnownPath, OnDisk, PathCoverage, PathState, PathStatus, PresentPath,
        UncoveredPath, WatchedPath,
    },
    paths::PathBytes,
    units::Millis,
};

pub async fn path_status(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let given = path_argument(args)?;
    let registry = &session.host.registry;
    let found = resolve_directory(registry, &given);
    let found = within_limit(&session.caller, found).await?;
    let path = found_or_given(found, &given)?;
    let spelled = registry.look_up({
        let path = path.clone();
        move || as_listed(&path)
    });
    let spelled = within_limit(&session.caller, spelled).await?;
    let path = spelled.and_then(Result::ok).unwrap_or(path);
    let answer =
        |state| protocol::typed(&PathStatus { path: conversions::path(&path), state });
    let listed = registry.list().await?;
    let Some(listed) = root_of(&listed, &path) else {
        return answer(PathState::NotWatched);
    };
    let root_path = conversions::path(&listed.path);
    if listed.is_restoring() {
        return answer(PathState::Restoring(root_path));
    }
    let Some(root) = listed.root() else { return answer(PathState::NotWatched) };
    let relative = relative_path(&listed.path, &path)?;
    // <llm-prose>
    // Any change between the two reads should leave the disk with the newer metadata, so
    // we take the snapshot first.
    // </llm-prose>
    let view = root.view()?;
    let check = RootCheck::start(registry, &listed.path);
    let on_disk = registry.look_up({
        let path = path.clone();
        move || DiskEntry::read(&path)
    });
    let on_disk = match within_limit(&session.caller, on_disk).await? {
        Some(Ok(Some(entry))) => entry.into_status(session.caller.accepted),
        Some(Ok(None)) => OnDisk::Missing,
        Some(Err(error)) if error.kind() != io::ErrorKind::TimedOut => {
            OnDisk::Unknown(error.to_string())
        }
        Some(Err(_)) | None => OnDisk::Unknown(NO_ANSWER.to_owned()),
    };
    let ignored_contents = match root.config().rules.rule_for(&relative) {
        Some((rule, Visibility::HiddenWithContents)) => {
            let rule = rule.clone().to_message();
            let ignored = IgnoredPath { root: root_path, rule, on_disk };
            return answer(PathState::Ignored(Box::new(ignored)));
        }
        Some((rule, Visibility::ContentsHidden)) => Some(rule.clone().to_message()),
        Some((_, Visibility::Reported | Visibility::Hidden)) | None => None,
    };

    let check_error = check.error().await;
    let (Some(stats), Some(activity)) = (root.stats().await, root.activity().await)
    else {
        return answer(PathState::NotWatched);
    };
    let known = view.is_synced().then(|| {
        block_in_place(|| KnownPath {
            in_view: in_view(&view, &relative, ignored_contents.clone()),
            coverage: coverage(&root, &view, &relative),
        })
    });
    answer(PathState::Watched(Box::new(WatchedPath {
        root: root_path,
        tree: tree_state(&stats, &view, check_error),
        event_problem: activity.event_problem.or_else(|| journal_problem(&stats)),
        on_disk,
        known,
        ignored_contents,
        checks: check_status(stats.checks),
    })))
}

fn in_view(view: &View, path: &RelPath, ignored_contents: Option<IgnoreRule>) -> InView {
    let contents = || match ignored_contents {
        Some(rule) => DirectoryContents::Ignored(rule),
        None => DirectoryContents::Entries(count_entries(view, path)),
    };
    if path.is_root() {
        let entry = Entry::Directory(Directory { stat: None, contents: contents() });
        return InView::Present(PresentPath { entry, found_ago_ms: None });
    }
    let Some(file) = view.file(path) else { return InView::NeverSeen };
    let found_ago_ms = least_time_since(file.changed().found_by, SystemTime::now());
    let entry = match file.state() {
        Latest::Deleted { last_known } => {
            let last_known = last_known.map(conversions::stat);
            return InView::Deleted(DeletedPath { last_known, found_ago_ms });
        }
        Latest::Present(Known::Known { stat }) if stat.kind == FileKind::Dir => {
            let stat = Some(conversions::stat(stat));
            Entry::Directory(Directory { stat, contents: contents() })
        }
        Latest::Present(Known::Known { stat }) => Entry::File(conversions::stat(stat)),
        Latest::Present(Known::UnreadableDir { stat, error }) => {
            Entry::Directory(Directory {
                stat: Some(conversions::stat(stat)),
                contents: DirectoryContents::Unreadable(error.to_message()),
            })
        }
        Latest::Present(Known::Unknown { error }) => {
            Entry::Unreadable(error.to_message())
        }
    };
    InView::Present(PresentPath { entry, found_ago_ms })
}

// <llm-prose>
/// Because `found_by` is truncated to whole seconds, subtracting `found_by + 1` gives the
/// minimum elapsed time.
// </llm-prose>
fn least_time_since(UnixTime(found_by): UnixTime, now: SystemTime) -> Option<Millis> {
    let now = now.duration_since(UNIX_EPOCH).ok()?;
    let found_by = u64::try_from(found_by).ok().filter(|secs| *secs <= now.as_secs())?;
    Some(now.saturating_sub(Duration::from_secs(found_by + 1)).into())
}

fn count_entries(view: &View, directory: &RelPath) -> u64 {
    let mut files = view.files(directory, Which::Existing);
    let mut count = 0;
    while let Some((path, _)) = files.next() {
        if path.as_bytes() != directory.as_bytes() {
            count += 1;
            files.skip_contents();
        }
    }
    count
}

fn coverage(root: &Root, view: &View, path: &RelPath) -> PathCoverage {
    let uncovered = |reason: &Uncovered, directory| {
        PathCoverage::Uncovered(UncoveredPath {
            reason: conversions::uncovered_reason(reason),
            looked_at_by: conversions::looked_at_by(reason),
            directory,
        })
    };
    if let Some(reason) = view.why_uncovered(path) {
        return uncovered(&reason, None);
    }
    let exists =
        |path: &RelPath| path.is_root() || view.file(path).is_some_and(File::exists);
    let Some(directory) = path.ancestors().find(&exists) else {
        return PathCoverage::Covered;
    };
    match view.why_uncovered(&directory) {
        Some(reason) => {
            uncovered(&reason, Some(conversions::path_in(root.path(), &directory)))
        }
        None => PathCoverage::Covered,
    }
}

struct DiskEntry {
    stat: Stat,
    target: Option<PathBuf>,
}

impl DiskEntry {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(stat) = stat_path(path)? else { return Ok(None) };
        // <llm-prose>
        // We take `stat` from `Link::read` so the metadata matches the symlink's target.
        // </llm-prose>
        if stat.kind == FileKind::Symlink
            && let Ok(Some(Link { stat, target })) = Link::read(path)
        {
            return Ok(Some(Self { stat, target: Some(target) }));
        }
        Ok(Some(Self { stat, target: None }))
    }

    fn into_status(self, accepted: AcceptedStrings) -> OnDisk {
        let target = self.target.as_deref().map(conversions::path);
        OnDisk::Present(path_status::DiskEntry {
            stat: conversions::stat(self.stat),
            target: target.filter(|PathBytes(target)| accepted.include(target)),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn at_least_this_much_time_has_passed() {
        let now = UNIX_EPOCH + Duration::from_millis(10_100);
        for (found_by, expected) in
            [(7, Some(2100)), (9, Some(100)), (10, Some(0)), (11, None)]
        {
            let time = least_time_since(UnixTime(found_by), now);
            assert_eq!(time, expected.map(Millis), "{found_by}");
        }
    }
}
