// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{root_is_missing, test_dir},
    mirror::Mirror,
};
use gander::{Gander, LocalGander};
use std::fs;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_root_is_followed() {
    let base = test_dir();
    let path = base.path().join("root");
    fs::create_dir(&path).expect("directory created");
    fs::write(path.join("before"), "before").expect("file written");
    let mut mirror = Mirror::new(Gander::new().watch(&path).await.expect("root watched"));
    mirror.update().await.expect("root is there");

    fs::rename(&path, base.path().join("moved")).expect("root moved");
    let error = mirror.update().await.expect_err("the root is gone");
    assert_eq!(error, root_is_missing(&mirror.root));

    fs::create_dir(&path).expect("directory created");
    fs::write(path.join("after"), "").expect("file written");
    mirror.check().await;
    fs::write(path.join("later"), "").expect("file written");
    mirror.check().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syncs_that_fail_are_counted() {
    let dir = test_dir();
    let root = LocalGander::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    dir.close().expect("directory removed");
    root.clock().await.expect_err("the root is gone");
    let stats = root.stats().await.expect("root is watched");
    assert!(stats.syncs.failed > 0, "{stats:?}");
}
