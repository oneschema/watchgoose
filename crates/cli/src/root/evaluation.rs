// SPDX-License-Identifier: MPL-2.0

use super::{QueryOutput, Root, Snapshot, time_limit::TimeLimit};
use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec},
    error::CommandError,
    expr::Horizon,
    query::{Baseline, Freshness, Query},
    rows::{Matches, RenderContext},
    runtime::blocking_in_time,
    search::Search,
    value::join_warnings,
};
use std::{sync::Arc, time::Duration};
use watchy::{
    RelPath,
    view::{Tick, View},
};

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
    pub(super) cursor: Option<Tick>,
    pub(super) caller: Caller,
}

impl Evaluation {
    // <llm-prose>
    /// Syncs run here instead of in the job, because a sync also needs a blocking pool
    /// thread. If jobs waited on syncs, enough could fill the pool and deadlock.
    ///
    /// `limit` applies to retry syncs, not searching or reading files.
    // </llm-prose>
    pub(super) async fn answer(
        self,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
    ) -> Result<QueryOutput, CommandError> {
        // <llm-prose>
        // Polling clients usually see no changes, so we answer directly here instead of
        // paying two thread switches for a job.
        // </llm-prose>
        if let Some(output) = self.answer_without_changes(&snapshot)? {
            return Ok(output);
        }
        let this = Arc::new(self);
        let mut evaluated = this.search(snapshot).await?;
        match this.query.freshness {
            Freshness::AllowStale => return Ok(evaluated.output),
            Freshness::Within(_) => {}
        }
        for _ in 0..CONTENT_RETRIES {
            if evaluated.changed_files.is_empty() {
                break;
            }
            let Some(snapshot) = this.root.sync_again(limit, &this.caller).await? else {
                break;
            };
            evaluated = this.search(snapshot).await?;
        }
        Ok(evaluated.output)
    }

    async fn search(
        self: &Arc<Self>,
        snapshot: Snapshot,
    ) -> Result<Evaluated, CommandError> {
        // <llm-prose>
        // Reading a file can stall, for example on a network file system. If the caller
        // leaves, we stop waiting for the job, and it exits at its next cancellation
        // check.
        // </llm-prose>
        let this = self.clone();
        let evaluate = move || {
            #[cfg(test)]
            this.root.run_hook(|hooks| &mut hooks.before_search);
            let horizon = this.horizon(&snapshot);
            let baseline = this.baseline(&snapshot, &horizon);
            let is_fresh = baseline == Baseline::Fresh;
            this.run_on(snapshot, horizon, baseline, is_fresh)
        };
        // <llm-prose>
        // If every thread in the blocking pool is stuck, a client gets an error instead
        // of waiting forever.
        // </llm-prose>
        let evaluated = blocking_in_time(THREAD_TIMEOUT, evaluate);
        let evaluated =
            self.caller.unless_gone(evaluated).await?.ok_or_else(|| {
                CommandError::query_exec(format!(
                    "no thread of the daemon was free for {} seconds. All of them are \
                 busy or hang, for example on a network drive that doesn't answer",
                    THREAD_TIMEOUT.as_secs()
                ))
            })??;
        self.root.look_again(evaluated.changed_files.clone()).await;
        Ok(evaluated)
    }

    // <llm-prose>
    /// This looks at no files, so it is fast enough to run on a Tokio task without a job.
    // </llm-prose>
    pub(super) fn answer_without_changes(
        &self,
        snapshot: &Snapshot,
    ) -> Result<Option<QueryOutput>, CommandError> {
        let horizon = self.horizon(snapshot);
        let baseline = self.baseline(snapshot, &horizon);
        let has_changes = match baseline {
            Baseline::Since(tick) => snapshot.has_changes_since(tick),
            Baseline::Fresh => true,
        };
        if has_changes || self.query.has_generator() {
            return Ok(None);
        }
        let Evaluated { output, changed_files: _ } =
            self.run_on(snapshot.clone(), horizon, baseline, false)?;
        Ok(Some(output))
    }

    fn baseline(&self, view: &View, horizon: &Horizon) -> Baseline {
        let baseline = match &self.query.since {
            None => Baseline::Fresh,
            Some(ClockSpec::Clock(clock)) => {
                horizon.resolve(*clock).map_or(Baseline::Fresh, Baseline::Since)
            }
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
            Some(ClockSpec::Cursor(_)) => self
                .cursor
                .filter(|tick| *tick >= horizon.forgotten.through.tick)
                .map_or(Baseline::Fresh, Baseline::Since),
        };
        let has_lost_a_clock = match baseline {
            Baseline::Fresh => false,
            Baseline::Since(since) => self.query.has_lost_a_clock_since(since, horizon),
        };
        if has_lost_a_clock { Baseline::Fresh } else { baseline }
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
        baseline: Baseline,
        is_fresh_instance: bool,
    ) -> Result<Evaluated, CommandError> {
        let Self { root, query, cursor: _, caller } = self;
        let mut warnings = Vec::new();
        let view = snapshot.into_view();
        let context =
            RenderContext { root: root.on_disk(), hashes: &root.hashes, era: root.era };
        let unreadable = view.unreadable();
        warnings.extend(root.warning(&view, &unreadable));
        let search = Search::run(query, view, baseline, horizon, &context, caller)?;
        #[cfg(test)]
        root.run_hook(|hooks| &mut hooks.after_search);
        let Matches { files, left_out, changed_files } = search.finish()?;
        warnings.extend(left_out.warning());
        let output = QueryOutput {
            clock: Clock { era: root.era, tick: horizon.now },
            is_fresh_instance,
            files,
            warning: join_warnings(&warnings),
        };
        Ok(Evaluated { output, changed_files })
    }
}

struct Evaluated {
    output: QueryOutput,
    changed_files: Vec<RelPath>,
}
