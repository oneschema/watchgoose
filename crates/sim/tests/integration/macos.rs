// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{
        A_DAY, ENOMEM, Fault, LONG_ENOUGH_TO_SETTLE, NANOSECOND, apply_and_settle,
        changed_since, check_and_settle, deleted_since, lose_events, owed_after, rel,
        swap_for_a_moment,
    },
    platforms::{
        inotify::inotify,
        macos::{BusyStream, SilentStream, fsevents, macos, neighbor},
        ports::ports,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    slice,
    time::Duration,
};
use watchgoose_core::{
    directory_fds::DirectoryFds,
    engine::{CrawlReason, Engine, Limits, RootUnavailable, SyncMode},
    fsevents::Fsevents,
    path::RelPath,
    platform::LossReason,
    stat::{DeviceId, Permissions},
    store::{Store, UnixTime, Visibility},
    uncovered::Uncovered,
};
use watchgoose_sim::{
    check::{Checker, coverage::looks_at, seen::check_names},
    dirs::SimDirs,
    fs::{CaseRule, Descriptor, EIO, EMFILE, ENOENT, Op, ino_of},
    fsevents::{MissingEvents, SimStream, Spelling},
    kqueue::{KqueueKernel, QueueId, SimKqueue},
    path::SimPath,
    platform::SimPlatform,
    world::{Scheduled, SharedWorld, System, World},
};

// --- Reading a directory while it changes ---

#[test]
fn a_directory_that_was_away_is_read_again() {
    check_directory_that_was_away(CaseRule::Sensitive, inotify);
    check_directory_that_was_away(CaseRule::Insensitive, |world| {
        world.borrow_mut().fsevents.spelling = Spelling::Swapped;
        fsevents(world)
    });
    for fds in [0, 1, usize::MAX] {
        check_directory_that_was_away(CaseRule::Sensitive, |world| {
            world.borrow_mut().fsevents.missing = MissingEvents::Everything;
            macos(world, DirectoryFds::at_most(fds))
        });
    }
}

fn check_directory_that_was_away<P, F>(case: CaseRule, platform: F)
where
    P: SimPlatform,
    F: Fn(SharedWorld) -> P,
{
    for swapped_after in 0..24 {
        for back_after in 0..12 {
            let world = World::new(case, NANOSECOND);
            world.borrow_mut().apply_all(&[
                Op::Mkdir("root/d".into()),
                Op::Mkdir("root/d/sub".into()),
                Op::Create("root/d/sub/file".into()),
                Op::Mkdir("out/other".into()),
                Op::Mkdir("out/other/sub".into()),
                Op::Create("out/other/sub/another".into()),
                Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            ]);
            let mut checker = Checker::new(&world, &platform);
            let during =
                swap_for_a_moment("root/d", "out/other", swapped_after, back_after);
            checker.case = format!("{swapped_after}, {back_after}");
            checker.expect_round(during, SyncMode::Check);
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// When gander stats `c` while `root/d` is exchanged away, it records `out/other/sub/c`
// instead. Only the events or kqueue notes from the exchanges can make it stat `c` again.
// </llm-prose>
#[test]
fn a_file_that_was_read_from_another_directory_is_read_again() {
    for fds in [0, 1, 2, usize::MAX] {
        for swapped_after in 0..24 {
            for back_after in 0..12 {
                let world = World::new(CaseRule::Sensitive, NANOSECOND);
                apply_and_settle(
                    &world,
                    &[
                        Op::Mkdir("root/d".into()),
                        Op::Mkdir("root/d/sub".into()),
                        Op::Create("root/d/sub/c".into()),
                        Op::Mkdir("out/other".into()),
                        Op::Mkdir("out/other/sub".into()),
                        Op::Create("out/other/sub/c".into()),
                    ],
                );
                let mut checker = Checker::new(&world, |world| {
                    macos(world, DirectoryFds::at_most(fds))
                });
                checker.case = format!("{fds}");
                checker.expect_round(Vec::new(), SyncMode::Check);
                apply_and_settle(&world, &[Op::Write("root/d/sub/c".into())]);
                let swap = |a: &str, b: &str| Op::Exchange(a.into(), b.into());
                let during = vec![
                    Scheduled::new(swapped_after, swap("root/d", "out/other")),
                    Scheduled::new(back_after, swap("root/d", "out/other")),
                ];
                checker.expect_round(during, SyncMode::Check);
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
}

// <llm-prose>
// Random tests rarely fail two calls on one directory. After a second `ENOENT` there,
// gander marks the directory uncovered rather than listing it again, which could
// otherwise loop forever.
// </llm-prose>
#[test]
fn any_two_failed_calls_are_recovered_from() {
    fn try_pairs<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        const CALLS: u64 = 36;
        let fault = |call| [ENOENT, EIO].map(|error| Fault { call, error });
        let pairs = (1..CALLS)
            .flat_map(|first| (first + 1..=CALLS).map(move |second| [first, second]))
            .flat_map(|[first, second]| {
                fault(first).into_iter().flat_map(move |a| fault(second).map(|b| [a, b]))
            });
        for faults in pairs {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().logging = false;
            world.borrow_mut().apply_all(&[
                Op::Mkdir("root/a".into()),
                Op::Create("root/a/a".into()),
                Op::Create("root/a/b".into()),
                Op::Create("root/b".into()),
            ]);
            for fault in faults {
                world.borrow_mut().fail_call(fault.call, fault.error);
            }
            let mut checker = Checker::new(&world, platform);
            checker
                .unchecked_round(Vec::new(), SyncMode::Check)
                .and_then(|()| {
                    world.borrow_mut().clear_faults();
                    checker.round(Vec::new(), SyncMode::Check)
                })
                .unwrap_or_else(|message| panic!("{faults:?}: {message}"));
        }
    }
    try_pairs(inotify);
    try_pairs(ports);
    try_pairs(fsevents);
    try_pairs(|world| macos(world, DirectoryFds::at_most(3)));
}

// --- Late and missing events ---

// <llm-prose>
// On macOS, a cookie event can overtake an earlier write's event, which is a known limit
// in `docs/design.md`.
// </llm-prose>
#[test]
fn a_change_whose_event_is_missing_is_found_later() {
    for (cookie_overtakes, missing, repaired_by) in [
        (usize::MAX, MissingEvents::Nothing, SyncMode::Check),
        (usize::MAX, MissingEvents::Nothing, SyncMode::Crawl),
        (0, MissingEvents::Everything, SyncMode::Crawl),
    ] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let path = rel("a");
        world.borrow_mut().apply(&Op::Create("root/a".into()));
        world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().fsevents.cookie_overtakes = cookie_overtakes;
        world.borrow_mut().fsevents.missing = missing;
        world.borrow_mut().apply_all(&[
            Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            Op::Write("root/a".into()),
        ]);

        let before = checker.store.get(&path);
        let outcome = checker.round(Vec::new(), SyncMode::Check);
        outcome.expect("the view is consistent");
        assert_eq!(checker.engine.last_crawl(), None);
        assert_eq!(checker.store.get(&path), before, "the write is missed");

        world.borrow_mut().fsevents.cookie_overtakes = 0;
        checker.round(Vec::new(), repaired_by).expect("the write is found");
        let crawl = match repaired_by {
            SyncMode::Crawl => Some(CrawlReason::Requested),
            SyncMode::Normal
            | SyncMode::Check
            | SyncMode::Events
            | SyncMode::EventsOnly => None,
        };
        assert_eq!(checker.engine.last_crawl(), crawl);
    }
}

// <llm-prose>
// Only the event for `d/b` arrives in time. A listing of `d` doesn't reveal that `a` was
// replaced, so without a kqueue gander has to stat `a` too.
// </llm-prose>
#[test]
fn a_replacement_is_found_although_only_another_name_has_an_event() {
    #[derive(Clone, Copy, Debug)]
    enum Event {
        Late,
        // <llm-prose>
        // The `EventsOnly` sync already recorded `d`'s new metadata, so the check sees no
        // change to `d`.
        // </llm-prose>
        MissingInBackground,
    }
    for event in [Event::Late, Event::MissingInBackground] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let settle = Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE);
        world.borrow_mut().apply_all(&[
            Op::Mkdir("root/d".into()),
            Op::Create("root/d/a".into()),
            Op::Create("out/x".into()),
            settle.clone(),
        ]);
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        match event {
            Event::Late => world.borrow_mut().fsevents.cookie_overtakes = 1,
            Event::MissingInBackground => {
                world.borrow_mut().fsevents.missing = MissingEvents::EveryOther;
            }
        }
        world.borrow_mut().apply_all(&[
            Op::Create("root/d/b".into()),
            Op::Rename("out/x".into(), "root/d/a".into()),
            settle.clone(),
        ]);
        let outcome = match event {
            Event::Late => Ok(()),
            Event::MissingInBackground => {
                checker.unchecked_round(Vec::new(), SyncMode::EventsOnly)
            }
        };
        checker.case = format!("{event:?}");
        checker.expect(outcome);
        world.borrow_mut().apply_all(&[settle]);
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(checker.engine.last_crawl(), None);
    }
}

// <llm-prose>
// Each of these operations updates the root's ctime, and every sync stats the root.
// </llm-prose>
#[test]
fn changes_to_names_in_the_root_are_found_without_events() {
    let changes = [
        Op::Create("root/new".into()),
        Op::Remove("root/a".into()),
        Op::Rename("root/a".into(), "root/b".into()),
        Op::Rename("out/other".into(), "root/a".into()),
    ];
    for change in changes {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().apply_all(&[
            Op::Create("root/a".into()),
            Op::Create("out/other".into()),
            Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
        ]);
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        world.borrow_mut().apply(&change);
        checker.case = format!("{change:?}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(checker.engine.last_crawl(), None);
    }
}

#[test]
fn events_dropped_below_a_directory_are_made_up_for() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    // <llm-prose>
    // If `a` were brand new at the first sync, the check would list it even without the
    // hint.
    // </llm-prose>
    apply_and_settle(
        &world,
        &[Op::Mkdir("root/a".into()), Op::Create("root/a/b".into())],
    );
    let mut checker = Checker::new(&world, fsevents);
    checker.expect_round(Vec::new(), SyncMode::Check);
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
    world.borrow_mut().apply(&Op::Write("root/a/b".into()));
    let dir = rel("a");
    world.borrow_mut().fsevents.report_dropped_below(dir);
    checker.round(Vec::new(), SyncMode::Check).expect("the write is found");
    assert_eq!(checker.engine.last_crawl(), None, "only the directory is read again");
}

#[test]
fn a_loss_can_be_from_before_the_last_background_sync() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().apply(&Op::Create("root/a".into()));
    let mut checker = Checker::new(&world, fsevents);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let complete_until = checker.store.now();
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    world.borrow_mut().apply(&Op::Write("root/a".into()));
    let background = |checker: &mut Checker<_>| {
        let outcome = checker.unchecked_round(Vec::new(), SyncMode::EventsOnly);
        outcome.expect("the view is consistent");
    };
    background(&mut checker);
    assert_eq!(checker.engine.lost_events(), None);
    world.borrow_mut().fsevents.report_dropped_below(RelPath::root());
    background(&mut checker);
    let lost = checker.engine.lost_events().expect("the events were dropped");
    assert!(
        lost.since <= complete_until,
        "the write is from after {complete_until:?}, but changes are only said to be missing \
         from after {:?}",
        lost.since
    );
}

#[test]
fn a_barrier_ends_although_there_are_always_more_events() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().system = System::MacOs;
    let stream = BusyStream::default();
    let waits = stream.waits.clone();
    let platform: Fsevents<SimDirs, BusyStream, SimKqueue> = Fsevents::new(
        SimDirs::new(world.clone()),
        stream,
        None,
        DirectoryFds::at_most(0),
    );
    let mut engine = Engine::new(platform);
    let mut store = Store::new();
    engine.sync(SyncMode::Crawl, &mut store).expect("the root is readable");
    let before = store.now();
    engine.sync(SyncMode::Check, &mut store).expect("the root is readable");
    let reason = CrawlReason::EventsLost(LossReason::TooManyEvents);
    assert_eq!(engine.last_crawl(), Some(reason));
    assert!(
        store.since(before).is_some(),
        "no event was lost, so older clocks still work"
    );
    assert!(waits.get() < 1_000, "{} batches", waits.get());
}

