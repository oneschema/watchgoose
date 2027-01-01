// SPDX-License-Identifier: MPL-2.0

use super::{
    helpers::{
        CHECK, COUNT_EVENTS, CRAWL, EVENTS, EVENTS_ONLY, Finish, HOUR, NORMAL, ROOT,
        SECOND, TestRoot, contents, create, doubtful_hard_link, exists, hard_link,
        next_check, next_check_job, remove_root, settle, simulate, wait_from,
    },
    windows::WindowsRoot,
};
use crate::{
    actor::root_actor::MAX_SUSPECTS,
    error::Error,
    query::{Changes, FileState, Query, QueryResult},
    reasons::LossReason,
    runtime::now,
    schedule::Checks,
    sync::{SyncMode as QuerySync, WaitOutcome},
};
use std::{
    pin::pin,
    sync::Arc,
    task::{Context, Waker},
    time::Duration,
};
use tokio::{task::spawn_local, time::advance};
use watchgoose_core::{
    engine::{Limits, SyncMode},
    path::RelPath,
};
use watchgoose_sim::{
    fs::{EIO, Op},
    world::Scheduled,
};

impl TestRoot {
    pub(super) async fn query(
        &mut self,
        query: Query,
    ) -> (Result<QueryResult, Error>, Vec<Option<SyncMode>>) {
        let root = self.root.clone();
        self.finish_jobs_during(root.query(query)).await
    }
}

pub(super) fn changed_paths(changes: &Changes) -> Vec<String> {
    let files = match changes {
        Changes::Fresh { files } => files,
        Changes::FreshWithoutFiles => panic!("the query asks for the files"),
        Changes::Delta { changed, .. } => changed,
    };
    let path = |file: &FileState| String::from_utf8_lossy(file.path.as_bytes()).into();
    files.iter().map(path).collect()
}

#[test]
fn a_caller_can_use_a_recent_sync() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        advance(SECOND).await;
        let first = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        advance(SECOND).await;
        let query = |sync, max_age| {
            let root = test.root.clone();
            let query = Query { sync, max_age, ..Query::default() };
            spawn_local(async move { root.query(query).await })
        };
        let during = query(QuerySync::Events, Some(SECOND));
        settle().await;
        running.finish(Finish::Normally);
        let first = first.await.expect("no panic").expect("the root is there");
        let during = during.await.expect("no panic").expect("the first sync will do");
        assert_eq!(during.clock, first.clock());

        // <llm-prose>
        // Any new sync fails once the root is gone, so a query only succeeds by reusing
        // the first sync.
        // </llm-prose>
        test.apply(remove_root());
        advance(SECOND).await;
        let recent = query(QuerySync::Events, Some(2 * SECOND));
        recent.await.expect("no panic").expect("the first sync will do");
        for (mode, max_age, job) in [
            (QuerySync::Crawl, Some(HOUR), CRAWL),
            (QuerySync::Events, Some(2 * SECOND - Duration::from_nanos(1)), EVENTS),
            (QuerySync::Events, None, EVENTS),
            (QuerySync::Normal, Some(2 * SECOND), NORMAL),
        ] {
            let query = Query { sync: mode, max_age, ..Query::default() };
            let (answer, jobs) = test.query(query).await;
            assert_eq!(answer, Err(test.missing()), "{mode:?}");
            assert_eq!(jobs, [job]);
        }
    });
}

#[test]
fn a_failed_sync_only_concerns_callers_that_needed_it() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        test.apply(remove_root());
        let blocker = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        let root = test.root.clone();
        let query = Query { max_age: Some(HOUR), ..Query::default() };
        let covered = spawn_local(async move { root.query(query).await });
        covered.await.expect("no panic").expect("the first sync is recent enough");
        assert!(!blocker.is_finished());
        running.finish(Finish::Normally);
        assert_eq!(blocker.await.expect("no panic").err(), Some(test.missing()));
    });
}

