// SPDX-License-Identifier: MPL-2.0

use super::RootHandle;
use crate::{
    error::Error,
    filter::{CompiledFilter, Filter},
    query::{
        Changes, FileState, OnFresh, Query, QueryResult, RemovalReason, RemovedPath,
    },
    runtime::{Deadline, output_of},
    view::View,
};
use std::{convert::Infallible, future::pending};
use tokio::sync::oneshot;
use watchgoose_core::{
    path::RelPath,
    store::{Delta, Doubts, State, Which},
};

const PATHS_PER_CHECK: usize = 1_024;

impl RootHandle {
    pub(crate) async fn query(&self, query: Query) -> Result<QueryResult, Error> {
        self.query_with(query, Doubts::Include).await
    }

    pub(crate) async fn query_with(
        &self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        let deadline = Deadline::new(query.timeout);
        query.filter.check_depth()?;
        let filter = CompiledFilter::new(&query.filter)
            .map_err(|error| Error::InvalidFilter { reason: error.to_string() })?;
        let view = self.sync_until(query.sync, query.max_age, deadline).await?;
        let wanted = query.filter.wanted_directories();
        if let Some(path) = wanted.into_iter().find_map(|dir| view.store.unopened_at(dir))
        {
            return Err(Error::Ignored { root: self.root.clone(), path });
        }
        // <llm-prose>
        // Binding `_presence` as `_` would drop the receiver immediately and stop the
        // search.
        // </llm-prose>
        let (caller, _presence) = oneshot::channel::<Infallible>();
        let search = self.runtime.spawn_blocking(move || {
            let is_unwanted = || caller.is_closed() || deadline.has_passed();
            answer(&view, &query, &filter, doubts, &is_unwanted)
                .filter(|_| !is_unwanted())
        });
        let result = async {
            match output_of(search.await) {
                Some(Some(result)) => Ok(result),
                // <llm-prose>
                // Since `_presence` is alive, `None` means the deadline passed, so
                // `deadline.limit` returns the timeout.
                // </llm-prose>
                Some(None) => pending().await,
                None => Err(Error::GanderStopped),
            }
        };
        match deadline.limit(result).await {
            Ok(result) => result,
            Err(timed_out) => Err(self.timed_out(timed_out)),
        }
    }
}

pub(crate) fn answer(
    view: &View,
    query: &Query,
    filter: &CompiledFilter,
    doubts: Doubts,
    is_unwanted: &dyn Fn() -> bool,
) -> Option<QueryResult> {
    let store = &view.store;
    let unreadable = view.unreadable();
    let includes = |path: &RelPath, state: &State| {
        filter.includes(path.into(), state.stat().map(|s| s.kind))
    };
    let must_stop =
        |looked_at: usize| looked_at.is_multiple_of(PATHS_PER_CHECK) && is_unwanted();
    let since = query.since.and_then(|clock| view.tick_of(clock));
    let deltas = since.and_then(|tick| store.deltas_since(tick, doubts));
    let changes = match deltas {
        Some(deltas) => {
            let mut changed = Vec::new();
            let mut removed = Vec::new();
            for (looked_at, (path, delta, history)) in deltas.enumerate() {
                if must_stop(looked_at) {
                    return None;
                }
                match delta {
                    Delta::Present(state) if includes(&path, &state) => {
                        changed.push(FileState::new(view, path, state, history));
                    }
                    // <llm-prose>
                    // The filter rejects this path regardless of kind, so no earlier
                    // result listed it.
                    // </llm-prose>
                    _ if !filter.includes((&path).into(), None) => {}
                    Delta::Present(state) => {
                        // <llm-prose>
                        // When `state.stat()` is `None`, one of the two arms above
                        // matches, so this never skips a path.
                        // </llm-prose>
                        if let Some(stat) = state.stat() {
                            let reason = RemovalReason::Filtered { stat: *stat };
                            removed.push(RemovedPath::new(view, path, reason, history));
                        }
                    }
                    Delta::Deleted { last_known } => {
                        let reason =
                            if !unreadable.is_empty() && store.is_unreachable(&path) {
                                RemovalReason::Unreachable { last_known }
                            } else {
                                RemovalReason::Gone { last_known }
                            };
                        removed.push(RemovedPath::new(view, path, reason, history));
                    }
                }
            }
            Changes::Delta { changed, removed }
        }
        None if query.on_fresh == OnFresh::OmitFiles => Changes::FreshWithoutFiles,
        None => Changes::Fresh { files: matching_files(view, query, filter, must_stop)? },
    };
    Some(QueryResult {
        clock: view.clock(),
        changes,
        has_unnamed_root_changes: store.is_root_hidden()
            && since.is_some_and(|tick| match doubts {
                Doubts::Include => view.has_unnamed_root_changes_since(tick),
                Doubts::LeaveOut => view.root_is_news_since(tick),
            }),
        uncovered: view.uncovered(),
        unreadable,
        crawl: view.crawl(),
        events_lost_since: view.events_lost_since(),
    })
}