#[test]
fn a_late_cookie_doesnt_hide_a_loss() {
    for (is_lost, is_late) in [(false, true), (true, false), (true, true)] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Create("root/a".into())]);
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let before = checker.store.now();
        if is_lost {
            lose_events(&world);
            world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
            checker.expect_unchecked_round(Vec::new(), SyncMode::EventsOnly);
        }
        let during_loss = checker.store.now();
        world.borrow_mut().fsevents.time_out = is_late;
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert!(checker.engine.last_crawl().is_some());
        let recovered = checker.store.now();
        for clock in [before, during_loss] {
            assert_eq!(checker.store.since(clock).is_none(), is_lost, "{clock:?}");
        }
        assert!(checker.store.since(recovered).is_some());
        assert_eq!(checker.store.last_change() == recovered, is_lost, "waits end");
        let through = checker.store.forgotten().through;
        assert_eq!(through.tick == recovered, is_lost);
        let now = UnixTime(world.borrow().fs.now().secs);
        assert!(!is_lost || through.found_by >= now, "{through:?}");
    }
}

#[test]
fn a_failed_sync_keeps_its_loss() {
    fail_sync_after_loss(inotify, |_| {}).expect("the next one reads the tree on Linux");
    fail_sync_after_loss(ports, |_| {}).expect("the next one reads the tree on illumos");
    fail_sync_after_loss(fsevents, |_| {}).expect("the next one reads the tree on macOS");
}

pub fn fail_sync_after_loss<P: SimPlatform>(
    platform: fn(SharedWorld) -> P,
    plant_mistake: fn(&mut Checker<P>),
) -> Result<(), String> {
    for failing_call in 1..24 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
        let mut checker = Checker::new(&world, platform);
        plant_mistake(&mut checker);
        check_and_settle(&world, &mut checker, 2);
        lose_events(&world);
        // <llm-prose>
        // On illumos, a failed memory allocation anywhere also indicates that events may
        // have been lost.
        // </llm-prose>
        world.borrow_mut().ports.failed_allocations.0 += 1;
        world.borrow_mut().fail_call(failing_call, EIO);
        checker.faulted_round(Vec::new(), SyncMode::Events)?;
        world.borrow_mut().clear_faults();
        checker.round(Vec::new(), SyncMode::Events)?;
    }
    Ok(())
}

