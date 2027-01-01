// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{runtime, test_dir},
    namespace::{run_mount, with_mount_privileges},
};
use std::{fs, path::Path};
use watchy::{
    EndReason, Error, FullCrawls, Ignore, IgnoreRule, IgnoreRules, IgnoreSource,
    IgnoredPart, LocalWatchy, Query, RelPath, SyncMode, WatchOptions,
};

// <llm-prose>
/// A small directory on `proc`, which is a file system type watchy doesn't recognize.
// </llm-prose>
const UNKNOWN_TYPE: &str = "/proc/sys/fs/inotify";

fn options(full_crawls: FullCrawls) -> WatchOptions {
    WatchOptions { full_crawls, ..WatchOptions::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_that_needs_full_crawls_is_refused() {
    let watchy = LocalWatchy::new();
    let refused = Error::CantWatch {
        path: UNKNOWN_TYPE.into(),
        reason: "its file system (proc) doesn't report every change, so every query would \
                 have to read the whole tree (to allow this, set `WatchOptions::full_crawls` \
                 to `FullCrawls::Allow`)"
            .to_owned(),
        error: None,
    };
    for full_crawls in [FullCrawls::Refuse, FullCrawls::AllowNested] {
        let error = watchy.watch_with(UNKNOWN_TYPE, options(full_crawls)).await;
        assert_eq!(error.expect_err("the root is refused"), refused);
    }
    let root = watchy.watch_with(UNKNOWN_TYPE, options(FullCrawls::Allow)).await;
    let root = root.expect("the root is allowed");
    root.sync(SyncMode::Normal, None).await.expect("the root can be read");

    let entries = watchy.watch_entries(UNKNOWN_TYPE).await.expect("it reads no tree");
    entries.sync(SyncMode::Normal, None).await.expect("the root can be read");
    let file = Path::new(UNKNOWN_TYPE).join("max_user_watches");
    watchy.watch_file(file).await.expect("it reads no tree");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watch_is_only_shared_with_the_same_setting() {
    let dir = test_dir();
    let watchy = LocalWatchy::new();
    let first = watchy.watch(dir.path()).await.expect("root watched");
    let conflict = Error::WatchedWithOtherRules { root: first.path().to_owned() };
    for other in [FullCrawls::AllowNested, FullCrawls::Allow] {
        let error = watchy.watch_with(dir.path(), options(other)).await;
        assert_eq!(error.expect_err("the options differ"), conflict);
    }
    let same = watchy.watch_with(dir.path(), options(FullCrawls::Refuse)).await;
    same.expect("the options are the same");
}

#[test]
fn a_mount_below_the_root_needs_full_crawls() {
    with_mount_privileges(
        "full_crawls::a_mount_below_the_root_needs_full_crawls",
        || {
            runtime().block_on(async {
                let dir = test_dir();
                let net = dir.path().join("net");
                fs::create_dir(&net).expect("directory created");
                // <llm-prose>
                // `devpts` stands in for a network file system, because a user can mount
                // it without a server.
                // </llm-prose>
                run_mount("devpts", "mode=600", &net);
                let query = async |options| {
                    let root = LocalWatchy::new().watch_with(dir.path(), options).await;
                    root.expect("the root is allowed").query(Query::default()).await
                };
                let error =
                    query(options(FullCrawls::Refuse)).await.expect_err("refused");
                let path = RelPath::new(b"net").expect("path is valid");
                let expected = Error::WatchEnded {
                    root: dir.path().canonicalize().expect("the root is there"),
                    reason: EndReason::NeedsFullCrawls {
                        path: path.clone(),
                        file_system: Some("devpts".to_owned()),
                    },
                };
                assert_eq!(error, expected);
                for allowed in [FullCrawls::AllowNested, FullCrawls::Allow] {
                    query(options(allowed)).await.expect("the mount is allowed");
                }
                let ignore = Ignore::Rules(IgnoreRules(vec![IgnoreRule {
                    directory: path,
                    part: IgnoredPart::Directory,
                    source: IgnoreSource::Program,
                }]));
                let ignoring = WatchOptions { ignore, ..WatchOptions::default() };
                query(ignoring).await.expect("the mount is ignored");
            });
        },
    );
}