fn matching_files<F: Fn(usize) -> bool>(
    view: &View,
    query: &Query,
    filter: &CompiledFilter,
    must_stop: F,
) -> Option<Vec<FileState>> {
    // <llm-prose>
    // Preallocating avoids peak memory spikes, because a growing `Vec` can briefly hold
    // up to three times the final size.
    // </llm-prose>
    let mut files = match query.filter {
        Filter::Everything => Vec::with_capacity(view.store.live_len()),
        Filter::AllOf(_)
        | Filter::AnyOf(_)
        | Filter::Not(_)
        | Filter::Kind(_)
        | Filter::Below(_)
        | Filter::Glob(_) => Vec::new(),
    };
    let mut records = view.store.records(&query.filter.top(), Which::Existing);
    let mut looked_at = 0;
    while let Some((path, record)) = records.next() {
        if must_stop(looked_at) {
            return None;
        }
        looked_at += 1;
        if filter.includes(path, record.kind())
            && let Delta::Present(state) = record.latest()
        {
            let path = path.to_path();
            files.push(FileState::new(view, path, state, record.history()));
        }
    }
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileKind, HiddenPaths, Visibility, runtime::now, sync::SyncMode};
    use std::{
        cell::Cell,
        fs,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;
    use watchgoose_core::{
        directory_fds::DirectoryFds,
        engine::{self, Engine},
        inotify::Inotify,
        store::Tick,
    };
    use watchgoose_sim::{
        dirs::SimDirs,
        fs::{CaseRule, Op},
        inotify::SimInotify,
        world::World,
    };
    use watchgoose_sys::{Backend, EventReach, ResolvedRoot};

    // <llm-prose>
    // Because `new` is gone before the sync, gander never learns its kind, so the symlink
    // filter can't rule it out.
    // </llm-prose>
    #[test]
    fn a_file_that_came_and_went_is_reported_as_gone() {
        let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
        let platform =
            Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world.clone()));
        let mut engine = Engine::new(platform);
        let hidden = HiddenPaths::new(|path| match path.as_bytes() {
            b"log" => Visibility::Hidden,
            _ => Visibility::Reported,
        });
        let mut view = View::new(Some(hidden), now());
        view.sync(engine::SyncMode::Events, Instant::now(), &mut engine)
            .expect("the root is there");
        let since = Some(view.clock());
        for path in ["root/new", "root/log"] {
            world.borrow_mut().apply(&Op::Create(path.into()));
            world.borrow_mut().apply(&Op::Remove(path.into()));
        }
        view.sync(engine::SyncMode::Events, Instant::now(), &mut engine)
            .expect("the root is there");

        let filter = Filter::Kind(FileKind::Symlink);
        let compiled = CompiledFilter::new(&filter).expect("filter is valid");
        let query = Query { since, filter, ..Query::default() };
        let result = answer(&view, &query, &compiled, Doubts::Include, &|| false);
        let changes = result.expect("the result is wanted").changes;
        let Changes::Delta { changed, removed } = changes else {
            panic!("the clock is from this view")
        };
        assert_eq!(changed, []);
        let removed = removed.into_iter().filter(|removed| !removed.path.is_root());
        let removed: Vec<_> =
            removed.map(|removed| (removed.path, removed.reason)).collect();
        let new = RelPath::new(b"new").expect("path is valid");
        assert_eq!(removed, [(new, RemovalReason::Gone { last_known: None })]);
    }

    #[test]
    fn a_query_that_nobody_wants_any_more_stops_searching() {
        const FILES: usize = 5_000;
        let dir = tempdir().expect("test directory created");
        for index in 0..FILES {
            fs::write(dir.path().join(format!("f{index}")), "").expect("file written");
        }
        let root = ResolvedRoot::new(dir.path()).expect("the root is there");
        let (memory, _) = watchgoose_sys::request_memory(|| {});
        let backend =
            Backend::open(root, EventReach::Tree, DirectoryFds::default(), &memory);
        let mut engine = Engine::new(backend.expect("the root can be watched").platform);
        let mut view = View::new(None, now());
        view.sync(engine::SyncMode::Events, Instant::now(), &mut engine)
            .expect("the root is there");
        let filter = CompiledFilter::new(&Filter::Everything).expect("filter is valid");
        for since in [None, Some(view.clock_at(Tick(0)))] {
            let query = Query { since, sync: SyncMode::None, ..Query::default() };
            for (allowed_looks, has_answer) in
                [(usize::MAX, true), (0, false), (2, false)]
            {
                let looks = Cell::new(0);
                let is_unwanted = || {
                    looks.set(looks.get() + 1);
                    looks.get() > allowed_looks
                };
                let result =
                    answer(&view, &query, &filter, Doubts::Include, &is_unwanted);
                assert_eq!(result.is_some(), has_answer);
                let expected =
                    (FILES / PATHS_PER_CHECK + 1).min(allowed_looks.saturating_add(1));
                assert_eq!(looks.get(), expected);
            }
        }
    }
}
