// SPDX-License-Identifier: MPL-2.0

use super::{
    config,
    lookup::{
        RootCheck, found_or_given, path_argument, resolve_directory, root_of,
        within_limit,
    },
};
use crate::{
    codec::{Encoded, StringForm},
    conversions::{self, EVENT_SOURCE},
    error::CommandError,
    protocol,
    registry::ListedRoot,
    root::{Root, RootActivity},
    session::{Reply, Session},
    sysctl::InotifyLimit,
    system::{bytes_of, is_missing},
    trigger::{EndedRun, ListedTrigger, Origin, Run, TriggerSpec},
    utf8::AcceptedStrings,
    value::Value,
};
use gander::{
    DirectoryFds, RelPath, Uncovered, UnreadablePath,
    stats::{CheckStatus, JournalUse, PastLoss, RootStats},
    view::View,
    wire::Wire,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};
use tokio::task::block_in_place;
use watchgoose_types::{
    limits::{Limit, LimitKind},
    paths::PathBytes,
    root_status::{
        self as status, EventLosses, EventProblem, EventStatus, FailingTree, FinishedRun,
        FirstRead, ReadTree, RootState, RootStatus, RunOutcome, TreeSize, TreeState,
        TriggerDefinition, TriggerRun, UnreadablePaths, WatchedRoot,
    },
    uncovered::{UncoveredExample, UncoveredGroup},
};

const MOST_EXAMPLES: usize = 3;

pub async fn root_status(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let path = path_argument(args)?;
    let registry = &session.host.registry;
    let found = within_limit(&session.caller, async {
        match registry.canonicalize(&path).await {
            Err(error) if is_missing(&error) => resolve_directory(registry, &path).await,
            found => found,
        }
    });
    let found = found.await?;
    let found = found_or_given(found, &path)?;
    let listed = registry.list().await?;
    let at = |path: &Path| listed.iter().find(|listed| listed.path == path);
    let of_path = at(&path).or_else(|| at(&found));
    if let Some(root) = of_path.or_else(|| root_of(&listed, &found)) {
        let limit = shared_limit(&session.host.environment.directory_fds, &listed);
        let examples = Some(session.caller.accepted);
        let check = RootCheck::start(registry, &root.path);
        if let Some(status) = describe_root(root, check, limit, examples).await {
            return protocol::typed(&status);
        }
    }
    protocol::typed(&RootStatus {
        path: conversions::path(&path),
        state: RootState::NotWatched,
    })
}

pub fn shared_limit(
    directory_fds: &DirectoryFds,
    listed: &[ListedRoot],
) -> Option<Limit> {
    if cfg!(target_os = "linux") {
        let views = listed.iter().filter_map(|listed| listed.root()?.view().ok());
        Some(Limit {
            kind: LimitKind::InotifyWatches,
            used_by_watchgoose: views.map(|view| view.watcher().watches as u64).sum(),
            allowed: InotifyLimit::Watches.allowed(Path::new("/")).ok(),
        })
    } else if cfg!(target_os = "macos") {
        Some(Limit {
            kind: LimitKind::OpenDirectories,
            used_by_watchgoose: directory_fds.used() as u64,
            allowed: Some(directory_fds.limit() as u64),
        })
    } else {
        None
    }
}

// <llm-prose>
/// Describes one root's status, filtering example paths and trigger definitions to
/// strings accepted by `examples` and omitting them when `examples` is `None`.
// </llm-prose>
pub async fn describe_root(
    listed: &ListedRoot,
    check: RootCheck,
    shared_limit: Option<Limit>,
    examples: Option<AcceptedStrings>,
) -> Option<RootStatus> {
    let path = conversions::path(&listed.path);
    if listed.is_restoring() {
        return Some(RootStatus { path, state: RootState::Restoring });
    }
    if let Some(why) = listed.why_not_restored() {
        return Some(RootStatus { path, state: RootState::Ended(why.to_owned()) });
    }
    let root = listed.root()?;
    let state = match describe_watched(listed, &root, check, shared_limit, examples).await
    {
        Some(watched) => RootState::Watched(Box::new(watched)),
        None => RootState::Ended(root.end_reason()?),
    };
    Some(RootStatus { path, state })
}

async fn describe_watched(
    listed: &ListedRoot,
    root: &Root,
    check: RootCheck,
    shared_limit: Option<Limit>,
    examples: Option<AcceptedStrings>,
) -> Option<WatchedRoot> {
    let check_error = check.error().await;
    let stats = root.stats().await?;
    let RootActivity { queries, subscriptions, states, event_problem } =
        root.activity().await?;
    let view = root.view().ok()?;
    let own_limit = stats.watcher.capacity.map(|capacity| Limit {
        kind: LimitKind::PortEvents,
        used_by_watchgoose: stats.watcher.watches as u64,
        allowed: Some(capacity as u64),
    });
    let losses =
        stats.last_loss.clone().map(|PastLoss { reason, noticed_ago }| EventLosses {
            count: stats.losses,
            last_ago_ms: noticed_ago.into(),
            last_reason: reason.to_message(),
        });
    let (uncovered, unreadable) = block_in_place(|| {
        (uncovered_groups(root, &view, examples), unreadable_paths(root, &view, examples))
    });
    Some(WatchedRoot {
        tree: tree_state(&stats, &view, check_error),
        watched_for_ms: root.watched_for().into(),
        size: TreeSize {
            files: stats.view.files as u64,
            directories: stats.view.directories as u64,
            deleted: stats.view.deleted as u64,
        },
        events: EventStatus {
            source: EVENT_SOURCE,
            registered: stats.watcher.watches as u64,
            received: stats.watcher.events,
            losses,
            problem: event_problem.or_else(|| journal_problem(&stats)),
        },
        queries,
        checks: check_status(stats.checks),
        uncovered,
        unreadable,
        subscriptions,
        triggers: listed.triggers.iter().map(|t| describe_trigger(t, examples)).collect(),
        states,
        config: config::project_config(root.config(), root.settings()),
        limits: shared_limit.into_iter().chain(own_limit).collect(),
    })
}

