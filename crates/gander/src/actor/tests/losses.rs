// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    CHECK, COUNT_EVENTS, EVENTS_ONLY, Finish, HOUR, READ_EVENTS, SECOND, TestRoot,
    create, exists, settle, simulate, wait_from,
};
use crate::{
    actor::Message,
    reasons::{CrawlReason, LossReason},
    runtime::now,
    schedule::Checks,
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
    view::Loss,
};
use std::time::Duration;
use tokio::time::{advance, timeout};
use watchgoose_core::engine::Limits;
use watchgoose_sim::fs::{EIO, ENOENT, Op};

#[test]
fn whoever_waits_gets_a_crawl_as_soon_as_events_are_lost() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        for name in ["lost", "lost later"] {
            let wait = wait_from(&test.view(), Duration::ZERO, None);
            let waiter = test.ask_to_wait(wait, Checks::WhenDue);
            for job in test.started_jobs().await {
                job.finish(Finish::Normally);
            }
            settle().await;
            test.apply(create(name));
            test.world.borrow_mut().fail_call(READ_EVENTS, EIO);
            test.next_job(EVENTS_ONLY).await.finish(Finish::Normally);
            let noticed = now();
            let check = test.next_job(CHECK).await;
            assert_eq!(now(), noticed, "the check doesn't wait");
            assert!(test.view().events_lost_since().is_some());
            settle().await;
            assert!(!waiter.is_finished(), "{name}");
            check.finish(Finish::Normally);
            assert_eq!(waiter.await.expect("no panic"), Ok(WaitOutcome::Changed));
            assert_eq!(test.view().events_lost_since(), None);
            assert!(exists(&test.view(), name));
            advance(HOUR).await;
        }
    });
}

async fn lose_an_event_after_a_change(test: &mut TestRoot) -> Wait {
    let wait = wait_from(&test.view(), Duration::ZERO, None);
    test.apply(create("found"));
    test.sync(QuerySync::Events).await.expect("the root is there");
    let elsewhere = wait_from(&test.view(), Duration::ZERO, None);
    let without_checks = test.ask_to_wait(elsewhere, Checks::Never);
    let with_checks = test.ask_to_wait(elsewhere, Checks::WhenDue);
    test.apply(create("d/lost"));
    settle().await;
    test.world.borrow_mut().fail_call(READ_EVENTS, EIO);
    let job = test.next_job(EVENTS_ONLY).await;
    with_checks.abort();
    job.finish(Finish::Normally);
    let outcome = without_checks.await.expect("no panic");
    assert_eq!(outcome, Ok(WaitOutcome::Changed), "the loss is news");
    assert!(test.view().events_lost_since().is_some());
    assert!(!exists(&test.view(), "d/lost"));
    wait
}

#[test]
fn nobody_hears_about_a_change_before_lost_events_are_made_up_for() {
    simulate(async {
        let mut test = TestRoot::synced(&[Op::Mkdir("root/d".into())]).await;
        let wait = lose_an_event_after_a_change(&mut test).await;
        let without_checks = test.ask_to_wait(wait, Checks::Never);
        assert_eq!(without_checks.await.expect("no panic"), Ok(WaitOutcome::Changed));

        let waiter = test.ask_to_wait(wait, Checks::WhenDue);
        let limited = Wait { timeout: Some(SECOND), ..wait };
        let limited = test.ask_to_wait(limited, Checks::WhenDue);
        let check = test.next_job(CHECK).await;
        assert_eq!(limited.await.expect("no panic"), Ok(WaitOutcome::TimedOut));
        assert!(!waiter.is_finished());
        check.finish(Finish::Normally);
        assert_eq!(waiter.await.expect("no panic"), Ok(WaitOutcome::Changed));
        assert!(exists(&test.view(), "d/lost"));
    });
}

