// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    CHECK, CRAWL, EVENTS, EVENTS_ONLY, Finish, HOUR, LONG_ENOUGH_TO_SETTLE, NORMAL,
    READ_EVENTS, SECOND, TestRoot, create, doubtful_hard_link, hard_link, next_check,
    next_check_job, settle, simulate, wait_from,
};
use crate::{
    actor::{
        Message,
        root_actor::{MAX_SUSPECTS, Suspects},
    },
    reasons::CrawlReason,
    runtime::now,
    schedule::{CHECK_INTERVAL, Checks},
    stats::CheckStatus,
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
    view::View,
};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::{
    task::JoinHandle,
    time::{advance, timeout},
};
use watchgoose_core::{
    path::RelPath,
    store::{Doubts, Tick},
};
use watchgoose_sim::{
    fs::{EIO, Op},
    world::Scheduled,
};

#[test]
fn a_job_that_waits_for_a_thread_doesnt_put_off_the_next_check() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let never = wait_from(&test.view(), Duration::MAX, None);
        let _waiter = test.ask_to_wait(never, Checks::WhenDue);
        let check = next_check_job(&mut test, HOUR).await;
        // <llm-prose>
        // Advancing an hour simulates waiting for a blocking thread. The pause before the
        // next background check depends on the sync's duration, not the job's.
        // </llm-prose>
        advance(HOUR).await;
        check.expect("somebody wants checks").finish(Finish::Normally);
        let rest = next_check(&mut test, HOUR).await.expect("somebody wants checks");
        assert!(
            (CHECK_INTERVAL..CHECK_INTERVAL + 5 * SECOND).contains(&rest),
            "{rest:?}"
        );
    });
}

// <llm-prose>
// Simulated syncs take no CPU time, so the pause between checks is always
// `CHECK_INTERVAL`, and `job_takes` simulates waiting for a thread.
// </llm-prose>
#[test]
fn queries_that_never_stop_dont_put_off_checks() {
    for job_takes in [SECOND / 10, 3 * SECOND, 60 * SECOND] {
        simulate(async {
            let mut test = TestRoot::synced(&hard_link()).await;
            let before = test.view().clock();
            let mut queries = Vec::new();
            let mut has_changed = false;
            let mut last_look = now();
            // <llm-prose>
            // Worst case: the check that missed the change, the pause, an already-running
            // job, a sync catching up with events, and the next check.
            // </llm-prose>
            let bound = job_takes + CHECK_INTERVAL + 3 * job_takes;
            loop {
                queries.retain(|query: &JoinHandle<_>| !query.is_finished());
                queries.push(test.ask_for_sync(QuerySync::Events, None));
                let job = test.started.recv().await.expect("the actor is running");
                queries.push(test.ask_for_sync(QuerySync::Events, None));
                settle().await;
                if job.mode == CHECK && !has_changed {
                    test.apply(Op::Write("out/link".into()));
                    has_changed = true;
                    last_look = now();
                }
                advance(job_takes).await;
                job.finish(Finish::Normally);
                settle().await;
                let waited = now() - last_look;
                assert!(waited <= bound, "a change has waited for {waited:?}");
                let view = test.view();
                let changes = view.changed_since(before, Doubts::Include);
                let mut changes = changes.expect("nothing is forgotten");
                if changes.any(|(path, _)| path.as_bytes() == b"linked") {
                    assert!(waited > job_takes, "the first check misses the change");
                    break;
                }
            }
        });
    }
}

fn linked_changed_at(view: &View) -> Tick {
    let linked = RelPath::new(b"linked").expect("path is valid");
    view.file(&linked).expect("the file is there").changed().tick
}

// <llm-prose>
// Writes through `out/link` generate no event, and the queries overlap so a job is always
// running when each write arrives.
// </llm-prose>
#[test]
fn queries_that_never_stop_find_every_earlier_change_without_events() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let _first = test.ask_for_sync(QuerySync::Normal, None);
        let mut running = test.next_job(NORMAL).await;
        let mut checks = 0;
        for _ in 0..50 {
            let before = test.view().clock().tick();
            test.apply(Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
            test.apply(Op::Write("out/link".into()));
            let query = test.ask_for_sync(QuerySync::Normal, None);
            settle().await;
            advance(SECOND).await;
            running.finish(Finish::Normally);
            settle().await;
            let job = test.started.recv().await.expect("the actor is running");
            checks += usize::from(job.mode == CHECK);
            let _next = test.ask_for_sync(QuerySync::Normal, None);
            settle().await;
            assert!(!query.is_finished(), "the job before the write doesn't count");
            job.finish(Finish::Normally);
            let view = query.await.expect("no panic").expect("the root is there");
            assert!(linked_changed_at(&view) > before);
            running = test.started.recv().await.expect("the actor is running");
            checks += usize::from(running.mode == CHECK);
        }
        assert!(checks > 0, "queries don't put off checks");
    });
}

