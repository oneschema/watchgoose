// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{
        A_DAY, EAGAIN, LONG_ENOUGH_TO_SETTLE, NANOSECOND, apply_and_settle,
        away_and_back, changed_since, check_and_settle, rel, swap_for_a_moment,
    },
    platforms::ports::ports,
};
use std::{collections::BTreeSet, iter, slice, time::Duration};
use watchgoose_core::{
    engine::{CrawlReason, Limits, SyncMode},
    path::RelPath,
    platform::LossReason,
    ports::Ports,
    stat::{Permissions, Stat},
    uncovered::Uncovered,
};
use watchgoose_sim::{
    check::Checker,
    dirs::SimDirs,
    fs::{CaseRule, EIO, EMFILE, Op, PartsPerMillion, PortFailure},
    path::SimPath,
    ports::SimPorts,
    world::{Scheduled, SharedWorld, World},
};

// --- Associations ---

// <llm-prose>
/// Gander reserves at least this many free slots in an illumos event port, so a simulated
/// port's limit adds this to `watch_limit`.
// </llm-prose>
pub const SPARE_PLACES: usize = 64;

// <llm-prose>
// On illumos, a write already in progress when gander associates a file generates no
// event, and here it doesn't change the timestamps either.
// </llm-prose>
#[test]
fn a_write_in_progress_during_the_first_watch_is_noticed() {
    for entered in 0..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().apply(&Op::Create("root/a".into()));
        let mut checker = Checker::new(&world, ports);
        checker.case = format!("{entered}");
        let write = Scheduled {
            entered_early: Some(24),
            ..Scheduled::new(entered, Op::Write("root/a".into()))
        };
        let settle = Scheduled::new(0, Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        checker.expect_round(vec![write, settle], SyncMode::Check);
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// ZFS can generate the event for a deleted file while its name still exists:
//
// 1. Gander finds the file and associates it again.
// 2. The name is deleted, and that new association generates no event.
// 3. A new file is created at the same path.
// </llm-prose>
#[test]
fn a_file_recreated_after_an_early_announcement_is_watched() {
    let file = || SimPath::from("root/a");
    let settle = || Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE);
    for announce_at in 0..12 {
        for remove_after in 1..24 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let mut checker = Checker::new(&world, ports);
            let mut check_after = |ops: &[Op], during| {
                world.borrow_mut().apply_all(ops);
                checker.expect_round(during, SyncMode::Check);
            };
            check_after(&[Op::Create(file())], Vec::new());
            let recreate = vec![
                Scheduled {
                    announced_early: Some(remove_after),
                    ..Scheduled::new(announce_at, Op::Remove(file()))
                },
                Scheduled::new(0, Op::Create(file())),
            ];
            check_after(&[settle()], recreate);
            check_after(&[], Vec::new());
            for _ in 0..2 {
                check_after(&[settle()], Vec::new());
            }
            check_after(&[settle(), Op::Write(file())], Vec::new());
        }
    }
}