// <llm-prose>
// With `paths_between_events: 1`, some failed calls hit event reads during the background
// check.
// </llm-prose>
#[test]
fn losses_during_every_check_dont_silence_a_waiter() {
    simulate(async {
        let mut has_lost_events_again = false;
        for failing_call in READ_EVENTS..40 {
            let limits = Limits { paths_between_events: 1, ..Limits::default() };
            let setup = [Op::Mkdir("root/d".into())];
            let mut test = TestRoot::with_limits(&setup, limits);
            test.finish_first_syncs().await;
            let wait = lose_an_event_after_a_change(&mut test).await;
            test.apply(create("d/also lost"));
            test.world.borrow_mut().fail_call(failing_call, EIO);
            let waits = [wait, wait_from(&test.view(), HOUR, None)];
            let waiters = waits.map(|wait| {
                test.ask_to_wait(Wait { settle: HOUR, ..wait }, Checks::WhenDue)
            });
            test.run_job(CHECK).await;
            if test.view().events_lost_since().is_some()
                && test.view().failing().is_none()
            {
                has_lost_events_again = true;
                for waiter in waiters {
                    let outcome = timeout(SECOND, waiter).await;
                    let outcome = outcome.expect("the loss doesn't have to settle");
                    assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
                }
                let stats = test.root.ask(Message::Stats).await;
                assert_eq!(stats.expect("the root is watched").losses, 2);
            }
        }
        assert!(has_lost_events_again);
    });
}

// <llm-prose>
// The engine remembers only the greatest error, and `EIO` is greater than `ENOENT`. The
// crawl resolves the first `EIO`, leaving only `ENOENT`, so the second `EIO` is news.
// </llm-prose>
#[test]
fn a_loss_counts_again_after_a_crawl_that_lost_events_itself() {
    const COUNT_EVENTS_DURING_CRAWL: u64 = 14;
    simulate(async {
        let limits = Limits { paths_between_events: 1, ..Limits::default() };
        let mut test = TestRoot::with_limits(&[create("a")], limits);
        test.finish_first_syncs().await;
        {
            let mut world = test.world.borrow_mut();
            world.fail_call(COUNT_EVENTS, EIO);
            world.fail_call(COUNT_EVENTS_DURING_CRAWL, ENOENT);
        }
        test.sync(QuerySync::Events).await.expect("the root is there");
        let view = test.view();
        let reason = LossReason::SystemCall(EIO);
        assert_eq!(view.crawl(), Some(CrawlReason::EventsLost(reason.clone())));
        let during_crawl =
            Loss { reason: LossReason::SystemCall(ENOENT), noticed: view.clock() };
        assert_eq!(view.events_lost_since(), Some(view.clock()));
        assert_eq!(view.last_loss(), Some(during_crawl));

        let waiter = test.ask_to_wait(wait_from(&view, HOUR, None), Checks::WhenDue);
        settle().await;
        test.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
        test.next_job(EVENTS_ONLY).await.finish(Finish::Normally);
        let outcome = timeout(SECOND, waiter).await;
        let outcome = outcome.expect("the loss doesn't have to settle");
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
        let loss = test.view().last_loss();
        assert_eq!(loss, Some(Loss { reason, noticed: test.view().clock() }));
    });
}

#[test]
fn a_loss_counts_from_the_last_sync_and_not_from_when_deletions_were_forgotten() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let complete_until = test.view().clock();
        test.apply(create("lost"));
        let root = test.root.clone();
        let forgetting = root.forget_deleted(Duration::ZERO);
        let (forgotten, jobs) = test.finish_jobs_during(forgetting).await;
        assert_eq!((forgotten, jobs.as_slice()), (Ok(()), [None].as_slice()));
        assert!(test.view().clock() > complete_until);
        let wait = wait_from(&test.view(), Duration::ZERO, None);
        let _waiter = test.ask_to_wait(wait, Checks::WhenDue);
        settle().await;
        test.world.borrow_mut().fail_call(READ_EVENTS, EIO);
        test.run_job(EVENTS_ONLY).await;
        assert_eq!(test.view().events_lost_since(), Some(complete_until));
    });
}

#[test]
fn a_loss_that_a_failed_sync_finds_ends_a_later_wait() {
    simulate(async {
        const OPEN_ROOT: u64 = 3;
        let mut test = TestRoot::synced(&[create("a")]).await;
        let wait = wait_from(&test.view(), Duration::ZERO, Some(Duration::ZERO));
        test.world.borrow_mut().fail_call(COUNT_EVENTS, EIO);
        test.world.borrow_mut().fail_call(OPEN_ROOT, EIO);
        test.sync(QuerySync::Events).await.expect_err("the root can't be opened");
        test.run_job(EVENTS_ONLY).await;
        let view = test.view();
        assert!(view.failing().is_none() && view.events_lost_since().is_some());
        assert_eq!(test.root.wait(wait, Checks::Never).await, Ok(WaitOutcome::Changed));
    });
}