// <llm-prose>
// Every directory starts out newly created, so the later check lists each one again
// unless the earlier sync already listed it.
// </llm-prose>
#[test]
fn an_event_doesnt_lead_to_other_directories() {
    for (change, listed_for_change) in [
        (Op::Write("root/a/f".into()), None),
        (Op::Create("root/a/new".into()), Some("a")),
    ] {
        for mode in [SyncMode::Events, SyncMode::EventsOnly] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let dirs = ["root/a", "root/a/b", "root/a/b/c", "root/d", "root/d/e"];
            world.borrow_mut().apply_all(&dirs.map(|dir| Op::Mkdir(dir.into())));
            world.borrow_mut().apply(&Op::Create("root/a/f".into()));
            let mut checker = Checker::new(&world, fsevents);
            checker.case = format!("{mode:?}");
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, slice::from_ref(&change));
            checker.expect_round(Vec::new(), mode);

            let expected: BTreeSet<RelPath> = ["", "a", "a/b", "a/b/c", "d", "d/e"]
                .into_iter()
                .filter(|dir| Some(*dir) != listed_for_change)
                .map(rel)
                .collect();
            checker.expect_round(Vec::new(), SyncMode::Check);
            let listed = &checker.engine.platform().listed;
            assert_eq!(*listed, expected, "{}", world.borrow().log());
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// --- Registered directories ---

// <llm-prose>
// The second check sees one more file in the root, which adds 2 system calls. Any other
// difference means other directories were listed again.
// </llm-prose>
#[test]
fn registered_directories_are_not_read_again_because_they_were_new() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    for dir in ["root/a", "root/a/b", "root/a/b/c", "root/a/b/c/d"] {
        world.borrow_mut().apply(&Op::Mkdir(dir.into()));
    }
    let mut checker =
        Checker::new(&world, |world| macos(world, DirectoryFds::at_most(usize::MAX)));
    checker.expect_round(Vec::new(), SyncMode::Check);
    let [first, second] = ["root/one", "root/two"].map(|file| {
        apply_and_settle(&world, &[Op::Create(file.into())]);
        let before = world.borrow().calls();
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow().calls() - before
    });
    let calls_for_first_file = 2;
    assert_eq!(first + calls_for_first_file, second, "{}", world.borrow().log());
}

#[test]
fn a_registration_that_the_kernel_refuses_is_visible() {
    let mut refused = 0;
    for failing_call in 1..40 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &["root/a", "root/a/b"].map(|dir| Op::Mkdir(dir.into())),
        );
        let mut checker =
            Checker::new(&world, |world| macos(world, DirectoryFds::at_most(usize::MAX)));
        checker.case = format!("{failing_call}");
        world.borrow_mut().fail_call(failing_call, ENOMEM);
        checker.expect_faulted_round(Vec::new(), SyncMode::Check);
        let is_refused =
            world.borrow().log().lines().zip(world.borrow().log().lines().skip(1)).any(
                |(call, outcome)| call.contains("  register") && outcome.contains('!'),
            );
        let unregistered =
            checker.engine.uncovered().counts().get(&Uncovered::Unregistered);
        assert_eq!(unregistered.is_some(), is_refused);
        refused += usize::from(is_refused);
        world.borrow_mut().clear_faults();
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        apply_and_settle(&world, &[Op::Create("root/a/b/new".into())]);
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
    assert_eq!(refused, 3, "each directory was refused once");
}

#[test]
fn a_new_file_in_an_unregistered_directory_is_found_in_the_background() {
    let (world, mut checker) = registered_tree(DirectoryFds::at_most(1));
    apply_and_settle(&world, &[Op::Create("root/a/empty/new".into())]);
    checker.expect_round(Vec::new(), SyncMode::EventsOnly);
    let new = rel("a/empty/new");
    assert!(checker.store.get(&new).is_some(), "{}", world.borrow().log());
}

#[test]
fn changes_to_names_in_registered_directories_need_no_check() {
    let changes = [
        Op::Create("root/a/new".into()),
        Op::Mkdir("root/a/new".into()),
        Op::Link("root/a/f".into(), "root/new".into()),
        Op::Remove("root/a/f".into()),
        Op::Remove("root/a/empty".into()),
        Op::Rename("root/a".into(), "root/b".into()),
        Op::Rename("out/other".into(), "root/a/f".into()),
        Op::Rename("root/a/f".into(), "out/f".into()),
        Op::Exchange("root/a/f".into(), "out/other".into()),
        Op::Exchange("root/a".into(), "out/a".into()),
        Op::Exchange("out/a".into(), "root/a".into()),
        Op::Chmod("root/a".into(), Permissions::new(0o500)),
    ];
    for change in changes {
        let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
        assert!(checker.engine.uncovered().is_empty());
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        world.borrow_mut().apply(&change);
        checker.expect_round(Vec::new(), SyncMode::EventsOnly);
    }
}