#[test]
fn a_query_after_a_failed_sync_finds_a_change_without_an_event() {
    const OPEN_ROOT: u64 = 3;
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let before = test.view().clock().tick();
        test.world.borrow_mut().fail_call(OPEN_ROOT, EIO);
        test.sync(QuerySync::Normal).await.expect_err("the root can't be opened");
        test.world.borrow_mut().clear_faults();
        test.apply(Op::Write("out/link".into()));
        let view = test.sync(QuerySync::Normal).await.expect("the root is there");
        assert_eq!(view.crawl(), None);
        assert!(linked_changed_at(&view) > before);
    });
}

#[test]
fn a_query_that_looks_at_uncovered_paths_is_no_check() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let root = test.root.clone();
        let checks = async || {
            let stats = root.ask(Message::Stats).await.expect("the root is watched");
            stats.checks
        };
        let started = async || {
            let last = checks().await.last.expect("the tree has been read");
            now() - last.started_ago
        };
        let before = started().await;
        advance(SECOND).await;
        test.sync(QuerySync::Normal).await.expect("the root is there");
        assert_eq!(started().await, before);
    });
}

#[test]
fn a_crawl_that_replaces_a_check_answers_everyone() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        advance(CHECK_INTERVAL).await;
        let catch_up = test.next_job(EVENTS).await;
        let crawl = test.ask_for_sync(QuerySync::Crawl, None);
        let gone =
            |index| RelPath::new(format!("gone{index}").as_bytes()).expect("valid");
        let paths = (0..=MAX_SUSPECTS).map(gone).collect();
        test.root.look_again(paths).await.expect("the root is watched");
        catch_up.finish(Finish::Normally);
        test.run_job(CRAWL).await;
        assert!(crawl.is_finished());
    });
}

#[test]
fn a_check_after_lost_events_answers_a_crawl() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let wait = wait_from(&test.view(), HOUR, None);
        let _waiter = test.ask_to_wait(wait, Checks::WhenDue);
        settle().await;
        test.apply(create("b"));
        test.world.borrow_mut().fail_call(READ_EVENTS, EIO);
        advance(SECOND).await;
        let running = test.next_job(EVENTS_ONLY).await;
        let crawl = test.ask_for_sync(QuerySync::Crawl, None);
        settle().await;
        running.finish(Finish::Normally);
        test.run_job(CHECK).await;
        assert!(crawl.is_finished());
    });
}

#[test]
fn a_crawl_that_has_to_wait_for_a_check_still_runs() {
    simulate(async {
        let mut test = TestRoot::synced(&doubtful_hard_link()).await;
        test.sync(QuerySync::Normal).await.expect("the root is there");
        advance(CHECK_INTERVAL).await;
        let catch_up = test.next_job(EVENTS).await;
        let crawl = test.ask_for_sync(QuerySync::Crawl, None);
        settle().await;
        catch_up.finish(Finish::Normally);
        test.next_job(CHECK).await.finish(Finish::Normally);
        test.next_job(CRAWL).await.finish(Finish::Normally);
        let view = crawl.await.expect("no panic").expect("the root is there");
        assert_eq!(view.crawl(), Some(CrawlReason::Requested));
    });
}

