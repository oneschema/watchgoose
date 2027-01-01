// SPDX-License-Identifier: MPL-2.0

use super::{
    QueryOutput, Root, Snapshot, comparisons::BaseCommit, time_limit::TimeLimit,
};
use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec, ScmClock},
    error::CommandError,
    expr::Horizon,
    held::HeldChanges,
    query::{Audience, Baseline, Freshness, Position, Query},
    rows::{Matches, RenderContext},
    runtime::{blocking, blocking_in_time},
    search::Search,
    value::join_warnings,
};
use gander::{
    RelPath,
    view::{Doubts, Tick, View},
};
use std::{iter, sync::Arc, time::Duration};
use tracing::warn;
use watchgoose_scm::Comparison;

// <llm-prose>
/// A busy file such as a log may never stop changing, so we cap how many times a query
/// syncs and retries.
// </llm-prose>
const CONTENT_RETRIES: usize = 5;
const THREAD_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(super) struct Evaluation {
    pub(super) root: Arc<Root>,
    pub(super) query: Arc<Query>,
    pub(super) audience: Audience,
    pub(super) scope: Scope,
    pub(super) caller: Caller,
}

impl Evaluation {
    // <llm-prose>
    /// Syncs run here instead of in the job, because a sync also needs a blocking pool
    /// thread. If jobs waited on syncs, enough could fill the pool and deadlock.
    ///
    /// `limit` applies to merge-base comparisons and retry syncs, not searching or
    /// reading files.
    // </llm-prose>
    pub(super) async fn answer(
        self,
        snapshot: Snapshot,
        new_base: Option<BaseCommit>,
        limit: Option<TimeLimit>,
    ) -> Result<QueryOutput, CommandError> {
        // <llm-prose>
        // Polling clients usually see no changes, so we answer directly here instead of
        // paying two thread switches for a job.
        // </llm-prose>
        if new_base.is_none()
            && let Some(output) = self.answer_without_changes(&snapshot)?
        {
            return Ok(output);
        }
        let this = Arc::new(self);
        let first = this.search(snapshot, new_base.as_ref(), limit).await?;
        let mut evaluated = first.ok_or_else(|| {
            CommandError::source_control(format!(
                "the working copy wasn't compared with the merge base within {}. This \
                 comparison or an earlier one may still be running, so try again later",
                TimeLimit::or_default(limit)
            ))
        })?;
        let can_wait = match (&this.scope, this.query.freshness) {
            (Scope::Requested { .. }, Freshness::AllowStale) => false,
            (Scope::Requested { .. }, Freshness::Within(_))
            | (Scope::ChangesSince(_) | Scope::Unsent(_), _) => true,
        };
        if !can_wait {
            return Ok(evaluated.output);
        }
        for _ in 0..CONTENT_RETRIES {
            if evaluated.changed_files.is_empty() {
                break;
            }
            let Some(snapshot) = this.root.sync_again(limit, &this.caller).await? else {
                break;
            };
            let Some(again) = this.search(snapshot, new_base.as_ref(), limit).await?
            else {
                warn!(
                    "a file changed while a query read it, and there was no time to compare \
                     again"
                );
                break;
            };
            evaluated = again;
        }
        Ok(evaluated.output)
    }