#[test]
fn notes_survive_a_sync_that_fails() {
    for mode in [SyncMode::Check, SyncMode::EventsOnly] {
        for failing_call in 1..24 {
            let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
            checker.case = format!("{mode:?}, {failing_call}");
            world.borrow_mut().fsevents.missing = MissingEvents::Everything;
            // <llm-prose>
            // Each kqueue read returns at most two notes, so in some runs the second read
            // fails after the first already cleared two.
            // </llm-prose>
            world.borrow_mut().apply_all(&[
                Op::Rename("out/other".into(), "root/a/f".into()),
                Op::Create("root/a/empty/new".into()),
                Op::Create("root/new".into()),
            ]);
            world.borrow_mut().fail_call(failing_call, EIO);
            checker.expect_unchecked_round(Vec::new(), mode);
            world.borrow_mut().clear_faults();
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

#[test]
fn a_sync_reads_all_earlier_notes_and_then_stops() {
    let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    let dirs = ["root", "root/a", "root/a/empty"];
    for dir in dirs {
        world.borrow_mut().apply(&Op::Create(format!("{dir}/new").into()));
    }
    let mut during = Vec::new();
    for index in 0..200 {
        for dir in dirs {
            let file = SimPath::from(format!("{dir}/busy"));
            let change = if index % 2 == 0 { Op::Create(file) } else { Op::Remove(file) };
            let delay = u32::from(during.len() % dirs.len() == 0);
            during.push(Scheduled::new(delay, change));
        }
    }
    checker.expect_round(during, SyncMode::Check);
    assert_ne!(checker.changes_left_after_sync, 0, "the sync ends before the changes");
    for dir in dirs {
        let path = SimPath::from(format!("{dir}/new"));
        let path = path.relative_to_root().expect("the file is in the root");
        assert!(checker.store.get(&path).is_some(), "{path:?} was there before the sync");
    }
}

// <llm-prose>
// Since the new `a` looks identical, only the kqueue can tell gander that its
// registration still belongs to the deleted directory.
// </llm-prose>
#[test]
fn a_directory_that_looks_like_the_last_one_is_registered_again() {
    let world = World::new(CaseRule::Sensitive, Duration::from_secs(1));
    let dir = SimPath::from("root/a");
    world.borrow_mut().apply(&Op::Mkdir(dir.clone()));
    let mut checker =
        Checker::new(&world, |world| macos(world, DirectoryFds::at_most(usize::MAX)));
    checker.expect_round(Vec::new(), SyncMode::Check);
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    let before = world.borrow().fs.dirent(&dir);
    world.borrow_mut().apply_all(&[Op::Remove(dir.clone()), Op::Mkdir(dir.clone())]);
    assert_eq!(world.borrow().fs.dirent(&dir), before, "the inode number is reused");
    check_and_settle(&world, &mut checker, 2);
    world.borrow_mut().apply(&Op::Create("root/a/new".into()));
    checker.expect_round(Vec::new(), SyncMode::Check);
}

// <llm-prose>
// When `out/other` replaces `b/f` just before `b` is registered, no note reports the
// change.
// </llm-prose>
#[test]
fn a_directory_that_is_registered_late_is_read_again() {
    for replaced_at in 0..40 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[
                Op::Mkdir("root/a".into()),
                Op::Mkdir("root/b".into()),
                Op::Create("root/b/f".into()),
                Op::Create("out/other".into()),
            ],
        );
        let mut checker =
            Checker::new(&world, |world| macos(world, DirectoryFds::at_most(2)));
        checker.case = format!("{replaced_at}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(checker.engine.uncovered().iter().count(), 1);

        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        apply_and_settle(
            &world,
            &[
                Op::Rename("root/a".into(), "out/a".into()),
                Op::Create("root/b/new".into()),
            ],
        );
        let replace = Op::Rename("out/other".into(), "root/b/f".into());
        let during = vec![Scheduled::new(replaced_at, replace)];
        checker.expect_round(during, SyncMode::Check);
        assert!(checker.engine.uncovered().is_empty());
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// A mount or unmount over `a` posts no note on `a` itself, only a note that something was
// mounted and normally one on the root.
// </llm-prose>
#[test]
fn a_mount_over_a_registered_directory_is_noticed() {
    let timings = (0..24).flat_map(|mounted| (0..24).map(move |after| (mounted, after)));
    for (mounted_at, unmounted_after) in timings {
        for hides_mounts_from_parent in [false, true] {
            let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
            world.borrow_mut().fsevents.missing = MissingEvents::Everything;
            world.borrow_mut().hides_mounts_from_parent = hides_mounts_from_parent;
            let during = vec![
                Scheduled::new(mounted_at, Op::Mount("root/a".into())),
                Scheduled::new(unmounted_after, Op::Unmount("root/a".into())),
            ];
            checker.expect_round(during, SyncMode::Check);
            checker.expect_round(Vec::new(), SyncMode::Check);
            world.borrow_mut().apply(&Op::Mount("root/a".into()));
            checker.expect_round(Vec::new(), SyncMode::Check);
            world.borrow_mut().apply(&Op::Unmount("root/a".into()));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// The second exchange posts no note on `v`, so the note on `d` must make gander end all
// registrations below `d`.
// </llm-prose>
#[test]
fn a_directory_that_was_registered_in_another_tree_is_noticed() {
    let timings = (0..24).flat_map(|away| (0..24).map(move |back| (away, back)));
    for (away_at, back_after) in timings {
        for fds in [0, 1, 2, 3, usize::MAX] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            for dir in ["root/d", "root/d/u", "out/d", "out/d/u"] {
                world.borrow_mut().apply(&Op::Mkdir(dir.into()));
            }
            for dir in ["root/d/u/v", "out/d/u/v"] {
                world.borrow_mut().apply(&Op::Mkdir(dir.into()));
                let file = format!("{dir}/file");
                world.borrow_mut().apply(&Op::Create(file.into()));
            }
            world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
            let mut checker =
                Checker::new(&world, |world| macos(world, DirectoryFds::at_most(fds)));
            checker.case = format!("{fds}");
            world.borrow_mut().fsevents.missing = MissingEvents::Everything;
            let swap = || Op::Exchange("root/d".into(), "out/d".into());
            let during =
                vec![Scheduled::new(away_at, swap()), Scheduled::new(back_after, swap())];
            checker.expect_round(during, SyncMode::Check);
            world.borrow_mut().apply(&Op::Create("root/d/u/v/new".into()));
            check_and_settle(&world, &mut checker, 2);
            world.borrow_mut().apply(&Op::Create("root/d/u/v/later".into()));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

fn registered_tree(
    fds: DirectoryFds,
) -> (SharedWorld, Checker<Fsevents<SimDirs, SimStream, SimKqueue>>) {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().apply_all(&[
        Op::Mkdir("root/a".into()),
        Op::Create("root/a/f".into()),
        Op::Mkdir("root/a/empty".into()),
        Op::Mkdir("out/a".into()),
        Op::Create("out/a/f".into()),
        Op::Create("out/other".into()),
        Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
    ]);
    let mut checker = Checker::new(&world, |world| macos(world, fds));
    checker.expect_round(Vec::new(), SyncMode::Check);
    world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
    (world, checker)
}

// --- Running out of file descriptors ---

// <llm-prose>
// When file descriptors run out, directories lose their registrations and the resulting
// hints push the total past `pending_paths`.
// </llm-prose>
#[test]
fn a_hint_isnt_lost_when_directories_lose_their_watches() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let dirs = ["root/a", "root/b", "root/c", "root/d"];
    world.borrow_mut().apply_all(&dirs.map(|dir| Op::Mkdir(dir.into())));
    apply_and_settle(&world, &[Op::Create("root/a/file".into())]);
    let fds = DirectoryFds::at_most(8);
    let mut checker = Checker::new(&world, |world| macos(world, fds.clone()));
    for _ in 0..2 {
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
    let registered = fds.used();
    assert_eq!(registered, 5, "the root and the four directories are registered");
    checker.set_limits(Limits { pending_paths: Some(3), ..Limits::default() });
    world.borrow_mut().descriptor_limit = registered + 1;
    world
        .borrow_mut()
        .apply_all(&[Op::Write("root/a/file".into()), Op::Create("root/new".into())]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    assert!(fds.used() < registered, "some directories have lost their watches");
}

// <llm-prose>
// In the third case, the failed descriptor is for listing `1`, so gander gives up `1`
// too.
// </llm-prose>
#[test]
fn few_registrations_are_given_up_for_one_descriptor() {
    const DIRS: usize = 12;
    for (failing, given_up) in [(1, DIRS / 4), (2, DIRS / 4), (3, DIRS / 4 + 1)] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let dirs: Vec<Op> =
            (1..DIRS).map(|index| Op::Mkdir(format!("root/{index}").into())).collect();
        apply_and_settle(&world, &dirs);
        let mut checker =
            Checker::new(&world, |world| macos(world, DirectoryFds::at_most(usize::MAX)));
        checker.case = format!("{failing}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Create("root/1/new".into())]);
        world.borrow_mut().failing_descriptor.set(failing);
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(
            world.borrow().failing_descriptor.get(),
            0,
            "{failing}: a call failed"
        );
        let expected = BTreeMap::from([(Uncovered::Unregistered, given_up)]);
        assert_eq!(*checker.engine.uncovered().counts(), expected, "{failing}");
    }
}

#[test]
fn a_process_without_descriptors_gets_some_back() {
    for failing in 1..8 {
        let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
        checker.case = format!("{failing}");
        world.borrow_mut().apply(&Op::Create("root/a/new".into()));
        world.borrow_mut().failing_descriptor.set(failing);
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        world.borrow_mut().apply(&Op::Remove("root/a/new".into()));
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
// The 3 registrations take all 3 descriptors, while listing the root needs 2 (or 3 with
// `lists_names_only`).
// </llm-prose>
#[test]
fn a_full_process_can_still_list_the_root() {
    for lists_names_only in [false, true] {
        let (world, mut checker) = registered_tree(DirectoryFds::at_most(usize::MAX));
        world.borrow_mut().lists_names_only = lists_names_only;
        world.borrow_mut().descriptor_limit = 3;
        for name in ["root/one", "root/two"] {
            world.borrow_mut().apply(&Op::Create(name.into()));
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
    }
}

// <llm-prose>
// Even 2 spare descriptors are too few for `Neighbor` to read the tree.
// </llm-prose>
#[test]
fn a_root_gets_descriptors_from_another_one() {
    for spare in 0..3 {
        let fds = DirectoryFds::at_most(usize::MAX);
        let (world, mut checker) = registered_tree(fds.clone());
        checker.case = format!("{spare}");
        world.borrow_mut().descriptor_limit = fds.used() + spare;
        let mut neighbor = Neighbor::new(world.clone(), fds.clone());
        for _ in 0..4 {
            neighbor.sync();
            checker.expect_unchecked_round(Vec::new(), SyncMode::EventsOnly);
        }
        neighbor.sync();
        checker.expect(neighbor.check_names());
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

// <llm-prose>
/// A second watch of the same tree that shares `DirectoryFds` with the checker's watch.
///
/// It receives only kqueue notes, so only the names in its view have to be right.
// </llm-prose>
pub struct Neighbor {
    pub world: SharedWorld,
    pub engine: Engine<Fsevents<SimDirs, SilentStream, SimKqueue>>,
    pub store: Store,
}

impl Neighbor {
    pub fn new(world: SharedWorld, fds: DirectoryFds) -> Self {
        let engine = Engine::new(neighbor(world.clone(), fds));
        Self { world, engine, store: Store::new() }
    }

    pub fn sync(&mut self) -> bool {
        let synced = self.engine.sync(SyncMode::Check, &mut self.store);
        self.store.check_invariants();
        let unreadable = self.store.unreadable_paths();
        synced != Err(RootUnavailable(EMFILE))
            && unreadable.iter().all(|(_, error)| *error != EMFILE)
    }

    // <llm-prose>
    // Kqueues are numbered in creation order, so the neighbor's is `QueueId(1)`. With
    // `directory_fds: 0`, this does nothing, which is fine because the neighbor holds no
    // descriptors to give up.
    // </llm-prose>
    pub fn sync_if_awake(&mut self) {
        if is_awake(&self.world, QueueId(1)) {
            let _ = self.engine.sync(SyncMode::EventsOnly, &mut self.store);
            self.store.check_invariants();
        }
    }

    // <llm-prose>
    // Syncs the checker's watch until it succeeds without running out of file
    // descriptors.
    //
    // Because nobody queries the neighbor here, gander has to wake it through its kqueue
    // to free any descriptors it holds. Call this with `SyncMode::Check` first, because a
    // crawl would hide errors that a check can't fix.
    // </llm-prose>
    pub fn crowded_round_that_works<P: SimPlatform>(
        &mut self,
        checker: &mut Checker<P>,
        mode: SyncMode,
    ) -> Result<(), String> {
        for _ in 0..8 {
            if checker.crowded_round(Vec::new(), mode)? {
                return Ok(());
            }
            self.sync_if_awake();
        }
        Err("the neighbor keeps its descriptors".to_owned())
    }

    pub fn check_names(&self) -> Result<(), String> {
        check_names(&self.world.borrow(), &self.store)
            .map_err(|message| format!("neighbor: {message}"))
    }
}

pub fn is_awake(world: &SharedWorld, queue: QueueId) -> bool {
    world.borrow().kqueues.get(queue.0).is_some_and(KqueueKernel::is_readable)
}

// --- Directories that gander doesn't open ---

// <llm-prose>
// With FSEvents silenced, gander finds this change only because it watches the hidden
// directory `ignored` like any other.
// </llm-prose>
#[test]
fn a_link_in_a_hidden_directory_changes_the_visible_file() {
    for fds in [0, 1, 2, usize::MAX] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[
                Op::Mkdir("root/src".into()),
                Op::Mkdir("root/ignored".into()),
                Op::Create("root/src/a".into()),
            ],
        );
        let mut checker =
            Checker::new(&world, |world| macos(world, DirectoryFds::at_most(fds)));
        checker.hide(rel("ignored"), Visibility::Hidden);
        checker.case = format!("{fds}");
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        apply_and_settle(
            &world,
            &[Op::Link("root/src/a".into(), "root/ignored/b".into())],
        );
        checker.expect_round(Vec::new(), SyncMode::Check);
    }
}

#[test]
fn an_unopened_directory_is_never_opened() {
    check_never_opened(inotify);
    check_never_opened(ports);
    check_never_opened(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

fn check_never_opened<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
    for visibility in [Visibility::ContentsHidden, Visibility::HiddenWithContents] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut checker = Checker::new(&world, platform);
        checker.hide(rel("ignored"), visibility);
        checker.case = format!("{visibility:?}");
        for op in [
            Op::Mkdir("root/ignored".into()),
            Op::Mkdir("root/ignored/deep".into()),
            Op::Create("root/ignored/deep/file".into()),
        ] {
            apply_and_settle(&world, &[op]);
            for mode in [SyncMode::Events, SyncMode::Check, SyncMode::Crawl] {
                checker.expect_round(Vec::new(), mode);
            }
        }
        let log = world.borrow().log().to_string();
        // <llm-prose>
        // The log records only the final component of a statted path.
        // </llm-prose>
        for call in [
            "open \"ignored",
            "port_associate \"ignored",
            "stat \"deep\"",
            "stat \"file\"",
        ] {
            assert!(!log.contains(call), "{visibility:?}: {call}\n{log}");
        }
        assert!(log.contains("stat \"ignored\""), "the directory itself is looked at");
    }
}

// <llm-prose>
// The new `a/b` has the same inode number and timestamps, and no event names it. Because
// a client may have queried in between, the next answer has to list it.
// </llm-prose>
#[test]
fn an_unopened_directory_that_was_replaced_is_reported() {
    fn check_replacement<P, F>(world: &SharedWorld, platform: F)
    where
        P: SimPlatform,
        F: FnOnce(SharedWorld) -> P,
    {
        let b = rel("a/b");
        let mut checker = Checker::new(world, platform);
        checker.hide(b.clone(), Visibility::ContentsHidden);
        let create = Op::Mkdir("root/a/b".into());
        world.borrow_mut().apply_all(&[Op::Mkdir("root/a".into()), create.clone()]);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let old = checker.store.get(&b);
        let before = checker.store.now();
        world.borrow_mut().apply_all(&[Op::Remove("root/a/b".into()), create]);
        checker.expect_round(Vec::new(), SyncMode::Check);
        assert_eq!(checker.store.get(&b), old, "it looks the same");
        let changed = changed_since(&checker.store, before);
        assert!(changed.contains(&b), "{}", world.borrow().log());
    }

    let unwatched = World::new(CaseRule::Sensitive, NANOSECOND);
    unwatched.borrow_mut().inotify.watch_limit = 0;
    check_replacement(&unwatched, inotify);
    let registered = World::new(CaseRule::Sensitive, NANOSECOND);
    registered.borrow_mut().fsevents.missing = MissingEvents::Everything;
    let fds = DirectoryFds::at_most(10);
    check_replacement(&registered, |world| macos(world, fds));
}

// <llm-prose>
// Neither illumos nor macOS has to report an unmount on an unwatched directory, which is
// a known limit.
// </llm-prose>
#[test]
fn a_mount_on_an_unopened_directory_can_go_unnoticed() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Mkdir("root/ignored".into())]);
        let mut checker = Checker::new(&world, platform);
        let ignored = rel("ignored");
        checker.hide(ignored.clone(), Visibility::ContentsHidden);
        let is_right = |checker: &Checker<P>| {
            let known = checker.store.get(&ignored);
            let known = known.and_then(|state| Some(ino_of(state.stat()?.id)));
            known == world.borrow().fs.resolve(&"root/ignored".into()).ok()
        };
        let mut went_unnoticed = false;
        for op in [
            Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE),
            Op::Mount("root/ignored".into()),
            Op::Unmount("root/ignored".into()),
        ] {
            apply_and_settle(&world, &[op]);
            for mode in [SyncMode::Events, SyncMode::Check] {
                checker.expect_round(Vec::new(), mode);
            }
            went_unnoticed |= !is_right(&checker);
        }
        assert!(went_unnoticed, "gander doesn't look at `ignored` after each mount");
        checker.expect_round(Vec::new(), SyncMode::Crawl);
        assert!(is_right(&checker), "a crawl finds what is there");
    }
    check(ports);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

#[test]
fn another_volume_on_an_unopened_directory_is_found_by_a_crawl() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        apply_and_settle(&world, &[Op::Mkdir("root/ignored".into())]);
        apply_and_settle(&world, &[Op::Mount("root/ignored".into())]);
        let mut checker = Checker::new(&world, platform);
        let ignored = rel("ignored");
        checker.hide(ignored.clone(), Visibility::ContentsHidden);
        check_and_settle(&world, &mut checker, 2);
        let stat = |checker: &Checker<P>| {
            let known = checker.store.get(&ignored).expect("it is listed");
            *known.stat().expect("its metadata is known")
        };
        let old = stat(&checker);
        let before = checker.store.now();
        apply_and_settle(
            &world,
            &[
                Op::Unmount("root/ignored".into()),
                Op::Mount("root/ignored".into()),
                Op::Mkdir("root/ignored/new".into()),
            ],
        );
        checker.expect_round(Vec::new(), SyncMode::Crawl);
        let new = stat(&checker);
        assert_eq!((old.id, old.id.dev), (new.id, DeviceId(2)), "they have the same ID");
        assert_ne!(old, new);
        let changed = changed_since(&checker.store, before);
        assert!(changed.contains(&ignored), "{}", world.borrow().log());
    }
    check(ports);
    check(fsevents);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

#[test]
fn many_events_below_an_unopened_directory_cost_one_stat() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(
        &world,
        &["root/ignored", "root/ignored/a", "root/ignored/b"]
            .map(|dir| Op::Mkdir(dir.into())),
    );
    let mut checker = Checker::new(&world, fsevents);
    let ignored = rel("ignored");
    checker.hide(ignored, Visibility::ContentsHidden);
    checker.set_limits(Limits { pending_paths: Some(10), ..Limits::default() });
    checker.expect_round(Vec::new(), SyncMode::Check);
    for dir in ["a", "b"] {
        for index in 0..50 {
            let path = format!("root/ignored/{dir}/{index}");
            world.borrow_mut().apply(&Op::Create(path.into()));
        }
    }
    let count = || world.borrow().log().matches("stat \"ignored\"").count();
    let before = count();
    checker.expect_round(Vec::new(), SyncMode::Events);
    assert_eq!(count() - before, 1);
    assert_eq!(checker.engine.last_crawl(), None);
}

#[test]
fn a_root_with_hidden_contents_is_never_listed() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        for visibility in [Visibility::ContentsHidden, Visibility::HiddenWithContents] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let mut checker = Checker::new(&world, platform);
            checker.hide(RelPath::root(), visibility);
            for mode in [SyncMode::Normal, SyncMode::Check, SyncMode::Crawl] {
                apply_and_settle(&world, &[Op::Mkdir(format!("root/{mode:?}").into())]);
                let result = checker.round(Vec::new(), mode);
                checker.case = format!("{visibility:?}");
                checker.expect(result);
            }
            assert_eq!(world.borrow().looks.listings, 0, "{visibility:?}");
            assert!(checker.engine.uncovered().is_empty(), "nothing needs a check");
        }
    }
    check(inotify);
    check(ports);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

// <llm-prose>
// With the server's clock a day ahead, the root's timestamps look recent, so each query
// may list it. That must not count as a change, or a wait for the root to settle would
// never end.
// </llm-prose>
#[test]
fn a_quiet_root_on_a_server_with_a_fast_clock_doesnt_change() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        for visibility in [
            Visibility::Reported,
            Visibility::Hidden,
            Visibility::ContentsHidden,
            Visibility::HiddenWithContents,
        ] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            world.borrow_mut().apply_all(&[
                Op::AdvanceClock(A_DAY),
                Op::Create("root/a".into()),
                Op::TurnBackClock(A_DAY),
            ]);
            let mut checker = Checker::new(&world, platform);
            checker.hide(RelPath::root(), visibility);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let before = checker.store.last_news();
            for mode in [SyncMode::Events, SyncMode::EventsOnly, SyncMode::Normal] {
                world.borrow_mut().apply(&Op::AdvanceClock(Duration::from_secs(1)));
                let is_looked_at = checker
                    .engine
                    .uncovered()
                    .iter()
                    .any(|(path, reason)| path.is_root() && looks_at(mode, reason));
                checker.expect_round(Vec::new(), mode);
                let is_listed = checker.store.last_change() == checker.store.now();
                assert_eq!(is_listed, is_looked_at, "{visibility:?}, {mode:?}");
                assert_eq!(checker.store.last_news(), before, "{mode:?}");
            }
        }
    }
    check(inotify);
    check(|world| {
        world.borrow_mut().inotify.watch_limit = 0;
        inotify(world)
    });
    check(ports);
    check(fsevents);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

// <llm-prose>
// Without FSEvents, nothing reports the rename, yet the root counts as changed again once
// its timestamps are old enough to trust.
// </llm-prose>
#[test]
fn a_new_name_in_an_unopened_root_counts_as_a_change() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P, waited: Duration) {
        for visibility in [Visibility::ContentsHidden, Visibility::HiddenWithContents] {
            let world = World::new(CaseRule::Sensitive, Duration::from_secs(1));
            world.borrow_mut().apply(&Op::Create("root/a".into()));
            let mut checker = Checker::new(&world, platform);
            checker.hide(RelPath::root(), visibility);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let stat = |checker: &Checker<P>| {
                checker.store.get(&RelPath::root()).and_then(|root| root.stat().copied())
            };
            let before = stat(&checker);
            world.borrow_mut().apply(&Op::Rename("root/a".into(), "root/b".into()));
            world.borrow_mut().apply(&Op::AdvanceClock(waited));
            checker.expect_round(Vec::new(), SyncMode::Events);
            assert_eq!(stat(&checker), before, "the metadata is the same");
            let noticed = checker.store.now();
            assert_eq!(checker.store.last_change(), noticed, "{visibility:?}");
            checker.expect_round(Vec::new(), SyncMode::Events);
            assert_eq!(checker.store.last_change(), noticed, "it only counts once");
        }
    }
    check(fsevents, Duration::ZERO);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)), Duration::ZERO);
    check(inotify, LONG_ENOUGH_TO_SETTLE);
    check(ports, LONG_ENOUGH_TO_SETTLE);
}

