// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{
        A_DAY, LONG_ENOUGH_TO_SETTLE, NANOSECOND, apply_and_settle, cases, changed_since,
        check_and_settle, has_failed_sync, owed_after, rel, swap_for_a_moment,
    },
    platforms::inotify::inotify,
};
use hegel::{TestCase, generators as gs};
use std::{collections::BTreeSet, iter, slice, time::Duration};
use watchgoose_core::{
    engine::{CrawlReason, Engine, Limits, LostEvents, SyncMode},
    inotify::Inotify,
    path::RelPath,
    platform::LossReason,
    stat::Permissions,
    store::{Store, UnixTime, Visibility, Which},
    uncovered::Uncovered,
};
use watchgoose_sim::{
    check::Checker,
    dirs::SimDirs,
    fs::{
        CaseRule, Descriptor, EACCES, EIO, EMFILE, ENOENT, ENOSPC, Op, PartsPerMillion,
    },
    inotify::SimInotify,
    path::SimPath,
    platform::SimPlatform,
    world::{Scheduled, SharedWorld, World},
};

// --- Reading a directory while it changes ---

// <llm-prose>
// A deleted file that is still open keeps Linux from reporting that the root was deleted.
// The new root has the same timestamps here, so only its inode number shows that it is
// another directory.
// </llm-prose>
#[test]
fn a_replaced_root_is_noticed_without_an_event() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let file = SimPath::from("root/a");
    let setup = [Op::Create(file.clone()), Op::Open(file.clone()), Op::Remove(file)];
    world.borrow_mut().apply_all(&setup);
    let mut checker = Checker::new(&world, inotify);
    checker.expect_round(Vec::new(), SyncMode::Normal);
    world.borrow_mut().apply_all(&[Op::Remove("root".into()), Op::Mkdir("root".into())]);
    checker.expect_round(Vec::new(), SyncMode::Normal);
    world.borrow_mut().apply(&Op::Create("root/b".into()));
    checker.expect_round(Vec::new(), SyncMode::Normal);
}