    async fn search(
        self: &Arc<Self>,
        snapshot: Snapshot,
        new_base: Option<&BaseCommit>,
        limit: Option<TimeLimit>,
    ) -> Result<Option<Evaluated>, CommandError> {
        let horizon = self.horizon(&snapshot);
        let is_fresh =
            self.scope.baseline(&self.query, &snapshot, &horizon)? == Baseline::Fresh;
        // <llm-prose>
        // Only the clock decides whether an answer is fresh, even when it lists files
        // differing from a commit. When the client wants no files in a fresh answer, we
        // can skip the comparison.
        // </llm-prose>
        let wants_files = !(is_fresh && self.query.empty_on_fresh_instance);
        let (differences, warnings) = match new_base.filter(|_| wants_files) {
            None => (None, Vec::new()),
            Some(base) => {
                let compare = self.root.compare(
                    snapshot.clone(),
                    base.clone(),
                    limit,
                    &self.caller,
                );
                let Some(compared) = compare.await? else { return Ok(None) };
                let Comparison { view: _, differences, warnings, changed_files: _ } =
                    compared;
                (Some(differences), warnings)
            }
        };
        // <llm-prose>
        // Reading a file can stall, for example on a network file system. If the caller
        // leaves, we stop waiting for the job, and it exits at its next cancellation
        // check.
        // </llm-prose>
        let this = self.clone();
        let evaluate = move || {
            #[cfg(test)]
            this.root.run_hook(|hooks| &mut hooks.before_search);
            let baseline = match &differences {
                None => this.scope.baseline(&this.query, &snapshot, &horizon)?,
                Some(differences) => Baseline::Commit(differences),
            };
            this.run_on(snapshot, horizon, baseline, is_fresh, warnings)
        };
        let evaluated = async {
            match &self.scope {
                // <llm-prose>
                // If every thread in the blocking pool is stuck, a client gets an error
                // instead of waiting forever. Subscriptions and triggers keep waiting
                // because giving up would lose changes.
                // </llm-prose>
                Scope::Requested { .. } => {
                    blocking_in_time(THREAD_TIMEOUT, evaluate).await.ok_or_else(|| {
                        CommandError::query_exec(format!(
                            "no thread of the daemon was free for {} seconds. All of them are \
                             busy or hang, for example on a network drive that doesn't respond",
                            THREAD_TIMEOUT.as_secs()
                        ))
                    })?
                }
                Scope::ChangesSince(_) | Scope::Unsent(_) => blocking(evaluate).await,
            }
        };
        let evaluated = self.caller.unless_gone(evaluated).await??;
        self.root.look_again(evaluated.changed_files.clone()).await;
        Ok(Some(evaluated))
    }

    // <llm-prose>
    /// This looks at no files, so it is fast enough to run on a Tokio task without a job.
    // </llm-prose>
    pub(super) fn answer_without_changes(
        &self,
        snapshot: &Snapshot,
    ) -> Result<Option<QueryOutput>, CommandError> {
        let horizon = self.horizon(snapshot);
        let baseline = self.scope.baseline(&self.query, snapshot, &horizon)?;
        let has_changes = match baseline {
            Baseline::Since(tick) => snapshot.has_changes_since(tick),
            Baseline::Fresh | Baseline::Commit(_) | Baseline::Unsent { .. } => true,
        };
        if has_changes || self.query.has_generator() {
            return Ok(None);
        }
        let Evaluated { output, changed_files: _ } =
            self.run_on(snapshot.clone(), horizon, baseline, false, Vec::new())?;
        Ok(Some(output))
    }

    fn horizon(&self, view: &View) -> Horizon {
        let now = self.root.now(view);
        Horizon { era: self.root.era, now, forgotten: view.forgotten() }
    }

    // <llm-prose>
    /// The clock, files, and warnings all come from one snapshot. If the clock were newer
    /// than the files, the client would miss any change in between.
    // </llm-prose>
    fn run_on(
        &self,
        snapshot: Snapshot,
        horizon: Horizon,
        baseline: Baseline<'_>,
        is_fresh_instance: bool,
        mut warnings: Vec<String>,
    ) -> Result<Evaluated, CommandError> {
        let Self { root, query, audience, scope: _, caller } = self;
        let view = snapshot.into_view();
        let context =
            RenderContext { root: root.on_disk(), hashes: &root.hashes, era: root.era };
        let unreadable = view.unreadable();
        let has_lost_events = view.events_lost_since().is_some();
        let is_failing = view.failing().is_some();
        let readiness = root.readiness(&view);
        warnings.extend(root.warning(&view, &unreadable));
        let doubts = baseline.doubts(*audience);
        let has_directory_changed = baseline.oldest().is_some_and(|since| {
            has_directory_changed(&view, query.relative_root(), since, doubts)
        });
        let search =
            Search::run(query, view, baseline, horizon, *audience, &context, caller)?;
        #[cfg(test)]
        root.run_hook(|hooks| &mut hooks.after_search);
        let Matches { files, names, left_out, changed_files } = search.finish()?;
        warnings.extend(left_out.warning());
        let output = QueryOutput {
            clock: Clock { era: root.era, tick: horizon.now },
            merge_base: None,
            is_fresh_instance,
            files,
            names,
            forgotten: horizon.forgotten.through.tick,
            left_out,
            has_lost_events,
            is_failing,
            readiness,
            has_directory_changed,
            unreadable,
            warning: join_warnings(&warnings),
        };
        Ok(Evaluated { output, changed_files })
    }
}