// --- Links and open files ---

// <llm-prose>
// Checks have to keep statting `one/a` because Linux and macOS report writes through a
// deleted name under that name or not at all.
// </llm-prose>
#[test]
fn a_write_through_a_removed_name_is_noticed() {
    fn check_all<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        let remove_file = [Op::Remove("root/two/b".into())];
        let remove_dir = [Op::Remove("root/two/b".into()), Op::Remove("root/two".into())];
        for changes in [&remove_file[..], &remove_dir] {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let mut checker = Checker::new(&world, platform);
            let setup = [
                Op::Mkdir("root/one".into()),
                Op::Mkdir("root/two".into()),
                Op::Create("root/one/a".into()),
                Op::Link("root/one/a".into(), "root/two/b".into()),
                Op::Open("root/two/b".into()),
            ];
            let write = Op::WriteOpen(Descriptor(0));
            let writes = [write];
            for ops in [&setup[..], changes, &writes, &writes] {
                world.borrow_mut().apply_all(ops);
                world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
        }
    }
    check_all(inotify);
    check_all(fsevents);
    check_all(|world| macos(world, DirectoryFds::at_most(9)));
    check_all(ports);
}

// <llm-prose>
// FSEvents doesn't report writes to an open file until it is closed, which is a known
// limit.
// </llm-prose>
#[test]
fn a_write_to_an_open_file_is_found_when_it_is_closed() {
    let file = Descriptor(0);
    for (name, rename) in [
        ("a", None),
        ("b", Some(Op::Rename("root/a".into(), "root/b".into()))),
        ("dir/b", Some(Op::Rename("root/a".into(), "root/dir/b".into()))),
    ] {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[
                Op::Create("root/a".into()),
                Op::Mkdir("root/dir".into()),
                Op::Open("root/a".into()),
            ],
        );
        apply_and_settle(&world, rename.as_slice());
        let mut checker =
            Checker::new(&world, |world| macos(world, DirectoryFds::at_most(usize::MAX)));
        let path = rel(name);
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Check);
        }
        for repaired_by in [SyncMode::Crawl, SyncMode::Check] {
            let before = checker.store.get(&path);
            apply_and_settle(&world, &[Op::WriteOpen(file)]);
            checker.expect_round(Vec::new(), SyncMode::Check);
            assert_eq!(checker.store.get(&path), before, "the write is missed");
            if repaired_by == SyncMode::Check {
                apply_and_settle(&world, &[Op::Close(file)]);
            }
            checker.expect_round(Vec::new(), repaired_by);
            assert_ne!(checker.store.get(&path), before, "{repaired_by:?} finds it");
        }
    }
}