#[test]
fn a_sync_that_fails_halfway_leaves_nothing_for_max_age() {
    let mut has_failed_early = false;
    let mut has_failed_halfway = false;
    for removed_after in 0..16 {
        for failing_call in 1..32 {
            simulate(async {
                let mut test = TestRoot::synced(&[create("a")]).await;
                let before = test.view();
                test.apply(create("temporary"));
                let remove = Op::Remove("root/temporary".into());
                {
                    let mut world = test.world.borrow_mut();
                    world.schedule(vec![Scheduled::new(removed_after, remove)]);
                    world.fail_call(failing_call, EIO);
                }
                let failed = test.sync(QuerySync::Events).await.is_err();
                test.world.borrow_mut().clear_faults();
                if !failed {
                    return;
                }
                let view = test.view();
                let is_same = contents(&view) == contents(&before)
                    && view.unreadable() == before.unreadable();
                has_failed_early |= is_same;
                has_failed_halfway |= !is_same;

                let query = |sync, max_age| {
                    let root = test.root.clone();
                    let query = Query { sync, max_age, ..Query::default() };
                    async move { root.query(query).await }
                };
                let latest = query(QuerySync::None, None);
                let recent = query(QuerySync::Events, Some(HOUR));
                let (latest, jobs) = test.finish_jobs_during(latest).await;
                assert_eq!(latest.expect("a sync has worked").clock, view.clock());
                assert_eq!(jobs, []);
                let (recent, jobs) = test.finish_jobs_during(recent).await;
                recent.expect("the root is there");
                assert_eq!(jobs, if is_same { vec![] } else { vec![EVENTS] });
            });
        }
    }
    assert!(has_failed_early && has_failed_halfway);
}

#[test]
fn a_caller_can_use_the_first_read_of_the_tree() {
    simulate(async {
        let mut test = TestRoot::new(&[create("a")]);
        test.run_job(EVENTS_ONLY).await;
        let query = Query { max_age: Some(HOUR), ..Query::default() };
        let (answer, jobs) = test.query(query).await;
        assert!(changed_paths(&answer.expect("it was read").changes).len() == 2);
        assert_eq!(jobs, []);
    });
}

#[test]
fn a_timeout_covers_waiting_for_a_long_sync() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let known = test.view();
        test.apply(create("b"));
        let _sync = test.ask_for_sync(QuerySync::Events, None);
        let _running = test.next_job(EVENTS).await;
        let start = now();
        let timeout = Some(SECOND);
        let query = Query { timeout, ..Query::default() };
        let timed_out = Error::TimedOut { root: ROOT.into(), timeout: SECOND };
        assert_eq!(test.root.query(query.clone()).await, Err(timed_out));
        assert_eq!(now() - start, SECOND);

        let without_sync = Query { sync: QuerySync::None, ..query };
        let result = test.root.query(without_sync).await.expect("there is a snapshot");
        assert_eq!(result.clock, known.clock());
        assert!(Arc::ptr_eq(&test.view(), &known));
    });
}

#[test]
fn an_answer_is_about_the_snapshot_of_its_own_sync() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let root = test.root.clone();
        let mut query = pin!(root.query(Query::default()));
        let mut context = Context::from_waker(Waker::noop());
        assert!(query.as_mut().poll(&mut context).is_pending());
        test.run_job(NORMAL).await;
        let own = test.view();
        test.apply(create("later"));
        test.sync(QuerySync::Events).await.expect("the root is there");
        assert!(exists(&test.view(), "later"));

        let result = query.await.expect("the root is there");
        assert_eq!(result.clock, own.clock());
        assert_eq!(changed_paths(&result.changes), ["", "a"]);
        let since = Query { since: Some(result.clock), ..Query::default() };
        let since = Query { sync: QuerySync::None, ..since };
        let later = test.root.query(since).await.expect("the root is there").changes;
        assert!(changed_paths(&later).contains(&"later".to_owned()));
    });
}

#[test]
fn a_query_without_a_sync_fails_if_no_sync_has_succeeded() {
    simulate(async {
        let mut test = TestRoot::new(&[]);
        test.apply(remove_root());
        let without_sync = Query { sync: QuerySync::None, ..Query::default() };
        // <llm-prose>
        // The second iteration shows that a failed sync doesn't count.
        // </llm-prose>
        for _ in 0..2 {
            let root = test.root.clone();
            let query = root.query(without_sync.clone());
            let (answer, _) = test.finish_jobs_during(query).await;
            assert_eq!(answer, Err(test.missing()));
        }
    });
}