// <llm-prose>
// Because the inotify watch on `a` fails at first, opening `c` by path instead of
// relative to `b`'s file descriptor could read `out`'s `c`, and nothing would read it
// again.
// </llm-prose>
#[test]
fn a_directory_below_unwatched_ones_is_read_from_the_right_place() {
    for after in 0..40 {
        for back_after in 0..12 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            for tree in ["root", "out"] {
                for dir in ["a", "a/b", "a/b/c"] {
                    let dir = format!("{tree}/{dir}");
                    world.borrow_mut().apply(&Op::Mkdir(dir.into()));
                }
            }
            apply_and_settle(
                &world,
                &[
                    Op::Create("root/a/b/c/real".into()),
                    Op::Create("out/a/b/c/other".into()),
                ],
            );
            let mut checker = Checker::new(&world, inotify);
            checker.case = format!("{after}, {back_after}");
            world.borrow_mut().inotify.failing_watches = 2;
            let during = swap_for_a_moment("root/a", "out/a", after, back_after);
            checker.expect_round(during, SyncMode::Check);
            for _ in 0..2 {
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// For some timings, re-listing the root adds the failed inotify watch after `root/a` was
// read and written. That write has no event.
// </llm-prose>
#[test]
fn a_write_before_a_late_watch_is_noticed() {
    for write_at in 0..24 {
        for remove_at in 0..=write_at {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let mut checker = Checker::new(&world, inotify);
            world.borrow_mut().apply_all(&[
                Op::Create("root/a".into()),
                Op::Create("root/b".into()),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            const ADD_WATCH: u64 = 6;
            world.borrow_mut().fail_call(ADD_WATCH, EIO);
            let during = vec![
                Scheduled::new(remove_at, Op::Remove("root/b".into())),
                Scheduled::new(write_at - remove_at, Op::Write("root/a".into())),
            ];
            checker.expect_faulted_round(during, SyncMode::Check);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// Only the events for creating and deleting `new` show that it existed, so the directory
// must keep its inotify watch. If it can't, the next background check reports the
// directory.
// </llm-prose>
#[test]
fn events_from_before_a_failed_listing_count() {
    for dir in ["root", "root/d"] {
        let mut failures = 0;
        for (created_after, failing_call) in
            (0..24).flat_map(|after| (1..24).map(move |call| (after, call)))
        {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
            let mut checker = Checker::new(&world, inotify);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let before = checker.store.now();
            let new = format!("{dir}/new");
            let during = vec![
                Scheduled::new(created_after, Op::Create(new.clone().into())),
                Scheduled::new(0, Op::Remove(new.clone().into())),
            ];
            world.borrow_mut().fail_call(failing_call, EIO);
            checker.expect_faulted_round(during, SyncMode::Crawl);
            world.borrow_mut().clear_faults();
            let has_failed = if dir == "root" {
                has_failed_sync(&world)
            } else {
                !checker.store.unreadable_paths().is_empty()
            };
            let has_lost_watch = world.borrow().inotify.watch_count() < 2;
            if has_lost_watch {
                let log = world.borrow().log();
                let (before_failure, _) =
                    log.split_once("\n  ! ").expect("a call failed");
                let failed = before_failure.lines().last().expect("the call is there");
                assert!(
                    failed == "  inotify_add_watch" || failed.starts_with("  stat "),
                    "the watch is lost after {failed:?}\n{log}"
                );
            }
            failures += usize::from(has_failed && !has_lost_watch);
            let mode = if has_lost_watch { SyncMode::Check } else { SyncMode::Events };
            checker.expect_round(Vec::new(), mode);
            let expected = SimPath::from(if has_lost_watch { dir } else { &*new });
            let expected = expected.relative_to_root().expect("the path is in the root");
            let is_reported = checker
                .store
                .since(before)
                .is_none_or(|mut deltas| deltas.any(|(path, _, _)| path == expected));
            assert!(
                is_reported,
                "{expected:?} isn't reported: {created_after}, {failing_call}\n{}",
                world.borrow().log()
            );
        }
        assert!(failures > 0, "reading {dir} has failed");
    }
}

#[test]
fn a_new_directory_that_disappears_keeps_no_watch() {
    let timings = (0..32).flat_map(|moved| (1..32).map(move |failing| (moved, failing)));
    let mut failed_after_watch = 0;
    for (moved_after, failing_call) in timings {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut checker = Checker::new(&world, inotify);
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
        let rename = Op::Rename("root/d".into(), "out/d".into());
        let during = vec![Scheduled::new(moved_after, rename)];
        world.borrow_mut().fail_call(failing_call, ENOENT);
        checker.expect_unchecked_round(during, SyncMode::Events);
        let was_moved = checker.changes_left_after_sync == 0;
        world.borrow_mut().clear_faults();
        checker.expect_round(Vec::new(), SyncMode::Events);
        let failure = "  open \"d\"\n  inotify_add_watch\n  fstatfs\n  ! ";
        let has_failed = world.borrow().log().contains(failure);
        failed_after_watch += usize::from(was_moved && has_failed);
    }
    assert!(failed_after_watch > 0, "listing `d` fails after gander has added a watch");
}

#[test]
fn an_event_from_before_a_watch_was_removed_counts() {
    let mut created_before = 0;
    for created_after in 0..24 {
        for paths_between_events in [1, 2, 1_024] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let dirs = ["root/d", "root/d/sub"].map(|dir| Op::Mkdir(dir.into()));
            apply_and_settle(&world, &dirs);
            let mut checker = Checker::new(&world, inotify);
            let limits = Limits { paths_between_events, ..Limits::default() };
            checker.set_limits(limits);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let unreadable = Op::Chmod("root/d".into(), Permissions::new(0o100));
            apply_and_settle(&world, &[unreadable]);
            let create = Op::Create("root/d/sub/new".into());
            let during = vec![Scheduled::new(created_after, create)];
            checker.expect_round(during, SyncMode::Events);
            let log = world.borrow().log();
            let removed = log.find("inotify_rm_watch").expect("`d/sub` loses its watch");
            let sync = log[..removed].rfind("read inotify").expect("events were read");
            created_before += usize::from(log[sync..removed].contains("d/sub/new"));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
    assert!(created_before > 0, "the event waits while the watch is removed");
}

// --- Files with several links ---

// <llm-prose>
// For some timings, `out/x` replaces `A` between the stats of `A` and `a`. The sync then
// appears to have both hard links, even though `A` is stale, and gander still has to stat
// `b`.
// </llm-prose>
#[test]
fn an_older_name_of_a_file_with_new_links_is_noticed() {
    for replaced_at in 0..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut checker = Checker::new(&world, inotify);
        world.borrow_mut().apply_all(&[
            Op::Create("root/b".into()),
            Op::Create("out/x".into()),
            Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
        ]);
        let replace = Op::Rename("out/x".into(), "root/A".into());
        checker.case = format!("{replaced_at}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().apply_all(&[
            Op::Link("root/b".into(), "root/a".into()),
            Op::Link("root/b".into(), "root/A".into()),
        ]);
        checker.expect_round(vec![Scheduled::new(replaced_at, replace)], SyncMode::Check);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// Events name only the added or removed hard link, not `a`. Syncing only with
// `SyncMode::Events` keeps a check from hiding a missing stat of `a`.
// </llm-prose>
#[test]
fn the_other_name_of_a_file_is_looked_at_once_its_links_change() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Create("root/a".into())]);
    let mut checker = Checker::new(&world, inotify);
    let a = rel("a");
    for (change, links) in [
        (Op::Link("root/a".into(), "root/b".into()), 2),
        (Op::Link("root/a".into(), "root/c".into()), 3),
        (Op::Remove("root/b".into()), 2),
        (Op::Remove("root/c".into()), 1),
    ] {
        checker.expect_round(Vec::new(), SyncMode::Events);
        apply_and_settle(&world, slice::from_ref(&change));
        checker.expect_round(Vec::new(), SyncMode::Events);
        let state = checker.store.get(&a).expect("the file is there");
        let stat = state.stat().expect("the file can be read");
        assert_eq!(stat.nlink, links, "{change:?}");
        assert_eq!(checker.engine.uncovered().get(&a), Some(Uncovered::SeveralLinks));
    }
    // <llm-prose>
    // `a` stayed uncovered because a process could still write through a removed hard
    // link. Renaming `a` clears that, which is a known limit.
    // </llm-prose>
    world.borrow_mut().apply(&Op::Rename("root/a".into(), "root/b".into()));
    checker.expect_round(Vec::new(), SyncMode::Events);
    assert!(checker.engine.uncovered().is_empty(), "the new name has only one link");
}

#[test]
fn a_link_that_cant_be_read_is_excused() {
    for failing_call in 1..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Create("root/a".into())]);
        let mut checker = Checker::new(&world, inotify);
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Link("root/a".into(), "root/b".into())]);
        world.borrow_mut().fail_call(failing_call, EACCES);
        checker.expect_faulted_round(Vec::new(), SyncMode::Events);
        world.borrow_mut().clear_faults();
        checker.expect_round(Vec::new(), SyncMode::Events);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let links = |path| checker.store.get(&rel(path))?.stat().map(|stat| stat.nlink);
        assert_eq!([links("a"), links("b")], [Some(2); 2], "a check finds the link");
    }
}

#[test]
fn a_new_file_isnt_excused_for_the_links_of_an_old_one() {
    let mut checker = write_to_a_reused_inode(inotify);
    checker.expect_round(Vec::new(), SyncMode::Events);
}

pub fn write_to_a_reused_inode<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let mut checker = Checker::new(&world, platform);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let old = SimPath::from("out/x");
    world.borrow_mut().apply(&Op::Create(old.clone()));
    let old_ino = world.borrow().fs.resolve(&old);
    let replaced = [
        Op::Link(old.clone(), "out/y".into()),
        Op::Remove(old),
        Op::Remove("out/y".into()),
        Op::Create("root/a".into()),
    ];
    apply_and_settle(&world, &replaced);
    assert_eq!(world.borrow().fs.resolve(&"root/a".into()), old_ino);
    checker.expect_round(Vec::new(), SyncMode::Events);
    apply_and_settle(&world, &[Op::Write("root/a".into())]);
    checker
}

// --- Mounts ---