// <llm-prose>
// Gander gets no event for `d/b` and can't open `d` until the link is gone, which is a
// known limit.
// </llm-prose>
#[test]
fn a_link_that_was_only_there_while_nobody_could_look_is_excused() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    apply_and_settle(
        &world,
        &[
            Op::Mkdir("root/d".into()),
            Op::Create("root/a".into()),
            Op::Create("out/other".into()),
        ],
    );
    let mut checker =
        Checker::new(&world, |world| macos(world, DirectoryFds::at_most(0)));
    checker.expect_round(Vec::new(), SyncMode::Check);
    let link = Op::Link("root/a".into(), "root/d/b".into());
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    apply_and_settle(&world, &[link]);
    world.borrow_mut().fsevents.missing = MissingEvents::Nothing;
    world.borrow_mut().descriptor_limit = 1;
    let had_descriptors = checker.crowded_round(Vec::new(), SyncMode::Check);
    assert_eq!(had_descriptors, Ok(false), "{}", world.borrow().log());
    world.borrow_mut().descriptor_limit = usize::MAX;
    let replace = Op::Rename("out/other".into(), "root/d/b".into());
    apply_and_settle(&world, &[replace]);
    checker.expect_round(Vec::new(), SyncMode::Check);
}

// <llm-prose>
// During a check, `b` is renamed to `a/f`, the file's other hard link is deleted, and a
// new hard link is created at `b`. If that happens while gander looks at those paths:
//
// 1. Gander sees `a/f` with one link.
// 2. Gander sees `b` with two links, as before, so it doesn't look at `a/f` again.
//
// Only the event for the new link shows that `a/f` has two links, and the event is late.
// </llm-prose>
#[test]
fn a_link_that_comes_back_during_a_check_is_noticed_by_its_late_event() {
    let mut late = 0;
    for linked in 0..16 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let tree = [
            Op::Mkdir("root/a".into()),
            Op::Create("out/f".into()),
            Op::Link("out/f".into(), "root/b".into()),
        ];
        apply_and_settle(&world, &tree);
        let mut checker = Checker::new(&world, fsevents);
        checker.case = format!("linked after {linked}");
        check_and_settle(&world, &mut checker, 2);
        // <llm-prose>
        // Gander uses the first four calls for the barrier and to look at the root.
        // </llm-prose>
        let during = vec![
            Scheduled::new(4, Op::Rename("root/b".into(), "root/a/f".into())),
            Scheduled::new(0, Op::Remove("out/f".into())),
            Scheduled::new(linked, Op::Link("root/a/f".into(), "root/b".into())),
        ];
        checker.expect_round(during, SyncMode::Check);
        world.borrow_mut().fsevents.cookie_overtakes = usize::MAX;
        checker.expect_round(Vec::new(), SyncMode::Normal);
        late += usize::from(checker.check_files().is_err());
        world.borrow_mut().fsevents.cookie_overtakes = 0;
        checker.expect_round(Vec::new(), SyncMode::Normal);
        let outcome = checker.check_files();
        checker.expect(outcome);
    }
    assert!(late > 0, "a query misses the new link count");
}