#[test]
fn a_doubt_about_a_file_that_is_covered_now_still_leads_to_a_check() {
    simulate(async {
        let setup = [
            Op::AdvanceClock(HOUR),
            Op::Mkdir("root/d".into()),
            create("d/file"),
            Op::TurnBackClock(HOUR),
        ];
        let mut test = TestRoot::new(&setup);
        test.world.borrow_mut().inotify.watch_limit = 1;
        test.finish_first_syncs().await;
        let before = test.view();
        assert!(!before.uncovered().is_empty());
        test.world.borrow_mut().inotify.watch_limit = usize::MAX;
        test.sync(QuerySync::Normal).await.expect("the root is there");
        assert!(test.view().uncovered().is_empty());
        let file = RelPath::new(b"d/file").expect("path is valid");
        let known = before.clock().tick();
        let is_news = |view: &View| {
            view.file(&file).expect("the file is there").is_news_since(known)
        };
        assert!(!is_news(&test.view()));

        let wait = wait_from(&test.view(), Duration::ZERO, None);
        let waiter = test.ask_to_wait(wait, Checks::WhenDue);
        let (outcome, jobs) = test.finish_jobs_during(waiter).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
        assert_eq!(jobs.last(), Some(&CHECK));
        assert!(is_news(&test.view()));
    });
}

#[test]
fn a_query_shares_a_check_that_is_due() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        advance(CHECK_INTERVAL).await;
        let catch_up = test.next_job(EVENTS).await;
        let query = test.ask_for_sync(QuerySync::Events, None);
        settle().await;
        catch_up.finish(Finish::Normally);
        test.next_job(CHECK).await.finish(Finish::Normally);
        let view = query.await.expect("no panic").expect("the root is there");
        assert!(Arc::ptr_eq(&view, &test.view()));
        assert_eq!(test.started_jobs().await.len(), 0);
    });
}

#[test]
fn the_status_says_when_checks_run() {
    simulate(async {
        let mut test = TestRoot::new(&hard_link());
        let started = now();
        let first = test.next_job(EVENTS_ONLY).await;
        let stats = test.root.ask(Message::Stats).await.expect("the root is watched");
        assert_eq!(
            stats.checks,
            CheckStatus { last: None, next_due_in: None, pause: CHECK_INTERVAL }
        );
        advance(SECOND).await;
        first.finish(Finish::Normally);
        settle().await;
        let read = (started, now());
        let root = test.root.clone();
        let status = async || {
            let stats = root.ask(Message::Stats).await.expect("the root is watched");
            let CheckStatus { last, next_due_in, pause } = stats.checks;
            assert_eq!(pause, CHECK_INTERVAL);
            let last = last.expect("the tree has been read");
            let ended = (now() - last.started_ago, now() - last.ended_ago);
            (ended, next_due_in.map(|due| now() + due))
        };
        assert_eq!(status().await, (read, None), "nobody uses the root");

        test.sync(QuerySync::Events).await.expect("the root is there");
        let due = read.1 + CHECK_INTERVAL;
        assert_eq!(status().await, (read, Some(due)));
        test.next_job(EVENTS).await.finish(Finish::Normally);
        let check = test.next_job(CHECK).await;
        advance(SECOND).await;
        assert_eq!(status().await, (read, Some(now())), "the check is running");
        check.finish(Finish::Normally);
        settle().await;
        assert_eq!(status().await, ((due, due + SECOND), None));
    });
}

// <llm-prose>
// The next sync after the failed one must count as the first crawl, or checks would never
// run.
// </llm-prose>
#[test]
fn checks_run_after_a_first_sync_that_failed_halfway() {
    let mut has_seen_part_of_a_tree = false;
    for removed_after in 0..16 {
        for failing_call in 1..32 {
            has_seen_part_of_a_tree |= simulate(async {
                let [file, link] = hard_link();
                let mut test = TestRoot::new(&[create("temporary"), file, link]);
                let remove = Op::Remove("root/temporary".into());
                {
                    let mut world = test.world.borrow_mut();
                    world.schedule(vec![Scheduled::new(removed_after, remove)]);
                    world.fail_call(failing_call, EIO);
                }
                test.run_job(EVENTS_ONLY).await;
                test.world.borrow_mut().clear_faults();
                let view = test.view();
                if view.failing().is_none() || view.path_count() == 0 {
                    return false;
                }
                test.run_job(EVENTS_ONLY).await;
                let never = wait_from(&test.view(), Duration::MAX, None);
                let _waiter = test.ask_to_wait(never, Checks::WhenDue);
                let check = timeout(HOUR, next_check(&mut test, HOUR)).await;
                assert!(check.expect("a check runs").is_some());
                true
            });
        }
    }
    assert!(has_seen_part_of_a_tree);
}