#[test]
fn a_replaced_file_system_is_noticed() {
    // <llm-prose>
    // Dropping hints and crawling can't spot an identical-looking file system, so
    // everything must count as changed.
    // </llm-prose>
    let no_room = Limits { pending_paths: Some(0), ..Limits::default() };
    let cases = [Limits::default(), no_room].into_iter().flat_map(|limits| {
        [false, true].into_iter().flat_map(move |reuse_mount_ids| {
            // <llm-prose>
            // The kernel reports a mount-table change only once, so if a system call
            // fails in the first sync after the remount, the next sync must still act on
            // it.
            // </llm-prose>
            let failing_calls = iter::once(None).chain((1..16).map(Some));
            failing_calls.map(move |call| (limits, reuse_mount_ids, call))
        })
    });
    for (limits, reuse_mount_ids, failing_call) in cases {
        for mount_point in ["root/dir", "root/file"] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            if reuse_mount_ids {
                world.borrow_mut().fs.reuse_mount_ids();
            }
            let mount = Op::Mount(mount_point.into());
            world.borrow_mut().apply_all(&[
                Op::Mkdir("root/dir".into()),
                Op::Create("root/dir/file".into()),
                Op::Create("root/file".into()),
                mount.clone(),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            let mut checker = Checker::new(&world, inotify);
            checker.set_limits(limits);
            checker.case = format!("{failing_call:?}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            let before = checker.store.now();
            world.borrow_mut().apply_all(&[Op::Unmount(mount_point.into()), mount]);
            if let Some(call) = failing_call {
                // <llm-prose>
                // Creating `root/new` forces the sync to list the root so the injected
                // failure can hit that listing.
                // </llm-prose>
                world.borrow_mut().apply_all(&[Op::Create("root/new".into())]);
                world.borrow_mut().fail_call(call, EIO);
                checker.expect_faulted_round(Vec::new(), SyncMode::Check);
                world.borrow_mut().clear_faults();
            }
            checker.expect_round(Vec::new(), SyncMode::Check);
            // <llm-prose>
            // The daemon caches a file's hash until its tick changes, so keeping the old
            // tick would return the old file's hash.
            // </llm-prose>
            let top = SimPath::from(mount_point);
            let top = top.relative_to_root().expect("it's in the root");
            let mut records = checker.store.records(&top, Which::Existing);
            while let Some((path, record)) = records.next() {
                let is_new = record.changed().tick > before;
                assert!(is_new, "{failing_call:?}, {limits:?}: {path:?}");
            }
        }
    }
}

#[test]
fn mounts_are_noticed_without_mount_ids() {
    for mount_point in ["root/dir", "root/file"] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().hides_mounts = true;
        let mut checker = Checker::new(&world, inotify);
        let check_after = |checker: &mut Checker<_>, ops: &[Op]| {
            world.borrow_mut().apply_all(ops);
            checker.expect_round(Vec::new(), SyncMode::Check);
        };
        let write = [
            Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            Op::Write("root/dir/file".into()),
            Op::Write("root/file".into()),
        ];
        check_after(
            &mut checker,
            &[
                Op::Mkdir("root/dir".into()),
                Op::Create("root/dir/file".into()),
                Op::Create("root/file".into()),
            ],
        );
        check_after(&mut checker, &[Op::Mount(mount_point.into())]);
        // <llm-prose>
        // Mount points must be uncovered because writes to a file that is a mount point,
        // for example, generate no event.
        // </llm-prose>
        let path = SimPath::from(mount_point).relative_to_root();
        let path = path.expect("the mount point is below the root");
        assert!(checker.engine.uncovered().get(&path).is_some());
        check_after(&mut checker, &write);
        check_after(&mut checker, &[Op::Unmount(mount_point.into())]);
        check_after(&mut checker, &write);
    }
}

// <llm-prose>
// The root's mount isn't read from the mount table, and the replacement file system has
// identical inode numbers and timestamps. When mount IDs are missing or reused, only the
// unmount event reveals the change.
// </llm-prose>
#[test]
fn a_replaced_file_system_at_the_root_is_noticed() {
    #[derive(Clone, Copy, Debug)]
    enum Mounts {
        UniqueIds,
        ReusableIds,
        Hidden,
    }
    #[derive(Clone, Copy, Debug)]
    enum Loss {
        Nothing,
        Overflow,
        // <llm-prose>
        // Call 3 reads the inotify events. When it fails, the kernel has already dequeued
        // them.
        // </llm-prose>
        FailedRead,
        FailedReadInBackground,
        FailedReadAndListing,
    }
    for mounts in [Mounts::UniqueIds, Mounts::ReusableIds, Mounts::Hidden] {
        for loss in [
            Loss::Nothing,
            Loss::Overflow,
            Loss::FailedRead,
            Loss::FailedReadInBackground,
            Loss::FailedReadAndListing,
        ] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            match mounts {
                Mounts::UniqueIds => {}
                Mounts::ReusableIds => world.borrow_mut().fs.reuse_mount_ids(),
                Mounts::Hidden => world.borrow_mut().hides_mounts = true,
            }
            let mut checker = Checker::new(&world, inotify);
            checker.case = format!("{mounts:?}, {loss:?}");
            let mount = Op::Mount("root".into());
            world.borrow_mut().apply_all(&[
                Op::Create("root/file".into()),
                Op::Create("root/other".into()),
                mount.clone(),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            // <llm-prose>
            // We run two syncs so the remount comes after an idle sync, which stats only
            // the root. A remount after an idle sync is the common case.
            // </llm-prose>
            for _ in 0..2 {
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
            match loss {
                Loss::Nothing => {}
                Loss::Overflow => world.borrow_mut().inotify.queue_limit = 1,
                Loss::FailedRead | Loss::FailedReadInBackground => {
                    world.borrow_mut().fail_call(3, EIO);
                }
                Loss::FailedReadAndListing => {
                    world.borrow_mut().fail_call(3, EIO);
                    const OPEN_TO_LIST: u64 = 6;
                    world.borrow_mut().fail_call(OPEN_TO_LIST, EMFILE);
                }
            }
            world.borrow_mut().apply_all(&[
                Op::Write("root/other".into()),
                Op::Unmount("root".into()),
                mount,
            ]);
            match loss {
                Loss::Nothing | Loss::Overflow | Loss::FailedRead => {}
                Loss::FailedReadInBackground => {
                    checker.expect_unchecked_round(Vec::new(), SyncMode::EventsOnly);
                }
                Loss::FailedReadAndListing => {
                    checker.expect_faulted_round(Vec::new(), SyncMode::Check);
                    assert!(has_failed_sync(&world), "the root wasn't listed");
                }
            }
            for _ in 0..2 {
                checker.expect_round(Vec::new(), SyncMode::Check);
                world.borrow_mut().clear_faults();
            }
        }
    }
}

// <llm-prose>
// Although the mount table omits the root, the kernel still signals that something was
// mounted.
// </llm-prose>
#[test]
fn another_mount_at_a_root_without_a_watch_is_noticed() {
    for reuse_mount_ids in [false, true] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().inotify.watch_limit = 0;
        if reuse_mount_ids {
            world.borrow_mut().fs.reuse_mount_ids();
        }
        let mount = Op::Mount("root".into());
        apply_and_settle(&world, &[Op::Create("root/file".into()), mount.clone()]);
        let mut checker = Checker::new(&world, inotify);
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        apply_and_settle(&world, &[Op::Unmount("root".into()), mount]);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// The check can put an inotify watch on the new root, which won't report the replacement.
// </llm-prose>
#[test]
fn another_mount_at_a_root_that_gets_a_watch_is_noticed() {
    for after in 0..12 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().inotify.watch_limit = 0;
        world.borrow_mut().fs.reuse_mount_ids();
        let mount = Op::Mount("root".into());
        apply_and_settle(&world, &[Op::Create("root/file".into()), mount.clone()]);
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{after}");
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        world.borrow_mut().inotify.watch_limit = usize::MAX;
        let during = vec![
            Scheduled::new(after, Op::Unmount("root".into())),
            Scheduled::new(0, mount),
            Scheduled::new(0, Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)),
        ];
        checker.expect_round(during, SyncMode::Check);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// With no unmount event, only the mount ID reveals the replacement. Gander saves the new
// ID, so if the sync fails afterward, it must still remember that the root was replaced.
// </llm-prose>
#[test]
fn a_file_system_that_is_replaced_during_a_failing_sync_is_noticed() {
    for remounted_after in 0..12 {
        for failing_call in 1..16 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().inotify.watch_limit = 0;
            let mut checker = Checker::new(&world, inotify);
            let mount = Op::Mount("root".into());
            world.borrow_mut().apply_all(&[
                Op::Create("root/file".into()),
                mount.clone(),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            let remount = vec![
                Scheduled::new(remounted_after, Op::Unmount("root".into())),
                Scheduled::new(0, mount),
            ];
            checker.case = format!("{remounted_after}, {failing_call}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            world.borrow_mut().fail_call(failing_call, EIO);
            checker.expect_faulted_round(remount, SyncMode::Check);
            world.borrow_mut().clear_faults();
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

#[test]
fn another_mount_isnt_a_change_of_an_unopened_mount_point() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let dirs = ["root/ignored", "root/other"].map(|dir| Op::Mkdir(dir.into()));
    apply_and_settle(&world, &dirs);
    apply_and_settle(&world, &[Op::Mount("root/ignored".into())]);
    let mut checker = Checker::new(&world, inotify);
    let ignored = rel("ignored");
    checker.hide(ignored.clone(), Visibility::ContentsHidden);
    check_and_settle(&world, &mut checker, 2);
    for (op, is_reported) in [
        (Op::Mount("root/other".into()), false),
        (Op::Unmount("root/other".into()), false),
        (Op::Unmount("root/ignored".into()), true),
        (Op::Mount("root/ignored".into()), true),
    ] {
        let before = checker.store.now();
        apply_and_settle(&world, slice::from_ref(&op));
        checker.expect_round(Vec::new(), SyncMode::Normal);
        let has_changed = changed_since(&checker.store, before).contains(&ignored);
        assert_eq!(has_changed, is_reported, "{op:?}\n{}", world.borrow().log());
    }
    let before = checker.store.now();
    let remount = [Op::Unmount("root/ignored".into()), Op::Mount("root/ignored".into())];
    apply_and_settle(&world, &remount);
    checker.expect_round(Vec::new(), SyncMode::Normal);
    let changed = changed_since(&checker.store, before);
    assert!(changed.contains(&ignored), "{}", world.borrow().log());
}

// --- Many events and lost ones ---

#[test]
fn events_that_a_background_sync_loses_are_made_up_for() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let file = || SimPath::from("root/a");
    world.borrow_mut().apply(&Op::Create(file()));
    let mut checker = Checker::new(&world, inotify);
    checker.expect_round(Vec::new(), SyncMode::Check);
    world.borrow_mut().apply(&Op::Write(file()));

    const READ_INOTIFY: u64 = 3;
    world.borrow_mut().fail_call(READ_INOTIFY, EIO);
    let complete_until = checker.store.now();
    let failure = LossReason::SystemCall(EIO);
    for _ in 0..2 {
        let outcome = checker.unchecked_round(Vec::new(), SyncMode::EventsOnly);
        outcome.expect("the view is consistent");
        assert_eq!(checker.engine.last_crawl(), None);
        let lost = LostEvents { reason: failure, since: complete_until };
        assert_eq!(checker.engine.lost_events(), Some(lost));
    }

    checker.round(Vec::new(), SyncMode::Check).expect("the full sync finds the write");
    let reason = CrawlReason::EventsLost(failure);
    assert_eq!(checker.engine.last_crawl(), Some(reason));
    assert_eq!(checker.engine.lost_events(), None);
}

#[test]
fn a_steady_stream_of_writes_does_not_hold_up_a_sync() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let files = ["root/a", "root/b"].map(SimPath::from);
    for file in &files {
        world.borrow_mut().apply(&Op::Create(file.clone()));
    }
    let mut checker = Checker::new(&world, inotify);
    checker.expect_round(Vec::new(), SyncMode::Check);

    // <llm-prose>
    // The kernel coalesces consecutive identical events at the tail of the queue, so we
    // alternate writes between two files.
    // </llm-prose>
    let write = |(index, file): (usize, &SimPath)| {
        let writes_per_call = 4;
        let delay = u32::from(index % writes_per_call == 0);
        Scheduled::new(delay, Op::Write(file.clone()))
    };
    world.borrow_mut().apply(&Op::Write("root/a".into()));
    let stream = files.iter().cycle().take(400).enumerate().map(write).collect();
    checker.round(stream, SyncMode::Check).expect("the sync is right");
    assert_ne!(checker.changes_left_after_sync, 0, "the sync ends before the stream");
}

#[test]
fn lost_events_lead_to_one_full_read() {
    for reuse_mount_ids in [false, true] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        if reuse_mount_ids {
            world.borrow_mut().fs.reuse_mount_ids();
        }
        world.borrow_mut().apply(&Op::Mount("root".into()));
        let dirs = ["root/a", "root/a/b", "root/c"];
        world.borrow_mut().apply_all(&dirs.map(|dir| Op::Mkdir(dir.into())));
        apply_and_settle(&world, &[Op::Create("root/f".into())]);
        let mut checker = Checker::new(&world, inotify);
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        world.borrow_mut().inotify.queue_limit = 1;
        let before = checker.store.now();
        apply_and_settle(
            &world,
            &[Op::Write("root/f".into()), Op::Create("root/a/g".into())],
        );
        let listings = [SyncMode::EventsOnly, SyncMode::EventsOnly, SyncMode::Normal]
            .map(|mode| {
                let before = world.borrow().looks.listings;
                let outcome = match mode {
                    SyncMode::EventsOnly => checker.unchecked_round(Vec::new(), mode),
                    SyncMode::Normal
                    | SyncMode::Events
                    | SyncMode::Check
                    | SyncMode::Crawl => checker.round(Vec::new(), mode),
                };
                checker.expect(outcome);
                world.borrow().looks.listings - before
            });
        assert_eq!(listings, [0, 0, dirs.len() as u64 + 1], "{}", world.borrow().log());
        let changed =
            checker.store.iter().filter(|(_, _, history)| history.changed > before);
        let changed: Vec<RelPath> = changed.map(|(path, _, _)| path).collect();
        let expected = if reuse_mount_ids {
            &["", "a", "a/b", "a/g", "c", "f"][..]
        } else {
            &["a", "a/g", "f"]
        };
        let expected: Vec<RelPath> = expected.iter().map(|path| rel(path)).collect();
        assert_eq!(changed, expected);
    }
}

// <llm-prose>
// Removing each inotify watch queues an event, so those events alone would overflow the
// queue.
// </llm-prose>
#[test]
fn removing_a_large_directory_doesnt_lose_events() {
    const SUBDIRS: usize = 100;
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().apply(&Op::Mkdir("root/large".into()));
    for index in 0..SUBDIRS {
        world.borrow_mut().apply(&Op::Mkdir(format!("root/large/{index}").into()));
    }
    let mut checker = Checker::new(&world, inotify);
    checker.set_limits(Limits { paths_between_events: 8, ..Limits::default() });
    checker.expect_round(Vec::new(), SyncMode::Events);
    world.borrow_mut().inotify.queue_limit = SUBDIRS / 2;
    let leaves = Op::Rename("root/large".into(), "out/large".into());
    world.borrow_mut().apply(&leaves);
    for _ in 0..2 {
        checker.expect_round(Vec::new(), SyncMode::Events);
        assert_eq!(checker.engine.last_crawl(), None, "{}", world.borrow().log());
        assert_eq!(checker.engine.lost_events(), None, "{}", world.borrow().log());
    }
}

// <llm-prose>
// Each case exercises a long loop over every path in `large`:
//
// - Recording tombstones for transient files.
// - Dropping excess tombstones when `large` moves away.
// - Recording tombstones again when `large` moves in and out.
// </llm-prose>
#[test]
fn every_long_step_reads_events() {
    const FILES: usize = 200;
    const PATHS_BETWEEN_EVENTS: usize = 8;
    const TOMBSTONES: usize = 10;
    let files = || (0..FILES).map(|index| SimPath::from(format!("root/large/{index}")));
    let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
    let come: Vec<Op> = files().map(Op::Create).collect();
    let go = files().map(Op::Remove);
    let leave = rename("root/large", "out/large");
    let come_and_go = come.iter().cloned().chain(go).collect();
    let in_and_out = vec![rename("out/large", "root/large"), leave.clone()];
    for (before, during, tombstones, passes) in [
        (vec![], come_and_go, None, 2),
        (vec![come.clone()], vec![leave.clone()], Some(TOMBSTONES), 3),
        (vec![come, vec![leave]], in_and_out, None, 1),
    ] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().apply(&Op::Mkdir("root/large".into()));
        let mut checker = Checker::new(&world, inotify);
        let paths_between_events = PATHS_BETWEEN_EVENTS;
        let limits = Limits { paths_between_events, tombstones, ..Limits::default() };
        checker.set_limits(limits);
        let mut reads = 0;
        for changes in before.into_iter().chain([during]) {
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &changes);
            let count = || world.borrow().log().matches("FIONREAD").count();
            let reads_before = count();
            checker.expect_round(Vec::new(), SyncMode::Check);
            reads = count() - reads_before;
        }
        let least = passes * (FILES - TOMBSTONES) / PATHS_BETWEEN_EVENTS;
        assert!(reads >= least, "{reads} reads, but at least {least} are needed");
    }
}

// <llm-prose>
// The platform doesn't report lost events for these gaps where changes may have been
// missed, yet an earlier clock still must not work:
//
// - Before the first sync.
// - When gander drops hints itself.
// </llm-prose>
#[test]
fn a_clock_from_before_any_gap_is_useless() {
    assert_eq!(read_tree_for_the_first_time(|_| {}), Ok(()));
    assert_eq!(drop_hints(|_| {}), Ok(()));
}

pub fn read_tree_for_the_first_time(
    plant_mistake: fn(&mut Checker<Inotify<SimDirs, SimInotify>>),
) -> Result<(), String> {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let mut checker = Checker::new(&world, inotify);
    plant_mistake(&mut checker);
    checker.round(Vec::new(), SyncMode::Crawl)
}

pub fn drop_hints(
    plant_mistake: fn(&mut Checker<Inotify<SimDirs, SimInotify>>),
) -> Result<(), String> {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Create("root/a".into())]);
    let mut checker = Checker::new(&world, inotify);
    checker.round(Vec::new(), SyncMode::Check)?;
    plant_mistake(&mut checker);
    let limits = Limits { pending_paths: Some(0), ..Limits::default() };
    checker.set_limits(limits);
    apply_and_settle(&world, &[Op::Write("root/a".into())]);
    checker.round(Vec::new(), SyncMode::Events)
}

// --- Clocks that are set back ---

// <llm-prose>
// The write is reported only under the removed hard link, so checks have to stat
// `root/file`. After the setback, the second write leaves its timestamps and size
// unchanged.
// </llm-prose>
#[test]
fn a_write_with_the_same_timestamps_after_a_setback_is_noticed() {
    let a_while = LONG_ENOUGH_TO_SETTLE;
    // <llm-prose>
    // A fast system clock can gain time before gander looks again, making the setback
    // appear smaller: 4 seconds a day at 50 ppm, and 43 seconds at 500 ppm.
    // </llm-prose>
    let pauses = [(a_while, 0), (A_DAY, 50), (A_DAY, 500)];
    for (mode, (pause, drift)) in [SyncMode::Check, SyncMode::Crawl]
        .into_iter()
        .flat_map(|mode| pauses.map(|pause| (mode, pause)))
    {
        let world = World::new(CaseRule::Sensitive, Duration::from_secs(1));
        world.borrow_mut().apply_all(&[
            Op::Create("root/file".into()),
            Op::Link("root/file".into(), "root/link".into()),
            Op::Open("root/link".into()),
        ]);
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{mode:?}, {drift} ppm");
        checker.expect_round(Vec::new(), SyncMode::Check);
        let write = Op::WriteOpen(Descriptor(0));
        world.borrow_mut().apply_all(&[Op::Remove("root/link".into()), write.clone()]);
        for _ in 0..3 {
            checker.expect_round(Vec::new(), SyncMode::Check);
            world.borrow_mut().apply(&Op::AdvanceClock(a_while));
        }
        let stat = || {
            let fs = &world.borrow().fs;
            fs.stat_inode(fs.resolve(&"root/file".into()).expect("the file is there"))
        };
        let before = stat();
        world.borrow_mut().fs.clock_drift = PartsPerMillion(drift);
        world.borrow_mut().apply_all(&[
            Op::TurnBackClock(3 * a_while),
            write,
            Op::AdvanceClock(pause),
        ]);
        assert_eq!(stat(), before, "the file looks the same");
        checker.expect_round(Vec::new(), mode);
    }
}

#[test]
fn a_change_after_a_setback_isnt_from_before_it() {
    // <llm-prose>
    // Gander ignores a setback of 900 milliseconds, yet the result must still be right.
    // </llm-prose>
    for setback in [900, 1_400, 5_000, 100_000].map(Duration::from_millis) {
        for changes_first in [false, true] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let mut checker = Checker::new(&world, inotify);
            checker.case = format!("{setback:?}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            world.borrow_mut().apply(&Op::AdvanceClock(Duration::from_secs(10)));
            let saved = UnixTime(world.borrow().fs.now().secs);
            let create = Op::Create("root/new".into());
            let turn_back = Op::TurnBackClock(setback);
            let ops =
                if changes_first { [create, turn_back] } else { [turn_back, create] };
            world.borrow_mut().apply_all(&ops);
            for name in ["new", "newer"] {
                checker.expect_round(Vec::new(), SyncMode::Check);
                let view = &checker.store;
                let changed = changed_since(view, view.last_tick_before(saved));
                let is_new = changed.contains(&rel(name));
                assert!(is_new, "{setback:?}, {changes_first}: {name} is new");
                world.borrow_mut().apply(&Op::Create("root/newer".into()));
            }
        }
    }
}

#[test]
fn a_change_after_a_fast_clock_was_set_back_isnt_from_before_it() {
    // <llm-prose>
    // The system clock gains 43 seconds in a day, so gander can't detect the 44-second
    // setback.
    // </llm-prose>
    for setback in [1, 44, 100].map(Duration::from_secs) {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{setback:?}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().fs.clock_drift = PartsPerMillion(500);
        world.borrow_mut().apply(&Op::AdvanceClock(A_DAY));
        let saved = UnixTime(world.borrow().fs.now().secs);
        let changes = [Op::TurnBackClock(setback), Op::Create("root/new".into())];
        world.borrow_mut().apply_all(&changes);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let view = &checker.store;
        let changed = changed_since(view, view.last_tick_before(saved));
        let is_new = changed.contains(&rel("new"));
        assert!(is_new, "{setback:?}");
    }
}

// <llm-prose>
// We never set the system clock forward here, because undoing a setback before the next
// sync is a known limit.
// </llm-prose>
#[hegel::test(test_cases = cases(1_000))]
fn no_change_is_from_before_a_time_that_was_read_earlier(tc: TestCase) {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let mut checker = Checker::new(&world, inotify);
    checker.expect_unchecked_round(Vec::new(), SyncMode::Check);
    let file = |number: usize| Op::Create(format!("root/{number}").into());
    let mut reads: Vec<(UnixTime, usize)> = Vec::new();
    let steps = tc.draw(gs::integers::<usize>().min_value(1).max_value(12));
    for step in 0..steps {
        let drift = gs::sampled_from(vec![-500, 0, 100, 500, 83_333, 124_000]);
        world.borrow_mut().fs.clock_drift = PartsPerMillion(tc.draw(drift));
        let secs = gs::sampled_from(vec![0, 1, 3, 10, 100, 4_000, 86_400]);
        let passed = Op::AdvanceClock(Duration::from_secs(tc.draw(secs)));
        world.borrow_mut().apply(&passed);
        reads.push((UnixTime(world.borrow().fs.now().secs), step));
        let back = gs::integers::<u64>().max_value(20_000);
        let setback = Op::TurnBackClock(Duration::from_millis(tc.draw(back)));
        let create = file(step);
        let mut ops = if tc.draw(gs::booleans()) {
            vec![setback, create]
        } else {
            vec![create, setback]
        };
        if tc.draw(gs::booleans()) {
            ops.push(Op::Remove(format!("root/{step}").into()));
        }
        if tc.draw(gs::booleans()) {
            let first = tc.draw(gs::integers::<u32>().max_value(10));
            let delays = iter::once(first).chain(iter::repeat(0));
            let during = delays.zip(ops).map(|(after, op)| Scheduled::new(after, op));
            checker.expect_unchecked_round(during.collect(), SyncMode::Events);
        } else {
            world.borrow_mut().apply_all(&ops);
        }
        if tc.draw(gs::booleans()) {
            checker.engine.forget_deleted(Duration::ZERO, &mut checker.store);
        }
        checker.expect_unchecked_round(Vec::new(), SyncMode::Events);
        let view = &checker.store;
        let forgotten = view.forgotten().through;
        for (time, existing) in &reads {
            if *time <= forgotten.found_by {
                continue;
            }
            let changed = changed_since(view, view.last_tick_before(*time));
            for number in *existing..=step {
                let is_new = changed.contains(&rel(&number.to_string()));
                assert!(is_new, "{number} since {time:?}\n{}", world.borrow().log());
            }
        }
    }
}

#[test]
fn a_change_after_a_setback_during_a_sync_isnt_from_before_it() {
    for after in 0..12 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{after}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        let passed = Duration::from_secs(10);
        let start = world.borrow().fs.now();
        let saved = UnixTime(start.secs + 10);
        // <llm-prose>
        // The sync needs a change here, or it finishes before recording a time.
        // </llm-prose>
        world.borrow_mut().apply(&Op::Create("root/first".into()));
        let during = vec![
            Scheduled::new(after, Op::AdvanceClock(passed)),
            Scheduled::new(0, Op::TurnBackClock(Duration::from_secs(5))),
            Scheduled::new(0, Op::Create("root/new".into())),
        ];
        checker.expect_round(during, SyncMode::Check);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let view = &checker.store;
        let changed = changed_since(view, view.last_tick_before(saved));
        let is_new = changed.contains(&rel("new"));
        assert!(is_new, "{after}: the file is new\n{}", world.borrow().log());
    }
}