#[test]
fn a_new_file_with_an_old_inode_number_waits_for_a_check() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let tree = [
        Op::Mkdir("root/a".into()),
        Op::Create("out/b".into()),
        Op::Link("out/b".into(), "root/a/b".into()),
    ];
    apply_and_settle(&world, &tree);
    let mut checker = Checker::new(&world, fsevents);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let events = world.borrow().fsevents.missing;
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    let replace = [
        Op::Remove("out/b".into()),
        Op::Remove("root/a/b".into()),
        Op::Create("root/a/b".into()),
    ];
    world.borrow_mut().apply_all(&replace);
    world.borrow_mut().fsevents.missing = events;
    for mode in [SyncMode::Events, SyncMode::Check] {
        checker.expect_round(Vec::new(), mode);
    }
}

// --- Clocks that are set back ---

// <llm-prose>
// With no kqueue or FSEvents events, only `d`'s metadata could reveal the swap from `old`
// to `new`, and the setback leaves `d`'s timestamps unchanged.
// </llm-prose>
#[test]
fn a_name_that_changes_with_the_same_timestamps_after_a_setback_is_noticed() {
    let a_while = LONG_ENOUGH_TO_SETTLE;
    let world = World::new(CaseRule::Sensitive, Duration::from_secs(1));
    world.borrow_mut().fsevents.missing = MissingEvents::Everything;
    world
        .borrow_mut()
        // <llm-prose>
        // Advancing a day leaves the root's timestamps too old for a later write to
        // repeat after the setback, so the root stays trusted and gives no reason to look
        // at `d`.
        // </llm-prose>
        .apply_all(&[
            Op::Mkdir("root/d".into()),
            Op::AdvanceClock(A_DAY),
            Op::Create("root/d/old".into()),
        ]);
    let mut checker =
        Checker::new(&world, |world| macos(world, DirectoryFds::at_most(0)));
    for _ in 0..3 {
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().apply(&Op::AdvanceClock(a_while));
    }
    world.borrow_mut().apply_all(&[
        Op::TurnBackClock(3 * a_while),
        Op::Remove("root/d/old".into()),
        Op::Create("root/d/new".into()),
        Op::AdvanceClock(a_while),
    ]);
    checker.expect_round(Vec::new(), SyncMode::Check);
}