// <llm-prose>
/// When `top` doesn't exist, an ancestor directory could have been renamed into place
/// with `top` inside and renamed away again. Because no event names `top` in that case,
/// we also walk its ancestors.
// </llm-prose>
fn has_directory_changed(
    view: &View,
    top: &RelPath,
    since: Tick,
    doubts: Doubts,
) -> bool {
    for dir in iter::once(top.clone()).chain(top.ancestors()) {
        if let Some(file) = view.file(&dir) {
            let has_changed = match doubts {
                Doubts::Include => file.changed().tick > since || file.has_doubt(),
                Doubts::LeaveOut => file.is_news_since(since),
            };
            if has_changed {
                return true;
            }
            if file.exists() {
                return false;
            }
        }
    }
    false
}

#[derive(Debug)]
pub struct Unsent {
    pub held: HeldChanges,
    pub since: Option<Tick>,
    pub doubts: Doubts,
    pub forgotten: Tick,
}

struct Evaluated {
    output: QueryOutput,
    changed_files: Vec<RelPath>,
}

#[derive(Debug)]
pub(super) enum Scope {
    Requested { cursor: Option<Tick> },
    ChangesSince(Option<Position>),
    Unsent(Arc<Unsent>),
}

impl Scope {
    fn baseline(
        &self,
        query: &Query,
        view: &View,
        horizon: &Horizon,
    ) -> Result<Baseline<'_>, CommandError> {
        match self {
            Self::Requested { cursor } => {
                let baseline = match &query.since {
                    None => Baseline::Fresh,
                    Some(
                        ClockSpec::Clock(clock)
                        | ClockSpec::SourceControl(ScmClock { clock, .. }),
                    ) => horizon.resolve(*clock).map_or(Baseline::Fresh, Baseline::Since),
                    Some(ClockSpec::Timestamp(time)) => {
                        if horizon.covers(*time) {
                            // <llm-prose>
                            // `before` can come from a background sync and be newer than
                            // `horizon.now` (see `Root::now`), so we cap it.
                            // </llm-prose>
                            let before = view.last_tick_before(*time);
                            Baseline::Since(before.min(horizon.now))
                        } else {
                            Baseline::Fresh
                        }
                    }
                    Some(ClockSpec::Cursor(_)) => cursor
                        .filter(|tick| *tick >= horizon.forgotten.through.tick)
                        .map_or(Baseline::Fresh, Baseline::Since),
                };
                let has_lost_a_clock = baseline
                    .oldest()
                    .is_some_and(|since| query.has_lost_a_clock_since(since, horizon));
                Ok(if has_lost_a_clock { Baseline::Fresh } else { baseline })
            }
            Self::ChangesSince(position) => Ok(position
                .filter(|Position { since, forgotten }| {
                    !query.needs_complete_list(Some(*since), *forgotten, horizon)
                })
                .map_or(Baseline::Fresh, |position| Baseline::Since(position.since))),
            Self::Unsent(unsent) => {
                let Unsent { held, since, doubts, forgotten } = &**unsent;
                let unsent = Baseline::Unsent { held, since: *since, doubts: *doubts };
                let is_incomplete =
                    query.needs_complete_list(unsent.oldest(), *forgotten, horizon);
                Ok(if is_incomplete { Baseline::Fresh } else { unsent })
            }
        }
    }
}