#[test]
fn a_write_after_a_setback_during_a_sync_is_reported() {
    #[derive(Clone, Copy, Debug)]
    enum NoEvent {
        WatchedTooLate,
        Overflow,
    }
    for reason in [NoEvent::WatchedTooLate, NoEvent::Overflow] {
        let world = World::new(CaseRule::Sensitive, Duration::from_secs(1));
        let setback = Duration::from_secs(40);
        world.borrow_mut().apply_all(&[
            Op::Create("root/a".into()),
            Op::Create("root/b".into()),
            Op::AdvanceClock(setback),
        ]);
        match reason {
            // <llm-prose>
            // The first sync can't add an inotify watch on the root. The second sync
            // adds it, but only after the write.
            // </llm-prose>
            NoEvent::WatchedTooLate => world.borrow_mut().inotify.failing_watches = 1,
            NoEvent::Overflow => world.borrow_mut().inotify.queue_limit = 1,
        }
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{reason:?}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        let stat = || {
            let fs = &world.borrow().fs;
            fs.stat_inode(fs.resolve(&"root/a".into()).expect("the file is there"))
        };
        let before = stat();
        let known = checker.store.now();
        let during = vec![
            Scheduled::new(0, Op::TurnBackClock(setback)),
            Scheduled::new(0, Op::Write("root/b".into())),
            Scheduled::new(0, Op::Write("root/a".into())),
        ];
        checker.expect_round(during, SyncMode::Normal);
        assert_eq!(stat(), before, "{reason:?}: the file looks the same");
        let changed = |checker: &Checker<_>| {
            let record = checker.store.record(&rel("a")).expect("the view has the file");
            record.changed().tick
        };
        assert_eq!(changed(&checker), checker.store.now(), "{reason:?}");
        checker.expect_round(Vec::new(), SyncMode::Normal);
        assert!(changed(&checker) > known, "{reason:?}");
        // <llm-prose>
        // Callers that wait hear about the write after the next check at the latest.
        // </llm-prose>
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert!(checker.store.last_news() > known, "{reason:?}");
        assert!(!checker.store.has_doubts(), "{reason:?}");
    }
}

