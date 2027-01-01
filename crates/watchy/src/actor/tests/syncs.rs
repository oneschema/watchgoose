// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    CRAWL, EVENTS, EVENTS_ONLY, Finish, HOUR, ROOT, SECOND, TestRoot, create, exists,
    settle, simulate,
};
use crate::{
    actor::{SyncRequest, root_actor::merge_abandoned},
    clock::Clock,
    error::Error,
    reasons::CrawlReason,
    root::RootHandle,
    runtime::now,
    schedule::{Checks, Requested},
    sync::{SyncMode as QuerySync, Wait},
};
use std::{
    pin::pin,
    sync::{Arc, Mutex, mpsc as std_mpsc},
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};
use tokio::{
    sync::oneshot,
    task::{spawn_blocking, spawn_local},
};

#[test]
fn callers_that_wait_together_share_the_most_thorough_sync() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let modes = [QuerySync::Events, QuerySync::Crawl, QuerySync::Normal];
        let answers = modes.map(|mode| test.ask_for_sync(mode, None));
        test.next_job(CRAWL).await.finish(Finish::Normally);
        for answer in answers {
            let view = answer.await.expect("no panic").expect("the root is there");
            assert_eq!(view.crawl(), Some(CrawlReason::Requested));
        }
        assert_eq!(test.started_jobs().await.len(), 0);
    });
}

#[test]
fn a_request_that_arrives_during_a_sync_gets_the_next_one() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let first = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        settle().await;
        test.apply(create("b"));
        let second = test.ask_for_sync(QuerySync::Events, None);
        settle().await;
        running.finish(Finish::Normally);
        let first = first.await.expect("no panic").expect("the root is there");
        assert!(!exists(&first, "b"));
        test.next_job(EVENTS).await.finish(Finish::Normally);
        let second = second.await.expect("no panic").expect("the root is there");
        assert!(exists(&second, "b"));
        assert!(second.clock() > first.clock());
    });
}

#[test]
fn a_sync_runs_although_its_caller_has_left() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let first = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        let gone = test.ask_for_sync(QuerySync::Crawl, None);
        // <llm-prose>
        // The root's task must receive the request before `gone` is aborted.
        // </llm-prose>
        settle().await;
        gone.abort();
        let timed_out = test.ask_for_sync(QuerySync::Events, Some(Duration::ZERO));
        let error = timed_out.await.expect("no panic").err();
        assert_eq!(
            error,
            Some(Error::TimedOut { root: ROOT.into(), timeout: Duration::ZERO })
        );
        running.finish(Finish::Normally);
        first.await.expect("no panic").expect("the root is there");
        test.run_job(CRAWL).await;
        assert_eq!(test.view().crawl(), Some(CrawlReason::Requested));
    });
}

#[test]
fn requests_whose_callers_have_left_dont_pile_up() {
    let now = now();
    let request = |requested, max_age, seconds| {
        let (reply, answer) = oneshot::channel();
        let asked = now + seconds * SECOND;
        (SyncRequest { requested, max_age, asked, reply }, answer)
    };
    let mut syncs = Vec::new();
    let (waiting, _answer) = request(Requested::Events, Some(HOUR), 0);
    syncs.push(waiting);
    for seconds in [1, 3, 2] {
        for requested in [Requested::Events, Requested::Crawl] {
            syncs.push(request(requested, Some(SECOND), seconds).0);
        }
    }
    syncs.push(request(Requested::Crawl, None, 0).0);
    merge_abandoned(&mut syncs);
    let kept = syncs.iter().map(|r| (r.requested, r.max_age, r.asked - now));
    let expected = [
        (Requested::Events, Some(HOUR), Duration::ZERO),
        (Requested::Events, Some(SECOND), 3 * SECOND),
        (Requested::Crawl, None, Duration::ZERO),
    ];
    assert_eq!(kept.collect::<Vec<_>>(), expected);
}

