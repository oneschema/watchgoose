// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{PATIENCE, assert_goes_quiet, runtime, test_dir},
    mirror::Mirror,
    namespace::{run, run_mount, unmount, with_mount_privileges},
};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use tokio::task::yield_now;
use watchy::{
    Errno, LocalWatchy, Query, RelPath, SyncMode, Uncovered, Wait, WaitOutcome,
    view::File,
};

#[test]
fn mounts_are_noticed() {
    with_mount_privileges("mounts::mounts_are_noticed", || {
        runtime().block_on(async {
            let base = test_dir();
            let root = base.path().join("root");
            let over = root.join("over");
            let inside = root.join("over/inside");
            let source = base.path().join("source");
            let target = root.join("bound");
            fs::create_dir_all(&inside).expect("directory created");
            fs::write(&source, "source").expect("file written");
            fs::write(&target, "target").expect("file written");
            let mut mirror = Mirror::new(
                LocalWatchy::new().watch(&root).await.expect("root watched").into(),
            );
            mirror.check().await;

            let option = Path::new("-t");
            let tmpfs = Path::new("tmpfs");
            run("mount", &[option, tmpfs, tmpfs, &over]);
            mirror.check().await;
            fs::write(over.join("hidden"), "on the mounted file system")
                .expect("file written");
            mirror.check().await;
            unmount(&over);
            mirror.check().await;

            // <llm-prose>
            // Writing through `target` or `source` generates no event on `target`'s
            // parent directory, so we switch to `SyncMode::Crawl` for the writes below.
            // </llm-prose>
            run("mount", &[Path::new("--bind"), &source, &target]);
            mirror.check().await;
            let result =
                mirror.root.query(Query::default()).await.expect("query answered");
            assert_eq!(result.uncovered, BTreeMap::from([(Uncovered::MountPoint, 1)]));
            mirror.sync = SyncMode::Crawl;
            for contents in ["through the mount", "again"] {
                fs::write(&target, contents).expect("file written");
                mirror.check().await;
            }
            fs::write(&source, "through the source").expect("file written");
            mirror.check().await;
            mirror.sync = SyncMode::Normal;
            unmount(&target);
            mirror.check().await;

            // <llm-prose>
            // Renaming `outer` moves the mount point too, without the kernel signaling
            // that the mount table changed.
            // </llm-prose>
            let outer = root.join("outer");
            let moved = root.join("moved");
            let elsewhere = base.path().join("elsewhere");
            fs::create_dir_all(outer.join("mounted/below")).expect("directory created");
            fs::create_dir(&elsewhere).expect("directory created");
            // <llm-prose>
            // We use a bind mount because unmounting a tmpfs generates an inotify event,
            // which would mask watchy losing track of the mount.
            // </llm-prose>
            run("mount", &[Path::new("--bind"), &elsewhere, &outer.join("mounted")]);
            mirror.update().await.expect("root is there");
            fs::rename(&outer, &moved).expect("directory renamed");
            mirror.check().await;
            unmount(&moved.join("mounted"));
            mirror.check().await;
        })
    });
}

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
            assert_goes_quiet(&root).await;
        })
    });
}

// <llm-prose>
// Two images can contain files with identical inode numbers and timestamps, and `stat`
// sees no change if the kernel reuses the device number. We mount overlays over two tmpfs
// file systems because unmounting an overlay frees its device number for reuse.
// </llm-prose>
#[test]
fn a_replaced_image_is_noticed() {
    with_mount_privileges("mounts::a_replaced_image_is_noticed", || {
        runtime().block_on(async {
            let base = test_dir();
            let at = |path: &str| base.path().join(path);
            let mounted = at("root/mounted");
            fs::create_dir_all(&mounted).expect("directory created");
            for image in ["one", "two"] {
                fs::create_dir(at(image)).expect("directory created");
                run_mount("tmpfs", "size=1M", &at(image));
                // <llm-prose>
                // A read-only overlay needs at least two lower directories.
                // </llm-prose>
                for dir in ["files", "empty"] {
                    fs::create_dir(at(image).join(dir)).expect("directory created");
                }
            }
            let look_alike = || {
                let facts = ["one", "two"].map(|image| {
                    let path = at(image).join("files/file");
                    let _ = fs::remove_file(&path);
                    fs::write(&path, format!("image {image}")).expect("file written");
                    let metadata = fs::metadata(&path).expect("the file is there");
                    (metadata.ctime(), metadata.ctime_nsec(), metadata.ino())
                });
                facts[0] == facts[1]
            };
            while !look_alike() {}
            let mount_image = |image: &str| {
                let dirs = ["files", "empty"]
                    .map(|dir| at(image).join(dir).display().to_string());
                run_mount(
                    "overlay",
                    &format!("ro,lowerdir={}", dirs.join(":")),
                    &mounted,
                );
            };
            // <llm-prose>
            // Without this sleep, the test could pass even if watchy missed the
            // replacement, because watchy distrusts metadata from writes within the past
            // two seconds and reports the file again on the next read.
            // </llm-prose>
            thread::sleep(Duration::from_millis(2_100));
            let device =
                || fs::metadata(&mounted).expect("the mount point is there").dev();
            // <llm-prose>
            // Another mount on the system can claim the freed device number, so we retry
            // until the second overlay reuses it.
            // </llm-prose>
            let mut was_tested = false;
            for _ in 0..200 {
                mount_image("one");
                let device_of_first = device();
                let root =
                    LocalWatchy::new().watch(at("root")).await.expect("root watched");
                let mut mirror = Mirror::new(root.into());
                mirror.check().await;
                unmount(&mounted);
                mount_image("two");
                let is_look_alike = device() == device_of_first;
                mirror.check().await;
                drop(mirror);
                unmount(&mounted);
                if is_look_alike {
                    was_tested = true;
                    break;
                }
            }
            assert!(was_tested, "the second image gets the device number of the first");
        })
    });
}

#[test]
fn refused_watches_are_reported_until_they_work() {
    with_mount_privileges("mounts::refused_watches_are_reported_until_they_work", || {
        runtime().block_on(async {
            let dir = test_dir();
            for name in ["a", "b"] {
                fs::create_dir(dir.path().join(name)).expect("directory created");
            }
            // <llm-prose>
            // Lowering this limit doesn't affect other programs because
            // `with_mount_privileges` runs this test in a new user namespace, which has
            // its own inotify watch limit.
            // </llm-prose>
            let limit_watches = |limit: &str| {
                let limit_file = "/proc/sys/user/max_inotify_watches";
                fs::write(limit_file, limit).expect("limit changed");
            };
            limit_watches("1");
            let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
            let uncovered = async |sync| {
                let query = Query { sync, ..Query::default() };
                root.query(query).await.expect("query answered").uncovered
            };
            let refused = BTreeMap::from([(Uncovered::Refused(Errno::from_unix(28)), 2)]);
            assert_eq!(uncovered(SyncMode::Normal).await, refused);
            limit_watches("100");
            assert_eq!(uncovered(SyncMode::Events).await, refused);
            assert_eq!(uncovered(SyncMode::Normal).await, BTreeMap::new());
        })
    });
}