#[test]
fn a_loss_that_one_sync_makes_up_for_ends_a_wait() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let wait = wait_from(&test.view(), Duration::ZERO, Some(HOUR));
        let waiter = test.ask_to_wait(wait, Checks::Never);
        settle().await;
        test.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
        test.sync(QuerySync::Events).await.expect("the root is there");
        assert_eq!(test.view().events_lost_since(), None);
        let loss = test.view().last_loss().expect("the sync has noticed it");
        assert_eq!(loss.reason, LossReason::SystemCall(EIO));
        assert_eq!(waiter.await.expect("no panic"), Ok(WaitOutcome::Changed));
        let query = Query { since: Some(wait.after), ..Query::default() };
        let result = test.query(query).await.0;
        let Changes::Fresh { files } = result.expect("query answered").changes else {
            panic!("the clock is from before the loss");
        };
        assert_eq!(files.len(), 2, "the root and one file");
    });
}

// <llm-prose>
// Because the file server's clock is an hour ahead, each query lists `linked` as a doubt
// in case it changed. Waiters must not hear about each doubt, or the root would never
// settle. The next background check still announces them, because one of them can be a
// real change.
// </llm-prose>
#[test]
fn a_waiter_hears_after_a_check_about_a_file_that_is_too_new_to_trust() {
    simulate(async {
        let mut test = TestRoot::synced(&doubtful_hard_link()).await;
        let first = test.view();
        let settled = first.last_news_at();
        let wait = wait_from(&first, SECOND, None);
        let waiter = test.ask_to_wait(wait, Checks::WhenDue);
        settle().await;
        let mut clock = first.clock();
        let mut queries = 0;
        while !waiter.is_finished() {
            let query = Query { since: Some(clock), ..Query::default() };
            let (answer, jobs) = test.query(query).await;
            let answer = answer.expect("the root is there");
            assert_eq!(changed_paths(&answer.changes), ["linked"]);
            clock = answer.clock;
            queries += 1;
            if jobs.contains(&CHECK) {
                advance(SECOND).await;
                settle().await;
                break;
            }
            assert_eq!(test.view().last_news_at(), settled, "a query is no news");
            advance(SECOND).await;
            settle().await;
        }
        assert!(queries >= 5, "{queries} queries didn't end the wait");
        assert!(test.view().last_news_at() > settled);
        let outcome = test.finish_jobs_during(waiter).await.0;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
    });
}

#[test]
fn another_change_ends_a_wait_and_comes_with_a_file_that_is_too_new_to_trust() {
    simulate(async {
        let mut test = TestRoot::synced(&doubtful_hard_link()).await;
        for name in ["a", "b"] {
            let wait = wait_from(&test.view(), Duration::ZERO, None);
            let waiter = test.ask_to_wait(wait, Checks::WhenDue);
            settle().await;
            test.apply(create(name));
            let query = Query { since: Some(wait.after), ..Query::default() };
            let (answer, _) = test.query(query).await;
            let mut paths = changed_paths(&answer.expect("the root is there").changes);
            paths.retain(|path| !path.is_empty());
            paths.sort_unstable();
            assert_eq!(paths, [name, "linked"]);
            assert_eq!(waiter.await.expect("no panic"), Ok(WaitOutcome::Changed));
        }
    });
}

#[test]
fn too_many_paths_to_look_at_again_lead_to_a_crawl_but_not_to_a_loss() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        test.apply(Op::Link("root/a".into(), "out/link".into()));
        test.apply(Op::AdvanceClock(HOUR));
        test.apply(Op::Write("out/link".into()));
        let before = test.view().clock();
        let a = RelPath::new(b"a").expect("valid");
        let gone =
            |index| RelPath::new(format!("gone{index}").as_bytes()).expect("valid");
        let paths = (0..=MAX_SUSPECTS).map(gone).collect();
        test.root.look_again(paths).await.expect("the root is watched");

        test.apply(remove_root());
        test.run_job(CRAWL).await;
        assert!(test.view().failing().is_some());
        test.apply(Op::Rename("moved".into(), "root".into()));
        let since = Query { since: Some(before), ..Query::default() };
        let (answer, jobs) = test.query(since).await;
        assert_eq!(jobs, [CRAWL]);
        let answer = answer.expect("the root is there");
        let Changes::Delta { changed, removed } = &answer.changes else {
            panic!("the old clock is still good: {answer:?}")
        };
        assert!(changed.iter().any(|file| file.path == a), "{changed:?}");
        assert_eq!(removed, &[]);
        assert_eq!(answer.events_lost_since, None);
        assert_eq!(test.view().last_loss(), None);
    });
}

