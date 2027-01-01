// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    CRAWL, EVENTS, EVENTS_ONLY, Finish, TestRoot, contents, create, remove_root, settle,
    simulate, wait_from,
};
use crate::{
    error::Error, runtime::now, schedule::Checks, sync::SyncMode as QuerySync,
    view::Failing,
};
use std::{sync::Arc, time::Duration};
use tokio::task::spawn_local;
use watchgoose_sim::fs::{ENOENT, Op};

#[test]
fn the_view_says_since_when_syncs_have_been_failing() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        for _ in 0..2 {
            assert_eq!(test.view().failing(), None);
            test.apply(remove_root());
            let running = test.ask_for_sync(QuerySync::Events, None);
            test.next_job(EVENTS).await.finish(Finish::Normally);
            running.await.expect("no panic").expect_err("the root is gone");
            let failing = Some(Failing { since: now(), error: ENOENT });
            for _ in 0..3 {
                assert_eq!(test.view().failing(), failing);
                test.run_job(EVENTS_ONLY).await;
                let root = test.root.clone();
                let forget = root.forget_deleted(Duration::ZERO);
                let (forgotten, jobs) = test.finish_jobs_during(forget).await;
                forgotten.expect("the root is watched");
                assert_eq!(jobs, [None]);
            }
            assert_eq!(test.view().failing(), failing);
            test.apply(Op::Rename("moved".into(), "root".into()));
            test.run_job(EVENTS_ONLY).await;
        }
    });
}

#[test]
fn a_watch_that_is_ending_is_over_for_everyone() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let known = test.view();
        let covered = test.ask_for_sync(QuerySync::Crawl, None);
        let running = test.next_job(CRAWL).await;
        let later = test.ask_for_sync(QuerySync::Events, None);
        let waiter =
            test.ask_to_wait(wait_from(&known, Duration::MAX, None), Checks::WhenDue);
        let root = test.root.clone();
        let forgetting =
            spawn_local(async move { root.forget_deleted(Duration::ZERO).await });
        settle().await;
        let root = test.root.clone();
        let closed = spawn_local(async move { root.closed().await });
        test.unwatch();
        for sync in [covered, later] {
            assert_eq!(sync.await.expect("no panic").err(), Some(test.not_watched()));
        }
        assert_eq!(waiter.await.expect("no panic"), Err(test.not_watched()));
        assert_eq!(forgetting.await.expect("no panic"), Err(test.not_watched()));
        for sync in [QuerySync::Events, QuerySync::None] {
            let answer = test.root.sync(sync, None).await;
            assert_eq!(answer.err(), Some(test.not_watched()));
        }
        assert!(Arc::ptr_eq(&test.view(), &known), "the last snapshot stays");
        settle().await;
        assert!(!closed.is_finished(), "the sync still has the engine");
        running.finish(Finish::Normally);
        closed.await.expect("no panic");
    });
}

#[test]
fn a_root_without_the_roots_task_has_stopped() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let known = test.view();
        let waiter =
            test.ask_to_wait(wait_from(&known, Duration::MAX, None), Checks::WhenDue);
        settle().await;
        test.stop = None;
        assert_eq!(waiter.await.expect("no panic"), Err(Error::GanderStopped));
        let sync = test.root.sync(QuerySync::Normal, None).await;
        assert_eq!(sync.err(), Some(Error::GanderStopped));
        assert!(Arc::ptr_eq(&test.view(), &known), "the last snapshot stays");
    });
}

#[test]
fn nobody_sees_the_view_of_a_sync_that_crashed() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let snapshot = test.view();
        let before = contents(&snapshot);
        test.apply(create("b"));
        let covered = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        let later = test.ask_for_sync(QuerySync::Events, None);
        let waiter =
            test.ask_to_wait(wait_from(&snapshot, Duration::MAX, None), Checks::WhenDue);
        settle().await;
        running.finish(Finish::WithPanic);
        for sync in [covered, later] {
            assert_eq!(sync.await.expect("no panic").err(), Some(test.crashed()));
        }
        assert_eq!(waiter.await.expect("no panic"), Err(test.crashed()));
        assert_eq!(test.root.view().err(), Some(test.crashed()));
        let without_sync = test.root.sync(QuerySync::None, None).await;
        assert_eq!(without_sync.err(), Some(test.crashed()));
        assert_eq!(contents(&snapshot), before);
    });
}

// <llm-prose>
// A barrier drains events from the kernel. If the job then panics or is canceled, those
// events are lost with its result, so the watch must end.
// </llm-prose>
#[test]
fn a_job_that_panics_after_its_barrier_ends_the_root() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        test.apply(create("b"));
        let sync = test.ask_for_sync(QuerySync::Events, None);
        test.next_job(EVENTS).await.finish(Finish::WithPanic);
        assert_eq!(sync.await.expect("no panic").err(), Some(test.crashed()));
        assert!(!test.root.is_watching());
        let again = test.ask_for_sync(QuerySync::Events, None);
        assert_eq!(again.await.expect("no panic").err(), Some(test.crashed()));
        assert!(test.started_jobs().await.is_empty(), "the engine never runs again");
    });
}

#[test]
fn a_job_that_is_cancelled_after_its_barrier_ends_the_root() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        test.apply(create("b"));
        let sync = test.ask_for_sync(QuerySync::Events, None);
        test.next_job(EVENTS).await.cancel().await;
        assert_eq!(sync.await.expect("no panic").err(), Some(Error::GanderStopped));
        assert!(!test.root.is_watching());
        let again = test.ask_for_sync(QuerySync::Events, None);
        assert_eq!(again.await.expect("no panic").err(), Some(Error::GanderStopped));
        assert!(test.started_jobs().await.is_empty(), "the engine never runs again");
    });
}

#[test]
fn a_panic_in_the_actor_is_a_crash() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let waiter =
            test.ask_to_wait(wait_from(&test.view(), Duration::MAX, None), Checks::Never);
        settle().await;
        // <llm-prose>
        // Closing and draining `test.started` makes `start_job` panic inside the root's
        // task on the next job.
        // </llm-prose>
        test.started.close();
        while test.started.recv().await.is_some() {}
        let sync = test.ask_for_sync(QuerySync::Events, None);
        assert_eq!(sync.await.expect("no panic").err(), Some(test.crashed()));
        assert_eq!(waiter.await.expect("no panic"), Err(test.crashed()));
        assert!(!test.root.is_watching());
    });
}
