// SPDX-License-Identifier: MPL-2.0

use super::{
    helpers::{
        CHECK, SECOND, TestRoot, create, doubtful_hard_link, hard_link, millis, scale,
        settle, simulate,
    },
    queries::changed_paths,
};
use crate::{
    error::Error,
    filter::Filter,
    query::{Query, QueryResult},
    root::RootHandle,
    runtime::now,
    schedule::{CHECK_INTERVAL, Checks},
    subscription::{Progress, Source},
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
};
use hegel::{TestCase, generators as gs};
use std::time::Duration;
use tokio::time::advance;
use watchgoose_core::{
    engine::SyncMode,
    path::RelPath,
    store::{Doubts, Tick},
};
use watchgoose_sim::fs::{EIO, Op};

impl Source for &RootHandle {
    async fn search(
        &mut self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        (**self).query_with(query, doubts).await
    }

    async fn wait(&mut self, wait: Wait) -> Result<WaitOutcome, Error> {
        (**self).wait(wait, Checks::WhenDue).await
    }
}

struct Subscribed {
    test: TestRoot,
    progress: Progress,
    last_report: Tick,
}

impl Subscribed {
    async fn new(setup: &[Op]) -> Self {
        let mut test = TestRoot::synced(setup).await;
        let filter = Filter::Glob("linked".to_owned());
        let query = Query { filter, ..Query::default() };
        let mut progress = Progress::new(query, Duration::ZERO);
        let root = test.root.clone();
        let (first, _) = test.finish_jobs_during(progress.next_before(&root, None)).await;
        let first = first.expect("the root is there").expect("there is no deadline");
        assert_eq!(changed_paths(&first.changes), ["linked"]);
        Self { test, progress, last_report: first.clock.tick() }
    }

    async fn with_old_doubt() -> Self {
        let mut subscribed = Self::new(&hard_link()).await;
        subscribed.test.apply(write_linked());
        assert!(subscribed.reports_events().await);
        subscribed.elapse(3 * SECOND).await;
        subscribed.query().await;
        assert!(subscribed.has_doubt());
        subscribed
    }

    async fn report_within(
        &mut self,
        time: Duration,
    ) -> (Result<bool, Error>, Vec<Option<SyncMode>>) {
        let start = now();
        let root = self.test.root.clone();
        let next = self.progress.next_before(&root, Some(start + time));
        let (report, jobs) = self.test.finish_jobs_during(next).await;
        settle().await;
        self.test.apply(Op::AdvanceClock(now() - start));
        if let Ok(Some(report)) = &report {
            assert_eq!(changed_paths(&report.changes), ["linked"]);
            self.last_report = report.clock.tick();
        }
        (report.map(|report| report.is_some()), jobs)
    }

    async fn reports_events(&mut self) -> bool {
        self.test.sync(QuerySync::Events).await.expect("the root is there");
        self.report_within(Duration::ZERO).await.0.expect("the root is there")
    }

    // <llm-prose>
    // `settle` lets the root's task publish what a job such as a background check found.
    // </llm-prose>
    async fn query(&mut self) {
        self.test.sync(QuerySync::Normal).await.expect("the root is there");
        settle().await;
    }

    async fn elapse(&mut self, time: Duration) {
        advance(time).await;
        self.test.apply(Op::AdvanceClock(time));
    }

    fn has_doubt(&self) -> bool {
        self.test.view().store.has_doubts()
    }