#[test]
fn requests_are_received_during_a_sync() {
    // <llm-prose>
    // 100 requests is far more than the root's task takes at once.
    // </llm-prose>
    simulate(async {
        let mut test = TestRoot::new(&[create("a")]);
        let first = test.next_job(EVENTS_ONLY).await;
        let ask = |_| test.ask_for_sync(QuerySync::Events, None);
        let syncs: Vec<_> = (0..100).map(ask).collect();
        let forgotten = {
            let root = test.root.clone();
            spawn_local(async move { root.forget_deleted(Duration::ZERO).await })
        };
        settle().await;
        assert!(syncs.iter().all(|sync| !sync.is_finished()));
        first.finish(Finish::Normally);
        test.next_job(EVENTS).await.finish(Finish::Normally);
        for sync in syncs {
            sync.await.expect("no panic").expect("the root is there");
        }
        assert_eq!(forgotten.await.expect("no panic"), Ok(()));
        assert_eq!(test.started_jobs().await.len(), 0);
    });
}

struct LooksWhenWoken {
    root: RootHandle,
    seen: Mutex<Option<Clock>>,
}

impl Wake for LooksWhenWoken {
    fn wake(self: Arc<Self>) {
        let view = self.root.view().expect("the root hasn't crashed");
        let mut seen = self.seen.lock().expect("no panic");
        seen.get_or_insert(view.clock());
    }
}

#[test]
fn a_snapshot_is_published_before_anybody_is_answered() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let before = test.view().clock();
        test.apply(create("b"));
        let looks = || {
            let root = test.root.clone();
            Arc::new(LooksWhenWoken { root, seen: Mutex::default() })
        };
        let [sync_waker, wait_waker, forget_waker] = [looks(), looks(), looks()];
        let root = test.root.clone();
        let mut sync = pin!(root.sync(QuerySync::Events, None));
        let wait = Wait { after: before, settle: Duration::ZERO, timeout: None };
        let mut wait = pin!(root.wait(wait, Checks::Never));
        let mut forget = pin!(root.forget_deleted(Duration::ZERO));
        let [for_sync, for_wait, for_forget] =
            [&sync_waker, &wait_waker, &forget_waker].map(|w| Waker::from(w.clone()));
        assert!(sync.as_mut().poll(&mut Context::from_waker(&for_sync)).is_pending());
        assert!(wait.as_mut().poll(&mut Context::from_waker(&for_wait)).is_pending());
        let polled = forget.as_mut().poll(&mut Context::from_waker(&for_forget));
        assert!(polled.is_pending());
        test.run_job(EVENTS).await;

        let answer = sync.as_mut().poll(&mut Context::from_waker(&for_sync));
        let Poll::Ready(Ok(answer)) = answer else { panic!("the sync has worked") };
        assert!(exists(&answer, "b"));
        assert!(Arc::ptr_eq(&answer, &test.view()));
        for waker in [sync_waker, wait_waker, forget_waker] {
            let seen = *waker.seen.lock().expect("no panic");
            assert_eq!(seen, Some(answer.clock()));
        }
    });
}

// <llm-prose>
// Because the blocking pool has only one thread here, blocking it keeps a snapshot freed
// there alive until `release` is dropped.
// </llm-prose>
#[test]
fn a_replaced_snapshot_is_freed_on_the_pool() {
    simulate(async {
        let mut test = TestRoot::synced(&[create("a")]).await;
        let (release, released) = std_mpsc::channel::<()>();
        let busy = spawn_blocking(move || released.recv());
        let replaced = Arc::downgrade(&test.view());
        test.sync(QuerySync::Events).await.expect("the root is there");
        assert_eq!(replaced.strong_count(), 1);
        drop(release);
        busy.await.expect("no panic").expect_err("nothing is sent");
        spawn_blocking(|| {}).await.expect("the pool runs jobs in order");
        assert_eq!(replaced.strong_count(), 0);
    });
}