// <llm-prose>
// The check during the setback can miss `A`. Gander detects the setback when the check
// ends, so the next one must find `A`.
// </llm-prose>
#[test]
fn a_setback_during_a_check_is_made_up_for() {
    let mut missed = 0;
    for set_back_after in 0..12 {
        let world = World::new(CaseRule::Insensitive, Duration::from_secs(1));
        world.borrow_mut().apply(&Op::Create("root/a".into()));
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        checker.expect_round(Vec::new(), SyncMode::Check);
        world.borrow_mut().apply(&Op::Remove("root/a".into()));
        world.borrow_mut().fsevents.missing = MissingEvents::Everything;
        let during = vec![
            Scheduled::new(set_back_after, Op::TurnBackClock(LONG_ENOUGH_TO_SETTLE)),
            Scheduled::new(0, Op::Create("root/A".into())),
        ];
        let outcome = checker.round(during, SyncMode::Check);
        checker.expect(outcome);
        missed += usize::from(check_names(&world.borrow(), &checker.store).is_err());
        let outcome = checker.round(Vec::new(), SyncMode::Check);
        checker.expect(outcome);
        checker.expect(check_names(&world.borrow(), &checker.store));
    }
    assert!(missed > 0, "a check has missed the new name");
}

// --- Paths that come and go ---

#[test]
fn a_path_that_came_and_went_is_reported() {
    struct Case {
        setup: Vec<Op>,
        deletions: Vec<Op>,
        repeated: Vec<Op>,
        expected: Vec<&'static str>,
    }
    fn check_cases<P: SimPlatform>(platform: fn(SharedWorld) -> P, case: CaseRule) {
        let mkdir = |path: &str| Op::Mkdir(path.into());
        let create = |path: &str| Op::Create(path.into());
        let remove = |path: &str| Op::Remove(path.into());
        let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
        let cases = [
            Case {
                setup: vec![],
                deletions: vec![],
                repeated: vec![create("root/new"), remove("root/new")],
                expected: vec!["new"],
            },
            Case {
                setup: vec![create("root/known")],
                deletions: vec![remove("root/known")],
                repeated: vec![create("root/known"), remove("root/known")],
                expected: vec!["known"],
            },
            Case {
                setup: vec![mkdir("root/d"), mkdir("root/d/e"), create("root/d/e/f")],
                deletions: vec![rename("root/d", "out/d")],
                repeated: vec![rename("out/d", "root/d"), rename("root/d", "out/d")],
                expected: vec!["d", "d/e", "d/e/f"],
            },
            Case {
                setup: vec![create("root/Makefile")],
                deletions: vec![],
                repeated: vec![
                    rename("root/Makefile", "root/makefile"),
                    rename("root/makefile", "root/Makefile"),
                ],
                expected: vec!["makefile"],
            },
            // <llm-prose>
            // `1` and `①` share a `SpellingKey`, even though no macOS volume treats them
            // as the same name.
            // </llm-prose>
            Case {
                setup: vec![create("root/1")],
                deletions: vec![],
                repeated: vec![create("root/①"), remove("root/①")],
                expected: vec!["①"],
            },
            Case {
                setup: vec![
                    mkdir("root/d"),
                    create("root/d/f"),
                    mkdir("out/other"),
                    create("out/other/f"),
                ],
                deletions: vec![remove("root/d/f")],
                repeated: vec![
                    Op::Exchange("root/d".into(), "out/other".into()),
                    Op::Exchange("root/d".into(), "out/other".into()),
                ],
                expected: vec!["d/f"],
            },
        ];
        for Case { setup, deletions, repeated, expected } in cases {
            let world = World::new(case, NANOSECOND);
            apply_and_settle(&world, &setup);
            let mut checker = Checker::new(&world, platform);
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &deletions);
            checker.expect_round(Vec::new(), SyncMode::Check);
            for _ in 0..2 {
                let before = checker.store.now();
                apply_and_settle(&world, &repeated);
                checker.expect_round(Vec::new(), SyncMode::Events);
                let expected = expected.iter().map(|path| rel(path)).collect();
                assert_eq!(deleted_since(&checker.store, before), expected);
            }
        }
    }
    check_cases(inotify, CaseRule::Sensitive);
    check_cases(fsevents, CaseRule::Sensitive);
    check_cases(fsevents, CaseRule::Insensitive);
}

// <llm-prose>
// `d/1` and `d/①` share a `SpellingKey` yet are different files, and `FILE` in
// `out/other` is a different file from `d/file`.
// </llm-prose>
#[test]
fn a_write_shows_that_a_file_was_there() {
    let names = [("1", "①"), ("file", "FILE")];
    let cases = [CaseRule::Sensitive, CaseRule::Insensitive];
    for (case, (known, other)) in cases.iter().flat_map(|case| names.map(|n| (*case, n)))
    {
        let world = World::new(case, NANOSECOND);
        let setup = [
            Op::Mkdir("root/d".into()),
            Op::Create(format!("root/d/{known}").into()),
            Op::Mkdir("out/other".into()),
            Op::Create(format!("out/other/{other}").into()),
        ];
        apply_and_settle(&world, &setup);
        let mut checker = Checker::new(&world, fsevents);
        checker.expect_round(Vec::new(), SyncMode::Check);
        let before = checker.store.now();
        let exchange = Op::Exchange("root/d".into(), "out/other".into());
        let write = Op::Write(format!("root/d/{other}").into());
        apply_and_settle(&world, &[exchange.clone(), write, exchange]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let gone = rel(&format!("d/{other}"));
        assert_eq!(deleted_since(&checker.store, before), BTreeSet::from([gone]));
    }
}

// <llm-prose>
// Because the view stores `d` while the event names `D`, gander has to report both `d/1`
// and `D/1` as deleted.
// </llm-prose>
#[test]
fn a_deletion_is_reported_with_the_new_name_of_the_directory() {
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    apply_and_settle(
        &world,
        &[Op::Mkdir("root/d".into()), Op::Create("root/d/1".into())],
    );
    let mut checker = Checker::new(&world, fsevents);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let before = checker.store.now();
    let rename = Op::Rename("root/d".into(), "root/D".into());
    apply_and_settle(&world, &[rename, Op::Remove("root/D/1".into())]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let gone = ["d", "d/1", "D/1"].map(rel);
    assert_eq!(deleted_since(&checker.store, before), BTreeSet::from(gone));
}

// --- What an answer owes ---

// <llm-prose>
// `owed_after` lets the cookie overtake `b`'s event, so only `b`'s write can be missed.
// </llm-prose>
#[test]
fn a_late_event_only_excuses_its_own_change() {
    let writes = [Op::Write("root/a".into()), Op::Write("root/b".into())];
    owed_after(fsevents, &writes, &[], |_| {}).expect("only `b` is missing");
}