// <llm-prose>
// Gander has to pass `port_associate` a path through the open directory it used to stat
// `f`, such as `/proc/self/fd/5/f`. Otherwise it could associate a swapped-in `f` with
// the same timestamps, and later writes would generate no event.
// </llm-prose>
#[test]
fn an_association_is_on_the_file_that_was_looked_at() {
    let cases = [
        ("f", Op::Write("root/p/f".into())),
        ("sub", Op::Create("root/p/sub/new".into())),
    ];
    // <llm-prose>
    // With `syncs_before` set to 1, the swap happens during the second sync, when the
    // first associations can settle.
    // </llm-prose>
    let cases = cases.iter().flat_map(|(file, write)| {
        [(true, 0), (true, 1), (false, 0), (false, 1)]
            .map(|(has_proc, syncs_before)| (*file, write, has_proc, syncs_before))
    });
    for (file, write, has_proc, syncs_before) in cases {
        for after in 0..24 {
            for back_after in 0..12 {
                let world = World::new(CaseRule::Sensitive, NANOSECOND);
                let make = |path: String| match file {
                    "f" => Op::Create(path.into()),
                    _ => Op::Mkdir(path.into()),
                };
                apply_and_settle(
                    &world,
                    &[
                        Op::Mkdir("root/p".into()),
                        Op::Mkdir("out/q".into()),
                        make(format!("root/p/{file}")),
                        make(format!("out/q/{file}")),
                    ],
                );
                world.borrow_mut().ports.has_proc = has_proc;
                let mut checker = Checker::new(&world, ports);
                checker.case = format!("{after}, {back_after}");
                check_and_settle(&world, &mut checker, syncs_before);
                let during = swap_for_a_moment("root/p", "out/q", after, back_after);
                checker.expect_round(during, SyncMode::Check);
                for _ in 0..3 {
                    apply_and_settle(&world, &[]);
                    checker.expect_round(Vec::new(), SyncMode::Check);
                }
                apply_and_settle(&world, slice::from_ref(write));
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

#[test]
fn an_association_that_was_never_made_is_noticed() {
    #[derive(Clone, Copy, Debug)]
    enum Reason {
        // <llm-prose>
        // `port_associate` still succeeds when the port is full, so gander has to count
        // used slots itself.
        // </llm-prose>
        PortIsFull(usize),
        // <llm-prose>
        // `port_associate` can fail silently while another process tries to unmount the
        // file system.
        // </llm-prose>
        FailsSilently(usize),
        MovedDuringCall(u32),
    }
    let files = ["root/d/a", "root/d/b", "root/d/c", "root/e/a"];
    let limits = (SPARE_PLACES - 1..SPARE_PLACES + 9).map(Reason::PortIsFull);
    let failures = (0..12).map(Reason::FailsSilently);
    for reason in limits.chain(failures).chain((0..40).map(Reason::MovedDuringCall)) {
        for written in files {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            for dir in ["root/d", "root/e"] {
                world.borrow_mut().apply(&Op::Mkdir(dir.into()));
            }
            world.borrow_mut().apply(&Op::Create("out/other".into()));
            apply_and_settle(&world, &files.map(|file| Op::Create(file.into())));
            let mut checker = Checker::new(&world, ports);
            checker.case = format!("{reason:?}, {written}");
            let during = match reason {
                Reason::PortIsFull(limit) => {
                    world.borrow_mut().ports.limit = limit;
                    Vec::new()
                }
                Reason::FailsSilently(count) => {
                    world.borrow_mut().ports.failing_silently = count;
                    Vec::new()
                }
                Reason::MovedDuringCall(after) => away_and_back(written, after, 1),
            };
            checker.expect_round(during, SyncMode::Check);
            for _ in 0..4 {
                apply_and_settle(&world, &[]);
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
            // <llm-prose>
            // The extra 3 paths are `root`, `d`, and `e`.
            // </llm-prose>
            let paths = files.len() + 3;
            let fitting = match reason {
                Reason::PortIsFull(limit) => {
                    limit.saturating_sub(SPARE_PLACES).min(paths)
                }
                Reason::FailsSilently(_) | Reason::MovedDuringCall(_) => paths,
            };
            let uncovered = checker.engine.uncovered().iter().count();
            assert_eq!(uncovered, paths - fitting, "{reason:?}");
            let replace = Op::Rename("out/other".into(), written.into());
            for change in [Op::Write(written.into()), Op::Write(written.into()), replace]
            {
                apply_and_settle(&world, &[change]);
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// Every file is replaced after the sync reads events, so each old file's event occupies a
// port slot until the next sync.
// </llm-prose>
#[test]
fn a_port_never_becomes_full() {
    const FILES: usize = 100;
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let file = |dir: &str, index| SimPath::from(format!("{dir}/{index:03}"));
    for index in 0..FILES {
        world.borrow_mut().apply(&Op::Create(file("root", index)));
        world.borrow_mut().apply(&Op::Create(file("out", index)));
    }
    apply_and_settle(&world, &[]);
    world.borrow_mut().ports.limit = SPARE_PLACES + FILES + 1;
    let mut checker = Checker::new(&world, ports);
    checker.expect_round(Vec::new(), SyncMode::Check);
    const CALLS_UNTIL_EVENTS_ARE_READ: u32 = 4;
    let during = (0..FILES).map(|index| {
        let after = if index == 0 { CALLS_UNTIL_EVENTS_ARE_READ } else { 0 };
        Scheduled::new(after, Op::Rename(file("out", index), file("root", index)))
    });
    checker.expect_round(during.collect(), SyncMode::Check);
    checker.expect_round(Vec::new(), SyncMode::Check);
    assert_eq!(world.borrow().ports.overflows, 0, "{}", world.borrow().log());
}

// <llm-prose>
// The port has room only for the root and the files, so new associations fit only after
// gander reads the old events.
// </llm-prose>
#[test]
fn a_full_port_has_room_for_files_that_have_changed() {
    const FILES: usize = 100;
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let file = |index| SimPath::from(format!("root/{index:03}"));
    let files: Vec<Op> = (0..FILES).map(|index| Op::Create(file(index))).collect();
    apply_and_settle(&world, &files);
    world.borrow_mut().ports.limit = SPARE_PLACES + FILES + 1;
    let mut checker = Checker::new(&world, ports);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let writes: Vec<Op> = (0..FILES).map(|index| Op::Write(file(index))).collect();
    apply_and_settle(&world, &writes);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let reasons: Vec<Uncovered> =
        checker.engine.uncovered().counts().keys().copied().collect();
    assert_eq!(reasons, [Uncovered::Unsettled]);
}

// <llm-prose>
// Both names are uncovered for their hard links and the full port. Gander must report the
// full port because raising the port's limit fixes it.
// </llm-prose>
#[test]
fn a_full_port_is_the_reason_for_a_file_with_links_too() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(
        &world,
        &[Op::Create("root/f".into()), Op::Link("root/f".into(), "root/g".into())],
    );
    world.borrow_mut().ports.limit = SPARE_PLACES + 1;
    let mut checker = Checker::new(&world, ports);
    for mode in [SyncMode::Events, SyncMode::Check, SyncMode::Crawl] {
        checker.expect_round(Vec::new(), mode);
        let refused =
            checker.engine.uncovered().counts().get(&Uncovered::Refused(EAGAIN));
        assert_eq!(refused, Some(&2), "{mode:?}");
        apply_and_settle(&world, &[]);
    }
}

// <llm-prose>
// Gander doesn't associate files with more than eight hard links, though background
// checks still stat them like any multi-link file.
// </llm-prose>
#[test]
fn a_file_with_many_links_isnt_watched() {
    const MOST: usize = 8;
    let (world, mut checker) = settled_tree();
    let link = |index: usize| SimPath::from(format!("root/d/{index}"));
    let links = |links: usize| (1..links).map(link);
    let mut check = |changes: Vec<Op>, count: usize| {
        for change in changes {
            world.borrow_mut().apply(&change);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        check_and_settle(&world, &mut checker, 3);
        for path in links(count).chain([SimPath::from("root/d/f")]) {
            let path = path.relative_to_root().expect("the link is in the root");
            let is_watched =
                checker.engine.platform().platform.association_id(&path).is_some();
            assert_eq!(is_watched, count <= MOST, "{path:?} with {count} links");
            assert!(checker.engine.uncovered().get(&path).is_some());
        }
        for write in [Op::Write(link(1)), Op::Write("root/d/f".into())] {
            world.borrow_mut().apply(&write);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    };
    let add = |from: usize, to: usize| {
        (from..to).map(|index| Op::Link("root/d/f".into(), link(index))).collect()
    };
    check(add(1, MOST), MOST);
    check(add(MOST, MOST + 4), MOST + 4);
    check((MOST..MOST + 4).map(|index| Op::Remove(link(index))).collect(), MOST);
}

// <llm-prose>
// During the sync that checks associations (see `Ports::settle`), either the kernel runs
// out of memory or a failed unmount removes associations.
// </llm-prose>
#[test]
fn an_association_that_ends_while_it_is_checked_is_noticed() {
    let attempt = |stalls| Scheduled {
        removal_stalls: Some(stalls),
        ..Scheduled::new(0, Op::FailToUnmount)
    };
    let failure = |failure, count| Scheduled::new(0, Op::FailInPorts(failure, count));
    let failures: Vec<Scheduled> =
        (1..4).map(|count| failure(PortFailure::Allocation, count)).collect();
    let problems = failures.into_iter().chain((1..20).map(attempt));
    // <llm-prose>
    // An unmount attempt removes associations one at a time, so this limit lets gander
    // handle some events while the kernel is still removing others.
    // </llm-prose>
    let often = Limits { paths_between_events: 1, ..Limits::default() };
    let problems = problems.flat_map(|problem| {
        [Limits::default(), often].map(|limits| (problem.clone(), limits))
    });
    for (problem, limits) in problems {
        for after in 0..40 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            apply_and_settle(
                &world,
                &[
                    Op::Mkdir("root/d".into()),
                    Op::Create("root/d/f".into()),
                    Op::Create("root/f".into()),
                ],
            );
            let mut checker = Checker::new(&world, ports);
            checker.set_limits(limits);
            checker.case = format!("{problem:?}, {after}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &[]);
            let during = vec![Scheduled { after_calls: after, ..problem.clone() }];
            checker.expect_round(during, SyncMode::Check);
            world.borrow_mut().ports.failing_allocations = 0;
            let has_failed = world.borrow().ports.has_unseen_failures();
            for index in 0..4 {
                checker.expect_round(Vec::new(), SyncMode::Check);
                if index == 0 && has_failed {
                    let reason = CrawlReason::EventsLost(LossReason::OutOfMemory);
                    assert_eq!(checker.engine.last_crawl(), Some(reason));
                }
                apply_and_settle(&world, &[]);
            }
            assert_eq!(
                checker.engine.uncovered().iter().count(),
                0,
                "{problem:?}, {after}"
            );
            for op in [
                Op::Write("root/d/f".into()),
                Op::Write("root/f".into()),
                Op::Create("root/d/new".into()),
                Op::Create("root/new".into()),
            ] {
                apply_and_settle(&world, &[op]);
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// To check an association, gander creates a second one and removes the first. Either
// change below can leave it without an event:
//
// - `write`: removing the first association drops the write's event, and the kernel skips
//   the timestamp comparison that should make up for it.
// - `lock_out`: `port_associate` creates no association while search permission is
//   removed.
// </llm-prose>
#[test]
fn a_change_while_associations_are_checked_is_noticed() {
    let write = || {
        let fails = Op::FailInPorts(PortFailure::Comparison, 1);
        vec![Scheduled::new(0, Op::Write("root/d/f".into())), Scheduled::new(0, fails)]
    };
    let chmod = |after, mode| {
        Scheduled::new(after, Op::Chmod("root/d".into(), Permissions::new(mode)))
    };
    let lock_out = || vec![chmod(0, 0o600), chmod(1, 0o755)];
    for changes in [write(), lock_out()] {
        for after in 0..40 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().apply(&Op::Mkdir("root/d".into()));
            apply_and_settle(&world, &[Op::Create("root/d/f".into())]);
            let mut checker = Checker::new(&world, ports);
            checker.case = format!("{changes:?}, {after}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &[]);
            let mut during = changes.clone();
            during[0].after_calls = after;
            checker.expect_round(during, SyncMode::Check);
            world.borrow_mut().ports.failing_comparisons = 0;
            check_and_settle(&world, &mut checker, 4);
            apply_and_settle(&world, &[Op::Write("root/d/f".into())]);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// Because of an illumos defect, creating a file generates an event only if it advances
// the directory's mtime. Each case leaves `d`'s mtime ahead of the system clock.
// </llm-prose>
#[test]
fn a_file_that_is_created_without_an_event_is_noticed() {
    const HALF_A_SECOND: Duration = Duration::from_millis(500);
    let minutes = |count: u64| Duration::from_secs(60 * count);
    let dir = || SimPath::from("root/d");
    for (before, after) in [
        (Op::SetMtimeAhead(dir(), minutes(60)), Vec::new()),
        (Op::Chmod(dir(), Permissions::new(0o700)), vec![minutes(60)]),
        // <llm-prose>
        // Each setback is too small for gander to notice alone, but together they move
        // the system clock back 100 seconds, past `d`'s mtime.
        // </llm-prose>
        (Op::SetMtimeAhead(dir(), Duration::from_secs(80)), vec![HALF_A_SECOND; 200]),
    ] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Mkdir(dir()), before]);
        let mut checker = Checker::new(&world, ports);
        check_and_settle(&world, &mut checker, 3);
        for setback in after {
            world.borrow_mut().apply(&Op::TurnBackClock(setback));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        for name in ["root/d/one", "root/d/two"] {
            apply_and_settle(&world, &[Op::Create(name.into())]);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// `d/f` is the same file at the same path, but its association was made through the old
// `d`.
// </llm-prose>
#[test]
fn a_file_that_follows_its_directorys_name_is_watched_again() {
    let e = rel("e");
    let mut found_early = 0;
    let runs = 0..12;
    for replaced_after in runs.clone() {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mkdir = |path: &str| Op::Mkdir(path.into());
        let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
        apply_and_settle(&world, &[mkdir("root/d"), Op::Create("root/d/f".into())]);
        let mut checker = Checker::new(&world, ports);
        check_and_settle(&world, &mut checker, 2);
        let changes =
            [rename("root/d", "root/e"), mkdir("root/d"), rename("root/e/f", "root/d/f")];
        let after = iter::once(replaced_after).chain(iter::repeat(0));
        let during = after.zip(changes).map(|(after, op)| Scheduled::new(after, op));
        checker.expect_round(during.collect(), SyncMode::Events);
        found_early += usize::from(checker.store.get(&e).is_some());
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Events);
        }
    }
    assert!(
        found_early > 0 && found_early < runs.len(),
        "the changes race with the sync"
    );
}

#[test]
fn a_settled_path_is_statted_once() {
    let (world, mut checker) = settled_tree();
    world.borrow_mut().apply(&Op::Chmod("root/f".into(), Permissions::new(0o600)));
    let before = world.borrow().looks.stats;
    checker.expect_round(Vec::new(), SyncMode::Events);
    let stats = world.borrow().looks.stats - before;
    // <llm-prose>
    // The root takes one stat, and `root/f` takes two because it needs a new association.
    // </llm-prose>
    assert_eq!(stats, 3, "{}", world.borrow().log());
}

// <llm-prose>
// Gander can't keep the mount hint, so it records a loss. A background sync can settle
// the root's association again, but the loss must stay until a crawl runs.
// </llm-prose>
#[test]
fn a_path_can_settle_again_while_a_loss_is_noted() {
    let (world, mut checker) = settled_tree();
    let limits =
        Limits { paths_between_events: 1, pending_paths: Some(0), ..Limits::default() };
    checker.set_limits(limits);
    let root = RelPath::root();
    let is_settled = |checker: &Checker<Ports<_, _>>| {
        checker.engine.platform().platform.is_settled(&root)
    };

    const CALLS_UNTIL_EVENTS_ARE_READ: u32 = 4;
    let mount = Op::Mount("root/d".into());
    let during = vec![Scheduled::new(CALLS_UNTIL_EVENTS_ARE_READ, mount)];
    checker.expect_round(during, SyncMode::Crawl);
    let loss = checker.engine.lost_events();
    let reason = loss.map(|loss| loss.reason);
    assert_eq!(reason, Some(LossReason::TooManyPaths));
    assert_eq!(checker.engine.uncovered().get(&root), None);
    assert!(!is_settled(&checker));

    apply_and_settle(&world, &[]);
    for _ in 0..2 {
        checker.expect_round(Vec::new(), SyncMode::EventsOnly);
        assert!(is_settled(&checker));
        assert_eq!(checker.engine.lost_events(), loss);
    }
    checker.expect_round(Vec::new(), SyncMode::Events);
    assert_eq!(checker.engine.lost_events(), None);
    let crawl = checker.engine.last_crawl();
    assert_eq!(crawl, Some(CrawlReason::EventsLost(LossReason::TooManyPaths)));
}

// <llm-prose>
// It is enough if either the counter or the mount table is unreadable, so the test makes
// only one of them unreadable rather than both.
// </llm-prose>
#[test]
fn nothing_settles_without_the_signs_of_lost_events() {
    for (has_counter, has_mount_table) in [(false, true), (true, false)] {
        let (world, mut checker) = settled_tree();
        let reason = Some(CrawlReason::EventsLost(LossReason::LossUnknown(EIO)));
        world.borrow_mut().ports.has_counter = has_counter;
        world.borrow_mut().ports.has_mount_table = has_mount_table;
        for _ in 0..3 {
            checker.expect_round(Vec::new(), SyncMode::Check);
            assert_eq!(checker.engine.uncovered().iter().count(), 4);
            assert_eq!(checker.engine.last_crawl(), reason);
            apply_and_settle(&world, &[]);
        }
        world.borrow_mut().ports.has_counter = true;
        world.borrow_mut().ports.has_mount_table = true;
        checker.expect_round(Vec::new(), SyncMode::Check);
        let reason = CrawlReason::EventsLost(LossReason::SystemCall(EIO));
        assert_eq!(checker.engine.last_crawl(), Some(reason));
        apply_and_settle(&world, &[]);
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(checker.engine.last_crawl(), None);
        assert_eq!(checker.engine.uncovered().iter().count(), 0);
    }
}

fn settled_tree() -> (SharedWorld, Checker<Ports<SimDirs, SimPorts>>) {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world
        .borrow_mut()
        .apply_all(&[Op::Mkdir("root/d".into()), Op::Create("root/d/f".into())]);
    apply_and_settle(&world, &[Op::Create("root/f".into())]);
    let mut checker = Checker::new(&world, ports);
    check_and_settle(&world, &mut checker, 2);
    assert_eq!(checker.engine.uncovered().iter().count(), 0, "everything has settled");
    (world, checker)
}

// --- Mounts and rollbacks ---

// <llm-prose>
// Because the port is full, the kernel drops the mount and unmount events.
// </llm-prose>
#[test]
fn a_mount_without_an_event_is_noticed() {
    for mount_point in ["root/d", "root/d/f", "root/f"] {
        let (world, mut checker) = settled_tree();
        checker.case = mount_point.to_owned();
        for op in [Op::Mount(mount_point.into()), Op::Unmount(mount_point.into())] {
            {
                let ports = &mut world.borrow_mut().ports;
                ports.limit = ports.association_count();
            }
            world.borrow_mut().apply(&op);
            world.borrow_mut().ports.limit = usize::MAX;
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// `root/remote` is on a network file system, with a local volume mounted at
// `root/remote/d`. Creating a file in `d` generates no event because `d`'s mtime is
// ahead, so only the event for the new mtime tells gander to look.
// </llm-prose>
#[test]
fn a_local_volume_in_a_remote_directory_has_events() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    // <llm-prose>
    // `SimFs::has_remote_dirs` makes the first created directory remote.
    // </llm-prose>
    world.borrow_mut().fs.has_remote_dirs = true;
    let made = [
        Op::Mkdir("root/remote".into()),
        Op::Mkdir("root/remote/d".into()),
        Op::Mount("root/remote/d".into()),
    ];
    world.borrow_mut().apply_all(&made);
    let mut checker = Checker::new(&world, ports);
    check_and_settle(&world, &mut checker, 3);
    let uncovered = checker.engine.uncovered();
    assert_eq!(uncovered.get(&rel("remote")), Some(Uncovered::NoEvents));
    assert_eq!(uncovered.get(&rel("remote/d")), None, "the local volume is covered");
    let ahead = Op::SetMtimeAhead("root/remote/d".into(), Duration::from_secs(1));
    let changes = [ahead, Op::Create("root/remote/d/f".into())];
    world.borrow_mut().apply_all(&changes);
    checker.expect_round(Vec::new(), SyncMode::Events);
}

// <llm-prose>
// With `pending_paths: Some(0)`, gander crawls and finds no difference, so everything
// still has to get a new tick.
// </llm-prose>
#[test]
fn a_file_system_that_looks_the_same_is_noticed_if_it_is_watched() {
    let mount_points = [
        ("root/d", vec!["root/d", "root/d/f"]),
        ("root/d/f", vec!["root/d/f"]),
        ("root/f", vec!["root/f"]),
    ];
    let cases = mount_points.iter().flat_map(|(mount_point, files)| {
        [None, Some(0)].map(|pending_paths| (*mount_point, files, pending_paths))
    });
    for (mount_point, files, pending_paths) in cases {
        let (world, mut checker) = settled_tree();
        checker.case = mount_point.to_owned();
        world.borrow_mut().apply(&Op::Mount(mount_point.into()));
        for _ in 0..3 {
            apply_and_settle(&world, &[]);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        let stats = || -> Vec<Stat> {
            let fs = &world.borrow().fs;
            let entries = files.iter().map(|file| fs.dirent(&SimPath::from(*file)));
            entries
                .map(|entry| fs.stat_inode(entry.expect("the file is there").ino))
                .collect()
        };
        let stats_before = stats();
        let before = checker.store.now();
        // <llm-prose>
        // `ports` lets the simulation reuse a deleted file's inode number only after the
        // system clock advances.
        // </llm-prose>
        for _ in 0..2 {
            world.borrow_mut().apply_all(&[
                Op::Unmount(mount_point.into()),
                Op::AdvanceClock(NANOSECOND),
                Op::Mount(mount_point.into()),
            ]);
        }
        assert_eq!(stats(), stats_before, "the files look the same");
        checker.set_limits(Limits { pending_paths, ..Limits::default() });
        checker.expect_round(Vec::new(), SyncMode::Check);
        for file in files {
            let path = SimPath::from(*file).relative_to_root();
            let path = path.expect("the file is in the root");
            let record = checker.store.record(&path).expect("the file is there");
            let is_new = record.changed().tick > before;
            assert!(is_new, "{mount_point}, {pending_paths:?}: {file} has its old tick");
        }
    }
}

// <llm-prose>
// `zfs rollback` generates no events. The only sign is that the mount table's mtime
// changes.
// </llm-prose>
#[test]
fn a_rollback_is_noticed() {
    let changes = [
        Op::Write("root/f".into()),
        Op::Write("root/d/f".into()),
        Op::Remove("root/d/f".into()),
        Op::Rename("root/d".into(), "root/e".into()),
        Op::Create("root/d/new".into()),
        Op::Mkdir("root/e".into()),
        Op::Chmod("root/f".into(), Permissions::new(0o600)),
    ];
    for change in changes {
        for after in iter::once(None).chain((0..30).map(Some)) {
            let (world, mut checker) = settled_tree();
            checker.case = format!("{change:?}, {after:?}");
            world.borrow_mut().apply_all(&[Op::TakeSnapshot, change.clone()]);
            check_and_settle(&world, &mut checker, 3);
            let during = match after {
                Some(after) => vec![Scheduled::new(after, Op::RollBack)],
                None => {
                    world.borrow_mut().apply(&Op::RollBack);
                    Vec::new()
                }
            };
            checker.expect_round(during, SyncMode::Check);
            check_and_settle(&world, &mut checker, 3);
            for file in ["root/f", "root/d/f"] {
                world.borrow_mut().apply(&Op::Write(file.into()));
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// The rollback restores `d`'s timestamps, and no event carries a name.
// </llm-prose>
#[test]
fn a_directory_whose_names_may_have_changed_is_reported() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
    let mut checker = Checker::new(&world, ports);
    check_and_settle(&world, &mut checker, 2);
    let before = checker.store.now();
    let changes = [Op::TakeSnapshot, Op::Create("root/d/x".into()), Op::RollBack];
    world.borrow_mut().apply_all(&changes);
    checker.expect_round(Vec::new(), SyncMode::Events);
    assert_eq!(changed_since(&checker.store, before), BTreeSet::from([rel("d")]));
}

// --- Clocks that are set back ---

// <llm-prose>
// Nothing else would lead the next sync to `d/new`, because creating it generates no
// event, `d` had already settled, and the root looks unchanged.
// </llm-prose>
#[test]
fn a_clock_that_was_set_back_isnt_forgotten_if_a_sync_fails() {
    for failing_call in 1..24 {
        let (world, mut checker) = settled_tree();
        checker.case = format!("{failing_call}");
        world.borrow_mut().apply(&Op::AdvanceClock(A_DAY));
        world.borrow_mut().apply(&Op::Create("root/d/recent".into()));
        check_and_settle(&world, &mut checker, 3);
        world.borrow_mut().apply_all(&[
            Op::TurnBackClock(Duration::from_secs(3_600)),
            Op::Create("root/d/new".into()),
        ]);
        world.borrow_mut().fail_call(failing_call, EMFILE);
        checker.expect_faulted_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().clear_faults();
        apply_and_settle(&world, &[]);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// At -500 ppm, an hour's drift is 1.8 seconds, which exceeds what gander ignores, so that
// case syncs every 15 minutes.
// </llm-prose>
#[test]
fn slow_drift_is_no_reason_to_read_the_tree() {
    let hour = Duration::from_secs(3_600);
    for (drift, pause) in [(-20, hour), (-100, hour), (-500, hour / 4), (500, hour)] {
        let (world, mut checker) = settled_tree();
        world.borrow_mut().fs.clock_drift = PartsPerMillion(drift);
        checker.case = format!("{drift} ppm");
        let days = 30;
        for _ in 0..days * 24 * hour.as_secs() / pause.as_secs() {
            world.borrow_mut().apply(&Op::AdvanceClock(pause));
            checker.expect_round(Vec::new(), SyncMode::Check);
            assert_eq!(checker.engine.uncovered().iter().count(), 0, "{drift} ppm");
        }
    }
}

// <llm-prose>
// Ignoring a setback of up to 1.5 seconds after a day is safe because a directory settles
// only once its mtime is two seconds old.
// </llm-prose>
#[test]
fn a_setback_after_a_quiet_day_is_noticed() {
    let most_ignored = Duration::from_millis(1_500);
    for (setback, is_noticed) in
        [(most_ignored, false), (most_ignored + NANOSECOND, true), (A_DAY / 2, true)]
    {
        let (world, mut checker) = settled_tree();
        checker.case = format!("{setback:?}");
        world
            .borrow_mut()
            .apply_all(&[Op::AdvanceClock(A_DAY), Op::TurnBackClock(setback)]);
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(
            checker.engine.uncovered().iter().count() != 0,
            is_noticed,
            "{setback:?}"
        );
    }
}

// <llm-prose>
// The drift allowance depends on the time since the last sync (see `ClockWatch::check`).
// If it grew with total running time instead, it would hide each setback here.
// </llm-prose>
#[test]
fn many_small_setbacks_are_noticed() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
    let ahead = A_DAY + Duration::from_secs(80);
    world.borrow_mut().apply(&Op::SetMtimeAhead("root/d".into(), ahead));
    let mut checker = Checker::new(&world, ports);
    checker.expect_round(Vec::new(), SyncMode::Check);
    world.borrow_mut().apply(&Op::AdvanceClock(A_DAY));
    check_and_settle(&world, &mut checker, 4);
    assert_eq!(checker.engine.uncovered().iter().count(), 0, "everything has settled");
    for _ in 0..200 {
        world.borrow_mut().apply_all(&[
            Op::AdvanceClock(Duration::from_millis(1)),
            Op::TurnBackClock(Duration::from_millis(500)),
        ]);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
    world.borrow_mut().apply(&Op::Create("root/d/new".into()));
    checker.expect_round(Vec::new(), SyncMode::Check);
}

// <llm-prose>
// In some runs, the system clock jumps ahead while `d` settles. Gander must measure the
// setback from after that jump, or it would look smaller than it is.
// </llm-prose>
#[test]
fn a_setback_right_before_a_quiet_day_is_noticed() {
    let millis = Duration::from_millis;
    for ahead in [millis(0), millis(400), millis(999)] {
        for setback in (0..20).map(|step| millis(1_400 + 100 * step)) {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let age = LONG_ENOUGH_TO_SETTLE - millis(2_001) + ahead;
            apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
            world.borrow_mut().apply(&Op::SetMtimeAhead("root/d".into(), age));
            let mut checker = Checker::new(&world, ports);
            checker.case = format!("{ahead:?}, {setback:?}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &[]);
            // <llm-prose>
            // After one call, gander has compared the system clock with uptime, but
            // hasn't statted `d` yet.
            // </llm-prose>
            let during = vec![Scheduled::new(1, Op::SetClockAhead(ahead))];
            checker.expect_round(during, SyncMode::Check);
            world.borrow_mut().apply_all(&[
                Op::TurnBackClock(setback),
                Op::Create("root/d/new".into()),
                Op::AdvanceClock(A_DAY),
            ]);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// `d`'s mtime is in the future, and the system clock jumps past it mid-sync. Gander must
// not settle `d` then, because once the system clock is set back, creating a file in `d`
// generates no event.
// </llm-prose>
#[test]
fn a_directory_doesnt_settle_while_the_clock_is_ahead() {
    let minutes = |count: u64| Duration::from_secs(60 * count);
    for after in 0..24 {
        for back_after in 0..12 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            apply_and_settle(
                &world,
                &[
                    Op::Mkdir("root/d".into()),
                    Op::SetMtimeAhead("root/d".into(), minutes(30)),
                ],
            );
            let mut checker = Checker::new(&world, ports);
            checker.case = format!("{after}, {back_after}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &[]);
            let during = vec![
                Scheduled::new(after, Op::SetClockAhead(minutes(60))),
                Scheduled::new(back_after, Op::TurnBackClock(minutes(60))),
            ];
            checker.expect_round(during, SyncMode::Check);
            world.borrow_mut().apply(&Op::Create("root/d/new".into()));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// --- What an answer owes ---

// <llm-prose>
// A name comes and goes in `d` while `d`'s timestamps stay the same. If `d`'s association
// settles before gander reads the event, gander discards it.
// </llm-prose>
#[test]
fn a_check_reports_a_directory_whose_event_was_thrown_away() {
    throw_event_of_directory_away(|_| {}).expect("each check reports `d`");
}

pub fn throw_event_of_directory_away(
    plant_mistake: fn(&mut Checker<Ports<SimDirs, SimPorts>>),
) -> Result<(), String> {
    for after_calls in 0..40 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().apply(&Op::Mkdir("root/d".into()));
        let mut checker = Checker::new(&world, ports);
        plant_mistake(&mut checker);
        checker.case = format!("{after_calls}");
        checker.expect_round(Vec::new(), SyncMode::Events);
        world.borrow_mut().apply(&Op::Create("root/a".into()));
        let during = vec![
            Scheduled::new(after_calls, Op::Create("root/d/new".into())),
            Scheduled::new(0, Op::Remove("root/d/new".into())),
            Scheduled::new(0, Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)),
        ];
        for (during, mode) in [
            (during, SyncMode::Events),
            (Vec::new(), SyncMode::Events),
            (Vec::new(), SyncMode::Check),
        ] {
            checker.round(during, mode)?;
        }
    }
    Ok(())
}

// <llm-prose>
// Gander discards the event for a replaced name, and a rollback restores the old
// timestamps, so it's a known limit that no result mentions the change.
// </llm-prose>
#[test]
fn a_rollback_can_hide_a_change_whose_event_was_thrown_away() {
    for after_calls in 0..40 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[
                Op::Mkdir("root/a".into()),
                Op::Create("root/a/a".into()),
                Op::Create("out/a".into()),
                Op::Chmod("root/a".into(), Permissions::new(0o100)),
            ],
        );
        let mut checker = Checker::new(&world, ports);
        checker.case = format!("{after_calls}");
        check_and_settle(&world, &mut checker, 1);
        world.borrow_mut().apply(&Op::TakeSnapshot);
        let rename = Op::Rename("out/a".into(), "root/a/a".into());
        checker.expect_round(vec![Scheduled::new(after_calls, rename)], SyncMode::Check);
        world.borrow_mut().apply(&Op::RollBack);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// `port_associate` reported success on `a` but created no association, and an I/O error
// makes gander remove the second one created to verify it. If a volume is mounted and
// unmounted on `a` in between, any event is lost and `a` looks the same (a known limit).
// </llm-prose>
#[test]
fn a_volume_can_come_and_go_while_gander_settles() {
    for mounted in 0..40 {
        for unmounted in 0..6 {
            for failing in 1..40 {
                let world = World::new(CaseRule::Sensitive, NANOSECOND);
                let setup = [Op::Mkdir("root/a".into()), Op::Create("root/a/a".into())];
                apply_and_settle(&world, &setup);
                world.borrow_mut().ports.failing_silently = 2;
                let mut checker = Checker::new(&world, ports);
                checker.case = format!("{mounted}, {unmounted}, {failing}");
                let limits = Limits { paths_between_events: 2, ..Limits::default() };
                checker.set_limits(limits);
                check_and_settle(&world, &mut checker, 1);
                apply_and_settle(&world, &[Op::Mkdir("root/b".into())]);
                world.borrow_mut().fail_call(failing, EIO);
                let during = vec![
                    Scheduled::new(mounted, Op::Mount("root/a".into())),
                    Scheduled::new(unmounted, Op::Unmount("root/a".into())),
                ];
                checker.expect_faulted_round(during, SyncMode::Normal);
                world.borrow_mut().clear_faults();
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// `a` can't be listed, so gander watches it again in each sync and removes the association
// after the listing has failed. Without `/proc`, `port_associate` gets the path, so if a volume
// was just mounted on `a`, the association is on the volume, and its event is lost. Once the
// volume is gone, `a` looks the same as before.
// </llm-prose>
#[test]
fn a_volume_can_come_and_go_on_an_unreadable_directory() {
    for mounted in 0..20 {
        for unmounted in 0..12 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().ports.has_proc = false;
            let unreadable = Op::Chmod("root/a".into(), Permissions::new(0));
            apply_and_settle(&world, &[Op::Mkdir("root/a".into()), unreadable]);
            let mut checker = Checker::new(&world, ports);
            checker.case = format!("{mounted}, {unmounted}");
            check_and_settle(&world, &mut checker, 2);
            let during = vec![
                Scheduled::new(mounted, Op::Mount("root/a".into())),
                Scheduled::new(unmounted, Op::Unmount("root/a".into())),
            ];
            checker.expect_round(during, SyncMode::Normal);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// Deleting `a` fails, but its event arrives first, and gander discards it when replacing
// `a`'s association.
// </llm-prose>
#[test]
fn a_removal_that_fails_is_no_change() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().ports.failing_silently = 2;
    world.borrow_mut().apply_all(&[Op::FailToUnmount, Op::FailToUnmount]);
    let mut checker = Checker::new(&world, ports);
    let limits = Limits { paths_between_events: 1, ..Limits::default() };
    checker.set_limits(limits);
    let mounted_during_sync = vec![
        Scheduled::new(0, Op::Create("root/a".into())),
        Scheduled {
            reported_late: Some(2),
            ..Scheduled::new(0, Op::Mount("root/a".into()))
        },
        Scheduled {
            entered_early: Some(5),
            ..Scheduled::new(0, Op::Create("root/b".into()))
        },
    ];
    checker.expect_round(mounted_during_sync, SyncMode::Normal);
    let attempted_during_sync = vec![
        Scheduled::new(0, Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)),
        Scheduled::new(0, Op::FailToUnmount),
        Scheduled {
            entered_early: Some(3),
            reported_late: Some(2),
            ..Scheduled::new(0, Op::Create("out/a".into()))
        },
        Scheduled::new(2, Op::Remove("root/a".into())),
        Scheduled::new(0, Op::Create("root/A".into())),
    ];
    checker.expect_round(attempted_during_sync, SyncMode::Normal);
    checker.expect_round(Vec::new(), SyncMode::Check);
}