// --- Paths that events don't cover ---

#[test]
fn a_look_that_failed_is_made_up_for_by_the_next_query() {
    let mut failed = 0;
    for failing_call in 1..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[Op::Mkdir("root/d".into()), Op::Create("root/d/f".into())],
        );
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{failing_call}");
        world.borrow_mut().fail_call(failing_call, EIO);
        checker.expect_faulted_round(Vec::new(), SyncMode::Normal);
        world.borrow_mut().clear_faults();
        failed += checker.store.unreadable_paths().len();
        if !checker.store.is_empty() {
            assert!(!checker.engine.has_pending(), "nothing starts a sync by itself");
        }
        checker.expect_round(Vec::new(), SyncMode::Normal);
        assert_eq!(checker.store.unreadable_paths(), []);
    }
    assert!(failed > 2, "{failed} paths couldn't be read");
}

#[test]
fn the_first_query_finds_a_change_without_an_event() {
    struct Case {
        reason: Uncovered,
        watch_limit: usize,
        tree: Vec<Op>,
        change: Op,
        changed: &'static str,
    }
    let file = || Op::Create("root/d/f".into());
    let cases = [
        Case {
            reason: Uncovered::Refused(ENOSPC),
            watch_limit: 1,
            tree: vec![Op::Mkdir("root/d".into()), file()],
            change: Op::Write("root/d/f".into()),
            changed: "d/f",
        },
        // <llm-prose>
        // `SimFs::has_remote_dirs` makes the first created directory (`root/d`) remote.
        // </llm-prose>
        Case {
            reason: Uncovered::NoEvents,
            watch_limit: usize::MAX,
            tree: vec![Op::Mkdir("root/d".into()), file()],
            change: Op::Create("root/d/new".into()),
            changed: "d/new",
        },
        Case {
            reason: Uncovered::SeveralLinks,
            watch_limit: usize::MAX,
            tree: vec![
                Op::Create("root/f".into()),
                Op::Link("root/f".into(), "out/f".into()),
            ],
            change: Op::Write("out/f".into()),
            changed: "f",
        },
        Case {
            reason: Uncovered::MountPoint,
            watch_limit: usize::MAX,
            tree: vec![Op::Create("root/f".into()), Op::Mount("root/f".into())],
            change: Op::Write("root/f".into()),
            changed: "f",
        },
    ];
    for Case { reason, watch_limit, tree, change, changed } in cases {
        let changed = rel(changed);
        for (mode, is_found) in [(SyncMode::Events, false), (SyncMode::Normal, true)] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().inotify.watch_limit = watch_limit;
            world.borrow_mut().fs.has_remote_dirs = reason == Uncovered::NoEvents;
            apply_and_settle(&world, &tree);
            let mut checker = Checker::new(&world, inotify);
            checker.case = format!("{reason:?}, {mode:?}");
            checker.expect_round(Vec::new(), SyncMode::Normal);
            let reasons = checker.engine.uncovered().counts();
            assert_eq!(reasons.keys().collect::<Vec<_>>(), [&reason]);
            apply_and_settle(&world, &[]);
            checker.expect_round(Vec::new(), SyncMode::Normal);
            let before = checker.store.now();
            apply_and_settle(&world, slice::from_ref(&change));
            checker.expect_round(Vec::new(), mode);
            let found = changed_since(&checker.store, before);
            assert_eq!(found.contains(&changed), is_found, "{}: {found:?}", checker.case);
        }
    }
}

