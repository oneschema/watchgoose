// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    CRAWL, EVENTS, EVENTS_ONLY, Finish, SECOND, TestRoot, create, remove_root, settle,
    simulate, wait_from,
};
use crate::{
    actor::{Message, Waiter},
    runtime::now,
    schedule::Checks,
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
};
use std::time::Duration;
use tokio::time::advance;
use watchgoose_sim::fs::Op;

#[test]
fn a_wait_is_about_the_time_when_it_was_asked_for() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let wait = wait_from(&test.view(), SECOND, Some(SECOND));
        let too_early = test.ask_to_wait(wait, Checks::Never);
        settle().await;
        advance(Duration::from_millis(1)).await;
        test.apply(create("b"));
        test.sync(QuerySync::Events).await.expect("the root is there");
        let changed = now();
        let in_time = test.ask_to_wait(wait, Checks::Never);
        let (outcome, _) = test.finish_jobs_during(too_early).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::TimedOut));
        assert!(now() < changed + SECOND, "the deadline comes first");
        let (outcome, _) = test.finish_jobs_during(in_time).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
        assert_eq!(now(), changed + SECOND);
    });
}

#[test]
fn a_change_that_is_found_after_the_deadline_doesnt_count() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let wait = wait_from(&test.view(), Duration::ZERO, Some(SECOND));
        let deadline = now() + SECOND;
        test.apply(create("b"));
        let sync = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        settle().await;
        advance(2 * SECOND).await;
        running.finish(Finish::Normally);
        sync.await.expect("no panic").expect("the root is there");
        assert!(test.view().last_change() > wait.after.tick());
        let Wait { after, settle, .. } = wait;
        let deadline = Some(deadline);
        let checks = Checks::Never;
        // <llm-prose>
        // `RootHandle::wait` counts its timeout from now, so we send `Message::Wait`
        // directly to use a deadline from before the change.
        // </llm-prose>
        let late = test.root.ask(|reply| {
            Message::Wait(Waiter { after, settle, checks, deadline, reply })
        });
        assert_eq!(late.await, Ok(Ok(WaitOutcome::TimedOut)));

        let known = Wait { timeout: Some(Duration::ZERO), ..wait };
        let known = test.root.wait(known, checks).await;
        assert_eq!(known, Ok(WaitOutcome::Changed));
    });
}

#[test]
fn a_wait_ends_at_its_deadline_while_a_sync_runs() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let _sync = test.ask_for_sync(QuerySync::Crawl, None);
        let _running = test.next_job(CRAWL).await;
        let start = now();
        let wait = wait_from(&test.view(), Duration::ZERO, Some(SECOND));
        assert_eq!(
            test.root.wait(wait, Checks::WhenDue).await,
            Ok(WaitOutcome::TimedOut)
        );
        assert_eq!(now() - start, SECOND);
    });
}

#[test]
fn a_failed_sync_ends_waits_and_is_retried_after_a_second() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let never = wait_from(&test.view(), Duration::MAX, None);
        let waiter = test.ask_to_wait(never, Checks::WhenDue);
        settle().await;
        test.apply(remove_root());
        assert_eq!(test.sync(QuerySync::Events).await.err(), Some(test.missing()));
        let failed = now();
        assert_eq!(waiter.await.expect("no panic"), Err(test.missing()));
        test.apply(Op::Rename("moved".into(), "root".into()));
        test.next_job(EVENTS_ONLY).await.finish(Finish::Normally);
        assert_eq!(now() - failed, SECOND);
        settle().await;
        let wait = wait_from(&test.view(), Duration::MAX, Some(Duration::ZERO));
        assert_eq!(test.root.wait(wait, Checks::Never).await, Ok(WaitOutcome::TimedOut));
    });
}
