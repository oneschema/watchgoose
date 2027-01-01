// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    EVENTS, Finish, ROOT, TestRoot, contents, exists, simulate, wait_from,
};
use crate::{
    error::{EndReason, Error},
    schedule::Checks,
    sync::SyncMode as QuerySync,
};
use std::{sync::Arc, time::Duration};
use watchy_core::{full_crawls::FullCrawls, path::RelPath};
use watchy_sim::fs::Op;

// <llm-prose>
/// The file system's type is left out, because it comes from the real directory at the
/// simulated root's path.
// </llm-prose>
fn refused_path(error: &Error) -> &RelPath {
    let Error::WatchEnded { root, reason: EndReason::NeedsFullCrawls { path, .. } } =
        error
    else {
        panic!("{error:?}");
    };
    assert_eq!(root.as_os_str(), ROOT);
    path
}

fn rel(path: &str) -> RelPath {
    RelPath::new(path.as_bytes()).expect("path is valid")
}

fn mount_nested() -> [Op; 2] {
    [Op::Mkdir("root/net".into()), Op::Create("root/net/file".into())]
}

fn mount_at_root() -> [Op; 4] {
    [
        Op::Mkdir("net".into()),
        Op::Create("net/file".into()),
        Op::Rename("root".into(), "old".into()),
        Op::Rename("net".into(), "root".into()),
    ]
}

#[test]
fn the_first_sync_decides_whether_the_tree_is_allowed() {
    for (setup, full_crawls, refused) in [
        (&mount_nested()[..], FullCrawls::Refuse, Some("net")),
        (&mount_nested(), FullCrawls::AllowNested, None),
        (&mount_nested(), FullCrawls::Allow, None),
        (&mount_at_root(), FullCrawls::Refuse, Some("")),
        (&mount_at_root(), FullCrawls::AllowNested, Some("")),
        (&mount_at_root(), FullCrawls::Allow, None),
    ] {
        simulate(async {
            let mut test = TestRoot::with_full_crawls(full_crawls);
            for op in setup {
                test.apply(op.clone());
            }
            for mode in [QuerySync::Normal, QuerySync::None] {
                let synced = test.sync(mode).await;
                let error = synced.as_ref().err();
                let expected = refused.map(rel);
                assert_eq!(error.map(refused_path), expected.as_ref(), "{full_crawls:?}");
            }
            if refused.is_some() {
                assert!(!test.view().is_synced(), "nothing was published");
            }
        });
    }
}

#[test]
fn a_mount_during_a_watch_ends_it_in_every_mode() {
    for (mount, refused) in [(&mount_nested()[..], "net"), (&mount_at_root(), "")] {
        for mode in [QuerySync::Normal, QuerySync::Events, QuerySync::Crawl] {
            simulate(async {
                let mut test = TestRoot::with_full_crawls(FullCrawls::Refuse);
                test.finish_first_syncs().await;
                let known = test.view();
                let before = contents(&known);
                let wait = wait_from(&known, Duration::MAX, None);
                let waiter = test.ask_to_wait(wait, Checks::WhenDue);
                for op in mount {
                    test.apply(op.clone());
                }
                let error = test.sync(mode).await.expect_err("the watch has ended");
                assert_eq!(refused_path(&error), &rel(refused));
                assert_eq!(waiter.await.expect("no panic"), Err(error));
                assert!(!test.root.is_watching());
                assert!(Arc::ptr_eq(&test.view(), &known), "the last snapshot stays");
                assert_eq!(contents(&known), before);
            });
        }
    }
}

#[test]
fn an_allowed_mount_is_read_by_each_query() {
    simulate(async {
        let mut test = TestRoot::with_full_crawls(FullCrawls::AllowNested);
        test.finish_first_syncs().await;
        for op in mount_nested() {
            test.apply(op);
        }
        let view = test.sync(QuerySync::Normal).await.expect("the mount is allowed");
        assert!(exists(&view, "net/file"));
        // <llm-prose>
        // Another machine creates this file, so there is no event.
        // </llm-prose>
        test.apply(Op::Create("root/net/silent".into()));
        let view = test.sync(QuerySync::Normal).await.expect("the mount is allowed");
        assert!(exists(&view, "net/silent"));
    });
}

#[test]
fn callers_of_the_sync_that_finds_a_mount_get_the_reason() {
    simulate(async {
        let mut test = TestRoot::with_full_crawls(FullCrawls::Refuse);
        test.finish_first_syncs().await;
        for op in mount_nested() {
            test.apply(op);
        }
        let covered = test.ask_for_sync(QuerySync::Events, None);
        let running = test.next_job(EVENTS).await;
        let later = test.ask_for_sync(QuerySync::Events, None);
        running.finish(Finish::Normally);
        for sync in [covered, later] {
            let error = sync.await.expect("no panic").expect_err("the watch has ended");
            assert_eq!(refused_path(&error), &rel("net"));
        }
    });
}