    fn news(&self) -> News {
        let linked = RelPath::new(b"linked").expect("path is valid");
        let view = self.test.view();
        let file = view.file(&linked).expect("the file is there");
        if file.is_news_since(self.last_report) {
            News::Change
        } else if file.has_doubt() {
            News::Doubt
        } else {
            News::Nothing
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum News {
    Nothing,
    Doubt,
    Change,
}

fn write_linked() -> Op {
    Op::Write("root/linked".into())
}

// <llm-prose>
// More reports would make a trigger whose command runs a query keep starting itself.
// </llm-prose>
#[test]
fn one_save_leads_to_two_reports_although_each_one_leads_to_queries() {
    simulate(async {
        let mut subscribed = Subscribed::new(&hard_link()).await;
        subscribed.test.apply(write_linked());
        let saved = now();
        let mut reports = Vec::new();
        let rounds = (3 * CHECK_INTERVAL).as_millis() / 100;
        for index in 0..rounds {
            let (report, _) = subscribed.report_within(Duration::from_millis(100)).await;
            if report.expect("the root is there") {
                reports.push(now() - saved);
            }
            subscribed.query().await;
            subscribed.test.apply(create(&format!("log{index}")));
            subscribed.query().await;
        }
        assert_eq!(reports.len(), 2, "{reports:?}");
        assert!(reports[0] <= SECOND, "{reports:?}");
        assert!(reports[1] <= CHECK_INTERVAL + 2 * SECOND, "{reports:?}");
    });
}

#[test]
fn one_save_leads_to_two_reports_although_queries_read_the_whole_tree() {
    simulate(async {
        let mut subscribed = Subscribed::new(&[create("linked")]).await;
        subscribed.elapse(3 * SECOND).await;
        subscribed.test.apply(write_linked());
        let mut reports = 0;
        for _ in 0..6 * CHECK_INTERVAL.as_secs() {
            let (report, _) = subscribed.report_within(SECOND).await;
            if report.expect("the root is there") {
                reports += 1;
                subscribed.test.sync(QuerySync::Crawl).await.expect("the root is there");
                settle().await;
            }
        }
        assert_eq!(reports, 2);
    });
}

#[test]
fn a_doubt_does_not_hide_a_change_that_came_before_it() {
    simulate(async {
        let mut subscribed = Subscribed::new(&hard_link()).await;
        subscribed.test.apply(write_linked());
        let before = subscribed.test.view().last_change();
        subscribed.query().await;
        let saved = subscribed.test.view().last_change();
        subscribed.query().await;
        let doubted = subscribed.test.view().last_change();
        assert!(before < saved && saved < doubted);
        assert!(subscribed.reports_events().await);
        assert!(!subscribed.reports_events().await, "the doubt was in the same report");
    });
}

#[test]
fn a_query_from_a_subscriptions_clock_has_the_doubts_that_it_left_out() {
    simulate(async {
        let mut test = TestRoot::synced(&hard_link()).await;
        let mut progress = Progress::new(Query::default(), Duration::ZERO);
        let root = test.root.clone();
        let mut next = async |test: &mut TestRoot| {
            let next = progress.next_before(&root, None);
            let (report, _) = test.finish_jobs_during(next).await;
            report.expect("the root is there").expect("there is no deadline")
        };
        next(&mut test).await;
        let write_unnoticed = || Op::Write("out/link".into());
        test.apply(write_unnoticed());
        test.sync(QuerySync::Normal).await.expect("the root is there");
        assert!(changed_paths(&next(&mut test).await.changes).contains(&"linked".into()));

        test.apply(write_unnoticed());
        test.sync(QuerySync::Normal).await.expect("the root is there");
        test.apply(create("other"));
        test.sync(QuerySync::Events).await.expect("the root is there");
        let report = next(&mut test).await;
        let paths = changed_paths(&report.changes);
        assert!(paths.contains(&"other".into()), "{paths:?}");
        assert!(!paths.contains(&"linked".into()), "{paths:?}");

        advance(3 * SECOND).await;
        test.apply(Op::AdvanceClock(3 * SECOND));
        let query = Query { since: Some(report.clock), ..Query::default() };
        let (answer, jobs) = test.query(query).await;
        assert!(!jobs.contains(&CHECK));
        let answer = answer.expect("the root is there");
        assert_eq!(changed_paths(&answer.changes), ["linked"]);
    });
}

#[test]
fn a_change_after_a_doubt_is_reported_immediately() {
    simulate(async {
        let mut subscribed = Subscribed::new(&doubtful_hard_link()).await;
        subscribed.query().await;
        assert!(subscribed.has_doubt());
        assert!(!subscribed.reports_events().await);
        subscribed.test.apply(write_linked());
        assert!(subscribed.reports_events().await);
    });
}

#[test]
fn a_check_that_finds_nothing_new_announces_earlier_doubts() {
    simulate(async {
        let mut subscribed = Subscribed::with_old_doubt().await;
        let doubted = subscribed.test.view().last_change();
        subscribed.test.apply(create("other"));
        assert!(!subscribed.reports_events().await, "a doubt isn't news");
        subscribed.elapse(CHECK_INTERVAL).await;
        let (report, jobs) = subscribed.report_within(SECOND).await;
        assert_eq!((report, jobs.contains(&CHECK)), (Ok(true), true));
        let linked = RelPath::new(b"linked").expect("path is valid");
        let view = subscribed.test.view();
        let file = view.file(&linked).expect("the file is there");
        assert!(file.changed().tick > doubted);
        assert!(!subscribed.reports_events().await);
    });
}

#[test]
fn a_failed_check_keeps_the_doubts() {
    let mut has_kept_doubt = false;
    for failing_call in 1..32 {
        simulate(async {
            let mut subscribed = Subscribed::with_old_doubt().await;
            subscribed.elapse(CHECK_INTERVAL).await;
            let world = subscribed.test.world.clone();
            world.borrow_mut().fail_call(failing_call, EIO);
            let (report, jobs) = subscribed.report_within(SECOND).await;
            world.borrow_mut().clear_faults();
            if report.is_ok() || jobs.last() != Some(&CHECK) {
                return;
            }
            has_kept_doubt |= subscribed.has_doubt();
            subscribed.query().await;
            let (report, _) = subscribed.report_within(2 * CHECK_INTERVAL).await;
            assert_eq!(report, Ok(true));
        });
    }
    assert!(has_kept_doubt);
}

#[hegel::test(test_cases = 100 * scale())]
fn a_subscription_reports_every_change_and_no_doubt_before_a_check(tc: TestCase) {
    simulate(async {
        let is_ahead = tc.draw(gs::booleans());
        let setup: &[Op] = if is_ahead { &doubtful_hard_link() } else { &hard_link() };
        let mut subscribed = Subscribed::new(setup).await;
        let mut unreported = News::Nothing;
        for index in 0..tc.draw(gs::integers::<u32>().max_value(30)) {
            match tc.draw(gs::integers::<u8>().max_value(9)) {
                0 => {
                    subscribed.test.apply(write_linked());
                    unreported = News::Change;
                }
                // <llm-prose>
                // This write has no event, and its metadata changes only if the system
                // clock advances.
                // </llm-prose>
                1 => {
                    if tc.draw(gs::booleans()) {
                        subscribed.elapse(Duration::from_millis(1)).await;
                        unreported = News::Change;
                    }
                    subscribed.test.apply(Op::Write("out/link".into()));
                    unreported = unreported.max(News::Doubt);
                }
                2 => subscribed.test.apply(create(&format!("f{index}"))),
                3..=5 => subscribed.query().await,
                6 | 7 => subscribed.elapse(tc.draw(millis(4_000))).await,
                _ => {
                    subscribed.query().await;
                    let news = subscribed.news();
                    assert!(news >= unreported);
                    let (report, jobs) =
                        subscribed.report_within(tc.draw(millis(12_000))).await;
                    let has_report = report.expect("the root is there");
                    let has_checked = jobs.contains(&CHECK);
                    match news {
                        News::Change => assert!(has_report),
                        News::Doubt | News::Nothing => {
                            assert!(!has_report || has_checked);
                        }
                    }
                    if has_report {
                        unreported = News::Nothing;
                    }
                }
            }
        }
        subscribed.query().await;
        let news = subscribed.news();
        assert!(news >= unreported);
        let (report, _) = subscribed.report_within(3 * CHECK_INTERVAL).await;
        assert!(report.expect("the root is there") || news == News::Nothing);
    });
}