fn describe_trigger(
    listed: &ListedTrigger,
    details: Option<AcceptedStrings>,
) -> status::Trigger {
    let ListedTrigger { spec, origin, activity } = listed;
    let last_run = activity.last.as_ref().map(|EndedRun { run, ended, outcome }| {
        let mut outcome = outcome.clone();
        if let (RunOutcome::NotStarted(error), None) = (&mut outcome, details) {
            *error = None;
        }
        FinishedRun {
            ended_ago_ms: ended.elapsed().into(),
            took_ms: ended.duration_since(run.started).into(),
            files: run.files as u64,
            outcome,
        }
    });
    status::Trigger {
        name: spec.name().to_string(),
        definition: details.and_then(|accepted| trigger_definition(spec, accepted)),
        was_restored: match origin {
            Origin::New | Origin::Replacement => false,
            Origin::StateFile => true,
        },
        running: activity.running.map(|Run { started, files }| TriggerRun {
            started_ago_ms: started.elapsed().into(),
            files: files as u64,
        }),
        last_run,
    }
}

fn trigger_definition(
    spec: &TriggerSpec,
    accepted: AcceptedStrings,
) -> Option<TriggerDefinition> {
    let command: Vec<PathBytes> =
        spec.words().map(|word| PathBytes(bytes_of(word).into_owned())).collect();
    let relative_root = spec.relative_root();
    let relative_root =
        (!relative_root.is_root()).then(|| relative_root.clone().to_message());
    let mut strings = command.iter().chain(&relative_root);
    if !strings.all(|PathBytes(string)| accepted.include(string)) {
        return None;
    }
    // <llm-prose>
    // `watchman_client` sends paths as byte strings, which JSON doesn't have.
    // </llm-prose>
    let expression = spec
        .expression()
        .map(|value| serde_json::to_value(Encoded { value, strings: StringForm::Text }))
        .transpose()
        .ok()?;
    Some(TriggerDefinition { command, relative_root, expression })
}

pub fn journal_problem(stats: &RootStats) -> Option<EventProblem> {
    match stats.watcher.journal {
        JournalUse::NotNeeded | JournalUse::Reading => None,
        JournalUse::Unusable { step: _, error } => {
            Some(EventProblem::JournalUnusable(error.to_message()))
        }
    }
}

pub fn tree_state(
    stats: &RootStats,
    view: &View,
    check_error: Option<io::Error>,
) -> TreeState {
    let running_for_ms = stats.syncs.running_for.map(Into::into);
    if let Some(failing) = view.failing() {
        TreeState::Failing(FailingTree {
            error: failing.error.to_message(),
            failing_for_ms: Some(failing.since.elapsed().into()),
        })
    } else if let Some(error) = check_error {
        let error = conversions::io_error(&error);
        TreeState::Failing(FailingTree { error, failing_for_ms: None })
    } else if view.is_synced() {
        TreeState::Read(ReadTree {
            sync_running_for_ms: running_for_ms,
            lacks_changes: view.lacks_changes(),
        })
    } else {
        TreeState::FirstRead(FirstRead { running_for_ms })
    }
}

pub fn check_status(checks: CheckStatus) -> status::CheckStatus {
    let CheckStatus { last, next_due_in, pause } = checks;
    status::CheckStatus {
        last: last.map(|last| status::LastCheck {
            started_ago_ms: last.started_ago.into(),
            took_us: last.took.into(),
        }),
        next_due_ms: next_due_in.map(Into::into),
        pause_ms: pause.into(),
    }
}

fn uncovered_groups(
    root: &Root,
    view: &View,
    examples: Option<AcceptedStrings>,
) -> Vec<UncoveredGroup> {
    let mut paths: BTreeMap<Uncovered, BTreeSet<&RelPath>> = BTreeMap::new();
    if let Some(accepted) = examples {
        for (path, reason) in view.uncovered_paths() {
            if accepted.include(path.as_bytes()) {
                let first = paths.entry(reason).or_default();
                first.insert(path);
                if first.len() > MOST_EXAMPLES {
                    first.pop_last();
                }
            }
        }
    }
    let group = |(reason, count): (Uncovered, usize)| UncoveredGroup {
        reason: conversions::uncovered_reason(&reason),
        looked_at_by: conversions::looked_at_by(&reason),
        count: count as u64,
        examples: paths
            .remove(&reason)
            .unwrap_or_default()
            .into_iter()
            .map(|path| UncoveredExample {
                path: conversions::path_in(root.path(), path),
            })
            .collect(),
    };
    view.uncovered().into_iter().map(group).collect()
}

fn unreadable_paths(
    root: &Root,
    view: &View,
    examples: Option<AcceptedStrings>,
) -> UnreadablePaths {
    let paths = view.unreadable();
    let count = paths.len() as u64;
    let is_shown = |unreadable: &UnreadablePath| {
        examples.is_some_and(|accepted| accepted.include(unreadable.path.as_bytes()))
    };
    let shown = paths.into_iter().filter(is_shown).take(MOST_EXAMPLES);
    let shown = shown.map(|UnreadablePath { path, error }| status::UnreadablePath {
        path: conversions::path_in(root.path(), &path),
        error: error.to_message(),
    });
    UnreadablePaths { count, examples: shown.collect() }
}
