// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{PATIENCE, runtime, test_dir},
    namespace::{run_mount, unmount, with_mount_privileges},
};
use std::{
    fs,
    time::{Duration, Instant},
};
use tokio::task::yield_now;
use watchy::{LocalWatchy, RelPath, Wait, WaitOutcome, view::File};

#[test]
fn a_wait_notices_a_mount() {
    with_mount_privileges("mounts::a_wait_notices_a_mount", || {
        runtime().block_on(async {
            let dir = test_dir();
            let mount_point = dir.path().join("mounted");
            fs::create_dir(&mount_point).expect("directory created");
            let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
            let after = root.clock().await.expect("query answered");
            run_mount("tmpfs", "size=1M", &mount_point);
            let timeout = Some(PATIENCE);
            let wait = Wait { after, settle: Duration::ZERO, timeout };
            assert_eq!(root.wait(wait).await, Ok(WaitOutcome::Changed));
        })
    });
}

#[test]
fn mounts_are_noticed_while_nobody_asks() {
    with_mount_privileges("mounts::mounts_are_noticed_while_nobody_asks", || {
        runtime().block_on(async {
            let dir = test_dir();
            let mount_point = dir.path().join("mounted");
            fs::create_dir(&mount_point).expect("directory created");
            fs::write(mount_point.join("below"), "").expect("file written");
            let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
            root.clock().await.expect("query answered");
            let below = RelPath::new(b"mounted/below").expect("path is valid");
            // <llm-prose>
            // Using `root.view()` avoids syncing, so the root's task must notice every
            // mount and unmount by itself.
            // </llm-prose>
            for _ in 0..3 {
                for is_mounted in [true, false] {
                    if is_mounted {
                        run_mount("tmpfs", "size=1M", &mount_point);
                    } else {
                        unmount(&mount_point);
                    }
                    let end = Instant::now() + PATIENCE;
                    let is_visible = || {
                        let view = root.view().expect("the view is whole");
                        view.file(&below).is_some_and(File::exists)
                    };
                    while is_visible() == is_mounted {
                        assert!(Instant::now() < end, "mounted: {is_mounted}");
                        yield_now().await;
                    }
                }
            }
        })
    });
}