#[test]
fn a_query_looks_again_at_a_hidden_path_that_failed() {
    let mut failed = 0;
    for failing_call in 1..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Create("root/a".into())]);
        let mut checker = Checker::new(&world, inotify);
        checker.hide(rel("ignored"), Visibility::HiddenWithContents);
        checker.case = format!("{failing_call}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        let link = Op::Link("root/a".into(), "root/ignored".into());
        world.borrow_mut().apply(&link);
        world.borrow_mut().fail_call(failing_call, EIO);
        checker.expect_unchecked_round(Vec::new(), SyncMode::Normal);
        world.borrow_mut().clear_faults();
        let links = |checker: &Checker<_>| {
            let state = checker.store.get(&rel("a"));
            state.and_then(|state| state.stat().map(|stat| stat.nlink))
        };
        failed += usize::from(links(&checker) != Some(2));
        checker.expect_round(Vec::new(), SyncMode::Normal);
        assert_eq!(links(&checker), Some(2), "{failing_call}");
    }
    assert!(failed > 0, "one of the failures leaves the link count out of date");
}

#[test]
fn a_check_retries_a_refused_watch_without_a_hint() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Mkdir("root/a".into())]);
    world.borrow_mut().inotify.watch_limit = 1;
    let mut checker = Checker::new(&world, inotify);
    let a = rel("a");
    let refused = Some(Uncovered::Refused(ENOSPC));
    for (limit, mode, expected) in [
        (1, SyncMode::Events, refused),
        (2, SyncMode::Events, refused),
        (2, SyncMode::Check, None),
    ] {
        world.borrow_mut().inotify.watch_limit = limit;
        checker.expect_round(Vec::new(), mode);
        assert_eq!(checker.engine.uncovered().get(&a), expected, "{limit} {mode:?}");
    }
}