// <llm-prose>
// With `pending_paths` at 1, the engine drops hints and records a loss if it gets more
// than one.
// </llm-prose>
#[test]
fn paths_to_look_at_again_are_no_hints() {
    const OPEN_ROOT: u64 = 3;
    simulate(async {
        let limits = Limits { pending_paths: Some(1), ..Limits::default() };
        let mut test = TestRoot::with_limits(&[create("a"), create("b")], limits);
        test.finish_first_syncs().await;
        test.apply(Op::Link("root/a".into(), "out/link".into()));
        test.apply(Op::AdvanceClock(HOUR));
        test.apply(Op::Write("out/link".into()));
        let before = test.view().clock();
        let paths = ["a", "b", "gone"]
            .map(|name| RelPath::new(name.as_bytes()).expect("the path is valid"));
        test.world.borrow_mut().fail_call(OPEN_ROOT, EIO);
        let looked = test.root.look_again(paths.to_vec()).await;
        looked.expect("the root is watched");
        test.run_job(EVENTS_ONLY).await;
        assert!(test.view().failing().is_some());

        let query = Query { since: Some(before), ..Query::default() };
        let (answer, jobs) = test.query(query).await;
        let changes = answer.expect("the root is there").changes;
        let Changes::Delta { .. } = changes else {
            panic!("the old clock is still good: {changes:?}")
        };
        assert_eq!(changed_paths(&changes), ["a"]);
        assert_eq!(jobs, [NORMAL]);
        assert_eq!(test.view().last_loss(), None);
        assert_eq!(test.started_jobs().await.len(), 0, "nothing is left to look at");
    });
}

#[test]
fn paths_to_look_at_again_add_up_while_syncs_fail() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let before = test.view().clock();
        test.apply(remove_root());
        for (batch, mode) in [EVENTS_ONLY, CRAWL].into_iter().enumerate() {
            let path = |index| {
                let name = format!("gone{batch}.{index}");
                RelPath::new(name.as_bytes()).expect("the path is valid")
            };
            let paths = (0..=MAX_SUSPECTS / 2).map(path).collect();
            test.root.look_again(paths).await.expect("the root is watched");
            test.run_job(mode).await;
        }
        test.apply(Op::Rename("moved".into(), "root".into()));
        let query = Query { since: Some(before), ..Query::default() };
        let (answer, jobs) = test.query(query).await;
        assert_eq!(jobs, [CRAWL]);
        let changes = answer.expect("the root is there").changes;
        let Changes::Delta { .. } = changes else {
            panic!("the old clock is still good: {changes:?}")
        };
        assert_eq!(test.view().last_loss(), None);
    });
}

#[test]
fn a_use_during_a_check_leads_to_another_check() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let check = next_check_job(&mut test, HOUR).await;
        let check = check.expect("the first use leads to a check");
        // <llm-prose>
        // This query must arrive after the running check started to mark the root as in
        // use for another check.
        // </llm-prose>
        advance(SECOND).await;
        let root = test.root.clone();
        let query = Query { max_age: Some(HOUR), ..Query::default() };
        root.query(query).await.expect("the last sync is recent enough");
        check.finish(Finish::Normally);
        assert!(next_check(&mut test, HOUR).await.is_some());
        assert!(next_check(&mut test, HOUR).await.is_none(), "nobody has asked since");
    });
}

// <llm-prose>
// With no journal and no event for the outside hard link, only a sync receiving `a` from
// `look_again` finds the change.
// </llm-prose>
#[test]
fn on_windows_paths_to_look_at_again_wait_for_a_sync_and_not_for_a_tick() {
    simulate(async {
        let setup = [create("a"), Op::Link("root/a".into(), "out/link".into())];
        for asks_during_the_tick in [true, false] {
            let test = WindowsRoot::synced_with(&setup, None).await;
            let before = test.view().clock();
            test.world.borrow_mut().apply(&Op::Write("out/link".into()));
            let a = RelPath::new(b"a").expect("path is valid");
            if asks_during_the_tick {
                test.hang().await;
            }
            let looked = test.root.look_again(vec![a.clone()]).await;
            looked.expect("the root is watched");
            test.go_on();
            let since = Query { since: Some(before), ..Query::default() };
            let answer = test.root.query(since).await.expect("the root is there");
            assert_eq!(changed_paths(&answer.changes), ["a"], "{asks_during_the_tick}");
        }
    });
}