#[test]
fn a_wait_that_is_over_leads_to_no_check() {
    simulate(async {
        let mut test = TestRoot::new(&hard_link());
        test.run_job(EVENTS_ONLY).await;
        let over = wait_from(&test.view(), Duration::ZERO, Some(Duration::ZERO));
        let outcome = test.ask_to_wait(over, Checks::WhenDue).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::TimedOut));
        let abandoned = wait_from(&test.view(), Duration::ZERO, None);
        let abandoned = test.ask_to_wait(abandoned, Checks::WhenDue);
        settle().await;
        abandoned.abort();
        advance(HOUR).await;
        let jobs = test.started_jobs().await;
        assert_eq!(jobs.len(), 0, "nobody is left");
    });
}

#[test]
fn a_caller_that_waits_hears_about_a_path_that_is_looked_at_again() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a"), create("b")]).await;
        test.apply(Op::Link("root/a".into(), "out/link".into()));
        test.apply(Op::AdvanceClock(HOUR));
        test.apply(Op::Write("out/link".into()));
        let before = test.view().clock();
        let waiter = test
            .ask_to_wait(wait_from(&test.view(), Duration::ZERO, None), Checks::Never);
        assert_eq!(test.started_jobs().await.len(), 0, "no event names the file");
        let paths = ["a", "b"].map(|name| RelPath::new(name.as_bytes()).expect("valid"));
        let looked = test.root.look_again(paths.to_vec()).await;
        looked.expect("the root is watched");
        let (outcome, jobs) = test.finish_jobs_during(waiter).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
        assert_eq!(jobs, [EVENTS_ONLY]);
        let view = test.view();
        let changed = view.changed_since(before, Doubts::Include);
        let changed = changed.expect("nothing is forgotten").map(|(path, _)| path);
        let changed: Vec<RelPath> = changed.collect();
        assert_eq!(changed, paths[..1], "nothing has changed `b`");
    });
}

#[test]
fn the_same_path_waits_for_a_sync_only_once() {
    let paths = |range: std::ops::RangeInclusive<usize>| -> BTreeSet<RelPath> {
        let path = |index| RelPath::new(format!("f{index}").as_bytes()).expect("valid");
        range.map(path).collect()
    };
    let mut suspects = Suspects::default();
    assert!(suspects.are_none());
    for _ in 0..3 {
        suspects.add(Suspects::Paths(paths(1..=MAX_SUSPECTS)));
    }
    assert_eq!(suspects, Suspects::Paths(paths(1..=MAX_SUSPECTS)));
    suspects.add(Suspects::Paths(paths(0..=0)));
    assert_eq!(suspects, Suspects::TooMany);
    suspects.add(Suspects::Paths(paths(0..=0)));
    assert_eq!(suspects, Suspects::TooMany);
    assert!(!suspects.are_none());
}

#[test]
fn only_a_caller_that_needs_checks_gets_them() {
    simulate(async {
        let mut test = TestRoot::new(&hard_link());
        test.run_job(EVENTS_ONLY).await;
        let never = wait_from(&test.view(), Duration::MAX, Some(3 * CHECK_INTERVAL));
        let without = test.ask_to_wait(never, Checks::Never);
        let (outcome, jobs) = test.finish_jobs_during(without).await;
        assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::TimedOut));
        assert_eq!(jobs, [], "nothing wakes the task");

        let _without = test.ask_to_wait(Wait { timeout: None, ..never }, Checks::Never);
        let _with = test.ask_to_wait(Wait { timeout: None, ..never }, Checks::WhenDue);
        for _ in 0..3 {
            let rest = next_check(&mut test, HOUR).await.expect("somebody wants checks");
            assert!(rest < 2 * CHECK_INTERVAL, "{rest:?}");
        }
    });
}

#[test]
fn a_caller_that_always_finds_a_change_gets_checks() {
    simulate(async {
        let mut test = TestRoot::new(&hard_link());
        test.run_job(EVENTS_ONLY).await;
        let after = test.view().clock_at(Tick(0));
        let wait = Wait { after, settle: Duration::ZERO, timeout: None };
        for (checks, is_checked) in [(Checks::Never, false), (Checks::WhenDue, true)] {
            let outcome = test.ask_to_wait(wait, checks).await;
            assert_eq!(outcome.expect("no panic"), Ok(WaitOutcome::Changed));
            let check = next_check(&mut test, HOUR).await;
            assert_eq!(check.is_some(), is_checked, "{checks:?}");
        }
    });
}