// --- Events with another name ---

// <llm-prose>
// `b` keeps the inotify watch from when it was `a`, so its events name `a/new`. Because
// gander marks `b` uncovered, it doesn't have to report `b/new`.
// </llm-prose>
#[test]
fn a_refused_directory_can_have_events_with_its_old_name() {
    let b = rel("b");
    let mut has_old_name = 0;
    for exchanged_after in 0..20 {
        for failing_call in 1..40 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            apply_and_settle(
                &world,
                &["root/a", "root/b"].map(|dir| Op::Mkdir(dir.into())),
            );
            let mut checker = Checker::new(&world, inotify);
            world.borrow_mut().fail_call(failing_call, EIO);
            let exchange = Op::Exchange("root/a".into(), "root/b".into());
            let during = vec![Scheduled::new(exchanged_after, exchange)];
            checker.expect_faulted_round(during, SyncMode::Events);
            world.borrow_mut().clear_faults();
            if let Some(Uncovered::Refused(_)) = checker.engine.uncovered().get(&b) {
                let world = world.borrow();
                let ino = world.fs.resolve(&"root/b".into()).expect("`b` exists");
                has_old_name += usize::from(world.inotify.is_watched(ino));
            }
            let new = "root/b/new";
            apply_and_settle(&world, &[Op::Create(new.into()), Op::Remove(new.into())]);
            for mode in [SyncMode::Events, SyncMode::Check] {
                checker.expect_round(Vec::new(), mode);
            }
        }
    }
    assert!(has_old_name > 0, "the kernel still watches a directory that it refused");
}

// <llm-prose>
// Swapping `a` and `b` twice can report `b`'s events under `a`:
//
// 1. `b` gets the only inotify watch.
// 2. `a` and `b` swap, moving the watched directory to `a`.
// 3. They swap back. Until gander looks at `a` again, it attributes that inotify watch's
//    events to `a`.
//
// Because gander marks `b` uncovered, it doesn't have to report `b/new`.
// </llm-prose>
#[test]
fn a_directory_that_is_refused_later_can_have_events_with_another_name() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &["root/a", "root/b"].map(|dir| Op::Mkdir(dir.into())));
    let mut checker = Checker::new(&world, inotify);
    // <llm-prose>
    // Reading events after every path makes gander forget that `b` held the inotify watch
    // before `b/new` comes and goes.
    // </llm-prose>
    let limits = Limits { paths_between_events: 1, ..Limits::default() };
    checker.set_limits(limits);
    world.borrow_mut().inotify.watch_limit = 1;
    world.borrow_mut().inotify.failing_watches = 2;
    checker.expect_round(Vec::new(), SyncMode::Events);
    let exchange = Op::Exchange("root/a".into(), "root/b".into());
    apply_and_settle(&world, slice::from_ref(&exchange));
    checker.expect_round(Vec::new(), SyncMode::Events);
    let b = rel("b");
    let reason = checker.engine.uncovered().get(&b);
    assert_eq!(reason, Some(Uncovered::Refused(ENOSPC)));
    let new = "root/b/new";
    let come_and_go = [Op::Create(new.into()), Op::Remove(new.into())];
    apply_and_settle(&world, &[&[exchange], &come_and_go[..]].concat());
    for mode in [SyncMode::Events, SyncMode::Check] {
        checker.expect_round(Vec::new(), mode);
    }
}

// <llm-prose>
// Gander knows the directory only as `d` when `e/new` comes and goes, so it reports
// `d/new` (a known limit).
// </llm-prose>
#[test]
fn a_directory_that_is_back_can_have_events_with_its_other_name() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Mkdir("root/e".into())]);
    let mut checker = Checker::new(&world, inotify);
    // <llm-prose>
    // With this limit, gander forgets `e` held the inotify watch before `e/new` comes and
    // goes.
    // </llm-prose>
    let limits = Limits { paths_between_events: 1, ..Limits::default() };
    checker.set_limits(limits);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let exchange = Op::Exchange("root/d".into(), "root/e".into());
    apply_and_settle(&world, &[Op::Create("root/d".into()), exchange.clone()]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let before = checker.store.now();
    let new = "root/e/new";
    let come_and_go = [Op::Create(new.into()), Op::Remove(new.into())];
    apply_and_settle(&world, &[&[exchange], &come_and_go[..]].concat());
    for mode in [SyncMode::Events, SyncMode::Check] {
        checker.expect_round(Vec::new(), mode);
    }
    let expected = ["", "d", "d/new", "e"].map(rel);
    assert_eq!(changed_since(&checker.store, before), BTreeSet::from(expected));
}

// --- What an answer owes ---

#[test]
fn a_later_change_or_loss_doesnt_excuse_an_earlier_one() {
    for (before, during) in changes_with_later_ones() {
        let outcome = owed_after(inotify, &before, &during, |_| {});
        outcome.expect("the change is reported");
    }
}

pub fn changes_with_later_ones() -> [(Vec<Op>, Vec<Op>); 2] {
    let write = vec![Op::Write("root/a".into())];
    let come_and_go = vec![Op::Create("root/u".into()), Op::Remove("root/u".into())];
    let burst = [0, 1, 2, 3].map(|n| Op::Create(format!("root/new{n}").into()));
    [(write.clone(), write), (come_and_go, burst.to_vec())]
}

// --- Forgetting old deletions ---

// <llm-prose>
// `Store` records deletion times in whole seconds, so deleting at 999 milliseconds makes
// the deletion look almost a second older.
// </llm-prose>
#[test]
fn a_deletion_is_remembered_for_as_long_as_somebody_asked() {
    let file = rel("a");
    for min_age in [Duration::from_millis(500), Duration::from_secs(1)] {
        for waited in [Duration::ZERO, Duration::from_millis(2), min_age - NANOSECOND] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().apply(&Op::Create("root/a".into()));
            let mut engine = Engine::new(inotify(world.clone()));
            let mut store = Store::new();
            let sync = |engine: &mut Engine<_>, store: &mut Store| {
                engine.sync(SyncMode::Check, store).expect("the root is there");
                store.now()
            };
            let before = sync(&mut engine, &mut store);
            world.borrow_mut().apply(&Op::AdvanceClock(Duration::from_millis(999)));
            world.borrow_mut().apply(&Op::Remove("root/a".into()));
            sync(&mut engine, &mut store);
            world.borrow_mut().apply(&Op::AdvanceClock(waited));
            engine.forget_deleted(min_age, &mut store);
            assert!(changed_since(&store, before).contains(&file));

            world.borrow_mut().apply(&Op::AdvanceClock(min_age + Duration::from_secs(2)));
            engine.forget_deleted(min_age, &mut store);
            assert!(store.since(before).is_none(), "it's old enough now");
        }
    }
}
