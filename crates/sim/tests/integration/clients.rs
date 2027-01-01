// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{
        LONG_ENOUGH_TO_SETTLE, NANOSECOND, apply_and_settle, away_and_back,
        check_and_settle, lose_events, rel,
    },
    platforms::{
        inotify::inotify,
        macos::{fsevents, macos},
        ports::ports,
        windows::windows,
    },
    ports::SPARE_PLACES,
};
use std::time::Duration;
use watchgoose_core::{
    directory_fds::DirectoryFds,
    engine::SyncMode,
    store::{Record, Visibility},
};
use watchgoose_sim::{
    check::Checker,
    client::Plan,
    fs::{CaseRule, EIO, Op},
    path::SimPath,
    platform::SimPlatform,
    windows::{JournalLimits, SimJournal},
    world::{Scheduled, SharedWorld, World},
};

// --- Changes during a look ---

#[test]
fn clients_that_look_at_the_disk_find_ordinary_changes() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        for after in 0..40 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let files = ["root/d/removed", "root/d/renamed", "root/d/written"];
            let mut setup = vec![Op::Mkdir("root/d".into())];
            setup.extend(files.map(|file| Op::Create(file.into())));
            apply_and_settle(&world, &setup);
            let mut checker = Checker::new(&world, platform);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let changes = [
                Op::Create("root/d/new".into()),
                Op::Remove("root/d/removed".into()),
                Op::Rename("root/d/renamed".into(), "root/moved".into()),
                Op::Write("root/d/written".into()),
            ];
            for change in &changes {
                world.borrow_mut().apply(change);
                let during = Scheduled::new(after, Op::Write("root/d/written".into()));
                checker.expect_round(vec![during], SyncMode::Check);
            }
            checker.expect_round(Vec::new(), SyncMode::Check);
            let outcome = checker.check_clients();
            checker.expect(outcome);
        }
    }
    check(inotify);
    check(ports);
    check(fsevents);
}

#[test]
fn a_client_hears_that_a_directory_was_away() {
    check_client_after_swap(inotify, Loss::Nothing);
    check_client_after_swap(ports, Loss::Nothing);
    for fds in [0, 1, usize::MAX] {
        let platform = |world| macos(world, DirectoryFds::at_most(fds));
        check_client_after_swap(platform, Loss::Nothing);
    }
}

#[test]
fn a_client_starts_over_after_events_were_lost() {
    check_client_after_swap(inotify, Loss::Everything);
    check_client_after_swap(fsevents, Loss::Everything);
}

#[test]
fn a_client_looks_again_where_events_were_lost() {
    check_client_after_swap(fsevents, Loss::BelowDir);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loss {
    Nothing,
    Everything,
    BelowDir,
}

// <llm-prose>
// Some timings move `d` away while clients look at `d/written`, so clients must recheck
// `d/written` even though the file itself didn't change.
// </llm-prose>
fn check_client_after_swap<P: SimPlatform, F: Fn(SharedWorld) -> P>(
    platform: F,
    loss: Loss,
) {
    let mut missed_looks = 0;
    for away_after in 0..40 {
        for back_after in 0..8 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let written = Op::Create("root/d/written".into());
            apply_and_settle(&world, &[Op::Mkdir("root/d".into()), written]);
            let mut checker = Checker::new(&world, &platform);
            checker.expect_round(Vec::new(), SyncMode::Check);
            apply_and_settle(&world, &[Op::Write("root/d/written".into())]);
            let during = away_and_back("root/d", away_after, back_after);
            checker.expect_round(during, SyncMode::Events);
            match loss {
                Loss::Nothing => {}
                Loss::Everything => lose_events(&world),
                Loss::BelowDir => {
                    let dir = rel("d");
                    let mut world = world.borrow_mut();
                    world.fsevents.take_events();
                    world.fsevents.report_dropped_below(dir);
                }
            }
            settle_and_check_clients(&world, &mut checker);
            missed_looks += world.borrow().missed_looks;
        }
    }
    assert!(missed_looks > 0, "a client has looked while `d` was away");
}

// <llm-prose>
// Moving `d` away and back before gander re-associates it generates no event, which is a
// known limit.
// </llm-prose>
#[test]
fn a_directory_can_be_away_between_two_associations() {
    let mut excused = 0;
    for calls in 0..4 {
        for away_after in 0..30 {
            for back_after in 0..12 {
                let world = World::new(CaseRule::Sensitive, NANOSECOND);
                let written = Op::Create("root/d/written".into());
                apply_and_settle(&world, &[Op::Mkdir("root/d".into()), written]);
                let mut checker = Checker::new(&world, ports);
                check_and_settle(&world, &mut checker, 2);
                apply_and_settle(&world, &[Op::Write("root/d/written".into())]);
                checker.clients.plan = Plan::Pause(calls);
                checker.expect_round(Vec::new(), SyncMode::Events);
                apply_and_settle(&world, &[Op::Create("root/d/new".into())]);
                checker.clients.plan = Plan::Finish;
                let during = away_and_back("root/d", away_after, back_after);
                checker.expect_round(during, SyncMode::Events);
                settle_and_check_clients(&world, &mut checker);
                excused += checker.clients.excused;
            }
        }
    }
    assert!(excused > 0, "a client wasn't told to look again");
}

#[test]
fn a_failed_sync_keeps_its_hints() {
    fail_sync_with_hints(inotify, |_| {}).expect("the clients are right on Linux");
    fail_sync_with_hints(ports, |_| {}).expect("the clients are right on illumos");
    fail_sync_with_hints(fsevents, |_| {}).expect("the clients are right on macOS");
}

pub fn fail_sync_with_hints<P: SimPlatform>(
    platform: fn(SharedWorld) -> P,
    plant_mistake: fn(&mut Checker<P>),
) -> Result<(), String> {
    let timings = (0..40).flat_map(|away| (1..12).map(move |failing| (away, failing)));
    for (away_after, failing_call) in timings {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let written = Op::Create("root/d/written".into());
        apply_and_settle(&world, &[Op::Mkdir("root/d".into()), written]);
        let mut checker = Checker::new(&world, platform);
        plant_mistake(&mut checker);
        for _ in 0..2 {
            checker.round(Vec::new(), SyncMode::Check)?;
            world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        }
        apply_and_settle(&world, &[Op::Write("root/d/written".into())]);
        let during = away_and_back("root/d", away_after, 4);
        checker.round(during, SyncMode::Events)?;
        world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        world.borrow_mut().fail_call(failing_call, EIO);
        checker.faulted_round(Vec::new(), SyncMode::Events)?;
        world.borrow_mut().clear_faults();
        for _ in 0..2 {
            checker.round(Vec::new(), SyncMode::Check)?;
        }
        checker.check_clients()?;
    }
    Ok(())
}

// --- Names that come and go ---

// <llm-prose>
// On illumos, events carry no names and the daemon never reports the root itself, so a
// client waiting only for messages must still receive one.
// </llm-prose>
#[test]
fn a_name_that_comes_and_goes_in_the_root_leads_to_a_message() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        let mut seen = 0;
        for (created_after, removed_after) in
            (0..24).flat_map(|created| (0..8).map(move |removed| (created, removed)))
        {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            apply_and_settle(&world, &[Op::Create("root/a".into())]);
            let mut checker = Checker::new(&world, platform);
            let new = "root/new";
            let during = vec![
                Scheduled::new(created_after, Op::Create(new.into())),
                Scheduled::new(removed_after, Op::Remove(new.into())),
            ];
            checker.expect_round(during, SyncMode::Events);
            let path = rel("new");
            let was_found = checker.store.record(&path).and_then(Record::stat).is_some();
            seen +=
                usize::from(!was_found && world.borrow_mut().is_seen_by_a_client(&path));
            settle_and_check_clients(&world, &mut checker);
        }
        assert!(seen > 0, "a client has seen `new`");
    }
    check(inotify);
    check(ports);
    check(fsevents);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
    check(|world| {
        world.borrow_mut().inotify.watch_limit = 0;
        inotify(world)
    });
}

// <llm-prose>
// In some runs, a client sees `new` while the root has no inotify watch, and `new` is
// deleted before the next sync adds an inotify watch again. Because the root itself
// changed, clients must still receive a message.
// </llm-prose>
#[test]
fn a_root_without_a_watch_for_a_moment_leads_to_a_message() {
    const ADD_WATCH: u64 = 6;
    let mut missed_watches = 0;
    let timings = (0..12).flat_map(|calls| (5..24).map(move |created| (calls, created)));
    for (calls, created_after) in timings {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let files =
            ["a", "b", "c", "d", "e", "f", "g", "h"].map(|name| format!("root/{name}"));
        apply_and_settle(&world, &files.map(|file| Op::Create(file.into())));
        let mut checker = Checker::new(&world, inotify);
        checker.clients.plan = Plan::Pause(calls);
        checker.expect_round(Vec::new(), SyncMode::Check);
        checker.clients.plan = Plan::Finish;
        world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        let during = vec![
            Scheduled::new(created_after, Op::Create("root/new".into())),
            Scheduled::new(16, Op::Remove("root/new".into())),
        ];
        // <llm-prose>
        // Call `ADD_WATCH + 1` removes the old inotify watch.
        // </llm-prose>
        for call in [ADD_WATCH, ADD_WATCH + 2] {
            world.borrow_mut().fail_call(call, EIO);
        }
        checker.expect_faulted_round(during, SyncMode::Crawl);
        world.borrow_mut().clear_faults();
        let new = rel("new");
        let has_no_watch = world.borrow().inotify.watch_count() == 0;
        let is_seen = world.borrow_mut().is_seen_by_a_client(&new);
        missed_watches += usize::from(has_no_watch && is_seen);
        settle_and_check_clients(&world, &mut checker);
    }
    assert!(missed_watches > 0, "a client saw `new` while the root had no watch");
}

// <llm-prose>
// Even though the view never held the first spelling, a client that saw it must hear that
// it's gone. Simulated FSEvents reports whatever name the directory had at the time of
// each event.
// </llm-prose>
#[test]
fn a_client_hears_that_a_name_is_spelled_differently_now() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        for (before, after) in [("NEW", "new"), ("\u{e9}", "e\u{301}")] {
            let mut seen = 0;
            for (created_after, renamed_after) in
                (0..32).flat_map(|created| (0..12).map(move |renamed| (created, renamed)))
            {
                let world = World::new(CaseRule::Insensitive, NANOSECOND);
                apply_and_settle(&world, &[Op::Mkdir("root/d".into())]);
                let mut checker = Checker::new(&world, platform);
                let [before, after] =
                    [before, after].map(|name| SimPath::from(format!("root/d/{name}")));
                let during = vec![
                    Scheduled::new(created_after, Op::Create(before.clone())),
                    Scheduled::new(renamed_after, Op::Rename(before.clone(), after)),
                ];
                checker.expect_round(during, SyncMode::Events);
                let before = before.relative_to_root().expect("it's in the root");
                let was_found =
                    checker.store.record(&before).and_then(Record::stat).is_some();
                seen += usize::from(
                    !was_found && world.borrow_mut().is_seen_by_a_client(&before),
                );
                settle_and_check_clients(&world, &mut checker);
            }
            assert!(seen > 0, "a client has seen the first name");
        }
    }
    check(fsevents);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

// <llm-prose>
// Because the event carries the directory's old name, a client that doesn't list
// directories can keep remembering `d/new/f`, which is a known limit.
// </llm-prose>
#[test]
fn an_event_can_have_the_old_name_of_a_directory() {
    let mut excused = 0;
    for removed_after in 0..24 {
        for calls in 0..12 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let dirs = ["root/d", "root/d/old"].map(|dir| Op::Mkdir(dir.into()));
            apply_and_settle(&world, &dirs);
            let mut checker = Checker::new(&world, inotify);
            checker.clients.plan = Plan::Pause(calls);
            checker.expect_round(Vec::new(), SyncMode::Check);
            checker.clients.plan = Plan::Finish;
            world.borrow_mut().apply_all(&[
                Op::Create("root/d/old/f".into()),
                Op::Rename("root/d/old".into(), "root/d/new".into()),
            ]);
            let remove = Scheduled::new(removed_after, Op::Remove("root/d/new/f".into()));
            checker.expect_round(vec![remove], SyncMode::Events);
            for _ in 0..2 {
                checker.expect_round(Vec::new(), SyncMode::Check);
            }
            let outcome = checker.check_clients();
            checker.expect(outcome);
            excused += checker.clients.excused;
        }
    }
    assert!(excused > 0, "a client remembers `d/new/f`");
}

// <llm-prose>
// When gander can't list `d`, its view never has `d/old`. A client that found `d/old`
// itself then keeps it after a rename replaces it with `d/OLD`, which is a known limit.
// </llm-prose>
#[test]
fn on_windows_a_replaced_name_is_only_reported_if_the_view_had_it() {
    let run = |source: &str, has_journal: bool, failing_call: Option<u64>| {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.journal =
            has_journal.then(|| SimJournal::new(JournalLimits::default()));
        let made = [
            Op::Mkdir("root/d".into()),
            Op::Create("root/d/old".into()),
            Op::Create("root/new".into()),
            Op::Create("out/new".into()),
        ];
        apply_and_settle(&world, &made);
        let mut checker = Checker::new(&world, windows);
        checker.case = format!("{source}, journal: {has_journal}, {failing_call:?}");
        if let Some(call) = failing_call {
            world.borrow_mut().fail_call(call, EIO);
        }
        checker.expect_faulted_round(Vec::new(), SyncMode::Events);
        let calls = world.borrow().calls();
        world.borrow_mut().clear_faults();
        let old = rel("d/old");
        let has_old = checker.store.get(&old).is_some();
        apply_and_settle(&world, &[Op::Rename(source.into(), "root/d/OLD".into())]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let clients = checker.check_clients();
        checker.expect(clients);
        (calls, has_old, checker.clients.excused)
    };
    for source in ["out/new", "root/new"] {
        for has_journal in [false, true] {
            let (calls, has_old, excused) = run(source, has_journal, None);
            assert_eq!((has_old, excused), (true, 0), "{source}, journal: {has_journal}");
            let mut limits_seen = 0;
            for call in 1..=calls {
                let (_, has_old, excused) = run(source, has_journal, Some(call));
                assert!(!has_old || excused == 0, "call {call}: the view had the name");
                limits_seen += excused;
            }
            assert!(limits_seen > 0, "the limit shows: {source}, journal: {has_journal}");
        }
    }
}

// --- Mounts ---

// <llm-prose>
// Because illumos can silently fail to watch a file, only the mount table's mtime reveals
// the unmount. The client crashes when `a` is first reported, so it looks only after the
// unmount.
// </llm-prose>
#[test]
fn an_unmount_at_an_unsettled_path_is_noticed() {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    world.borrow_mut().ports.failing_silently = 5;
    let mut checker = Checker::new(&world, ports);
    checker.expect_round(Vec::new(), SyncMode::Events);
    world.borrow_mut().apply(&Op::Create("root/a".into()));
    checker.clients.plan = Plan::Crash(0);
    let mount = Op::Mount("root/a".into());
    let during = vec![Scheduled::new(0, mount.clone())];
    checker.expect_round(during, SyncMode::Events);
    checker.clients.plan = Plan::Finish;
    // <llm-prose>
    // Advancing the system clock lets the second mount reuse the first mount's inode
    // number.
    // </llm-prose>
    for op in [Op::Unmount("root/a".into()), mount] {
        world.borrow_mut().apply_all(&[Op::AdvanceClock(NANOSECOND), op]);
        checker.expect_round(Vec::new(), SyncMode::Events);
    }
    checker.expect_round(Vec::new(), SyncMode::Check);
    let outcome = checker.check_clients();
    checker.expect(outcome);
}

// <llm-prose>
// When the event port has no room, gander can't tell that the volume at `b` was replaced
// by one that looks identical, which is a known limit. A client looking into the old
// volume as it disappears then doesn't hear about `b/f`.
// </llm-prose>
#[test]
fn a_client_can_look_into_a_volume_that_goes_away() {
    let mut excused = 0;
    for calls in 0..30 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().ports.limit = SPARE_PLACES;
        let mount = Op::Mount("root/b".into());
        let setup =
            [Op::Mkdir("root/b".into()), Op::Create("root/b/f".into()), mount.clone()];
        apply_and_settle(&world, &setup);
        let mut checker = Checker::new(&world, ports);
        checker.case = format!("the clients pause after {calls} calls");
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Create("root/b/new".into())]);
        checker.clients.plan = Plan::Pause(calls);
        checker.expect_round(Vec::new(), SyncMode::Normal);
        world.borrow_mut().apply_all(&[Op::Unmount("root/b".into()), mount]);
        checker.clients.plan = Plan::Finish;
        for _ in 0..3 {
            checker.expect_round(Vec::new(), SyncMode::Normal);
        }
        let outcome = checker.check_clients();
        checker.expect(outcome);
        excused += checker.clients.excused;
    }
    assert!(excused > 0, "some clients look at the wrong moment");
}

// <llm-prose>
// Tests the same known limit when clients can look while neither volume is mounted, so
// what they see depends on what lies underneath. When the event port has room, events
// arrive and make them look again.
// </llm-prose>
#[test]
fn a_client_can_look_between_two_volumes_that_look_the_same() {
    let mkdir = |path: &str| Op::Mkdir(path.into());
    let create = |path: &str| Op::Create(path.into());
    let remove = |path: &str| Op::Remove(path.into());
    let mount = |path: &str| Op::Mount(path.into());
    let cases = [
        BetweenVolumes {
            finds: "a file",
            setup: vec![mkdir("root/b"), create("root/b/a")],
            mount_point: "root/b/a",
            gap: vec![],
            second: vec![mount("root/b")],
        },
        BetweenVolumes {
            finds: "a directory instead of a file",
            setup: vec![mkdir("root/b"), mkdir("root/b/a")],
            mount_point: "root/b",
            gap: vec![],
            second: vec![mount("root/b")],
        },
        BetweenVolumes {
            finds: "nothing instead of a directory",
            setup: vec![mkdir("root/b")],
            mount_point: "root/b",
            gap: vec![remove("root/b")],
            second: vec![mkdir("root/b"), mount("root/b")],
        },
    ];
    for case in &cases {
        let mut excused = 0;
        for (calls, after) in (0..25).flat_map(|calls| (0..25).map(move |n| (calls, n))) {
            excused += case.run(SPARE_PLACES, calls, after);
            assert_eq!(case.run(usize::MAX, calls, after), 0, "events have no excuse");
        }
        assert!(excused > 0, "a client finds {}", case.finds);
    }
}

struct BetweenVolumes {
    finds: &'static str,
    setup: Vec<Op>,
    mount_point: &'static str,
    gap: Vec<Op>,
    second: Vec<Op>,
}

impl BetweenVolumes {
    fn run(&self, port_limit: usize, calls: u32, after: u32) -> usize {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        world.borrow_mut().ports.limit = port_limit;
        apply_and_settle(&world, &self.setup);
        let mut checker = Checker::new(&world, ports);
        checker.case = format!("{}: {calls}, {after}", self.finds);
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Mount(self.mount_point.into())]);
        checker.clients.plan = Plan::Pause(calls);
        checker.expect_round(Vec::new(), SyncMode::Normal);
        world.borrow_mut().apply(&Op::Unmount(self.mount_point.into()));
        world.borrow_mut().apply_all(&self.gap);
        // <llm-prose>
        // A deleted file's inode number is freed only after the system clock advances.
        // </llm-prose>
        world.borrow_mut().apply(&Op::AdvanceClock(NANOSECOND));
        checker.clients.plan = Plan::Finish;
        let mut during = vec![Scheduled::new(after, self.second[0].clone())];
        during.extend(self.second[1..].iter().map(|op| Scheduled::new(0, op.clone())));
        checker.expect_round(during, SyncMode::Normal);
        for _ in 0..2 {
            checker.expect_round(Vec::new(), SyncMode::Normal);
        }
        let outcome = checker.check_clients();
        checker.expect(outcome);
        checker.clients.excused
    }
}

// <llm-prose>
// The client opens `a` while a volume is mounted there, and pauses. The volume goes away before
// gander reads the mount table again, so the table looks unchanged (a known limit). Only then,
// the client reads the directory that it has open, and it is empty.
// </llm-prose>
#[test]
fn a_client_can_read_a_directory_of_a_volume_that_is_gone() {
    let mut excused = 0;
    for mounted in 0..30 {
        for pause in 0..12 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let setup = [Op::Mkdir("root/a".into()), Op::Create("root/a/b".into())];
            apply_and_settle(&world, &setup);
            let mut checker = Checker::new(&world, inotify);
            checker.case = format!("{mounted}, {pause}");
            checker.expect_round(Vec::new(), SyncMode::Normal);
            apply_and_settle(&world, &[Op::Create("root/a/new".into())]);
            checker.clients.plan = Plan::Pause(pause);
            let mount = Scheduled::new(mounted, Op::Mount("root/a".into()));
            checker.expect_round(vec![mount], SyncMode::Events);
            world.borrow_mut().apply(&Op::Unmount("root/a".into()));
            checker.clients.plan = Plan::Finish;
            for _ in 0..2 {
                checker.expect_round(Vec::new(), SyncMode::Normal);
            }
            let outcome = checker.check_clients();
            checker.expect(outcome);
            excused += checker.clients.excused;
        }
    }
    assert!(excused > 0, "some clients read the volume's directory");
}

// <llm-prose>
// No event reports that `b` is removed, because the kernel hasn't created the association of
// the root. The client sees that `b` is gone, but then a `zfs rollback` brings it back, also
// without an event (a known limit). `b` has other timestamps after that, but gander leaves out
// its contents, so it doesn't report those.
// </llm-prose>
#[test]
fn a_rollback_can_bring_an_unopened_directory_back() {
    let b = || SimPath::from("root/b");
    let mut excused = 0;
    for removed in 0..12 {
        for restored in 0..40 {
            let world = World::new(CaseRule::Sensitive, NANOSECOND);
            let time = Op::AdvanceClock(Duration::from_secs(10));
            world.borrow_mut().apply_all(&[Op::Mkdir(b()), Op::TakeSnapshot, time]);
            world.borrow_mut().ports.failing_silently = 1;
            let mut checker = Checker::new(&world, ports);
            checker.hide(rel("b"), Visibility::ContentsHidden);
            checker.case = format!("{removed}, {restored}");
            checker.expect_round(Vec::new(), SyncMode::Normal);
            let during = vec![
                Scheduled::new(removed, Op::Remove(b())),
                Scheduled::new(restored, Op::RollBack),
            ];
            checker.expect_round(during, SyncMode::Normal);
            world.borrow_mut().apply(&Op::Create("root/b/a".into()));
            checker.expect_round(Vec::new(), SyncMode::Normal);
            checker.expect_round(Vec::new(), SyncMode::Check);
            let outcome = checker.check_clients();
            checker.expect(outcome);
            excused += checker.clients.excused;
        }
    }
    assert!(excused > 0, "some clients look while the directory is gone");
}

// <llm-prose>
// Two known limits interact here:
//
// 1. A client looks while something is mounted on `dir`, and gander misses the mount.
// 2. The file then gets a hard link outside the root, which generates no event.
// </llm-prose>
#[test]
fn a_new_link_doesnt_hide_that_a_mount_was_unseen() {
    let timings =
        (0..60).flat_map(|mounted| (0..10).map(move |unmounted| (mounted, unmounted)));
    let mut wrong_clients = 0;
    for (mounted_after, unmounted_after) in timings {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let setup = [Op::Mkdir("root/dir".into()), Op::Create("root/dir/file".into())];
        apply_and_settle(&world, &setup);
        let mut checker = Checker::new(&world, inotify);
        checker.case = format!("{mounted_after}, {unmounted_after}");
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Write("root/dir/file".into())]);
        let during = vec![
            Scheduled::new(mounted_after, Op::Mount("root/dir".into())),
            Scheduled::new(unmounted_after, Op::Unmount("root/dir".into())),
        ];
        checker.expect_round(during, SyncMode::Events);
        apply_and_settle(&world, &[Op::Link("root/dir/file".into(), "out/link".into())]);
        for mode in [SyncMode::Events, SyncMode::Check] {
            checker.expect_round(Vec::new(), mode);
        }
        let outcome = checker.check_clients();
        checker.expect(outcome);
        wrong_clients += checker.clients.excused;
    }
    assert!(wrong_clients > 0, "a client has seen what was mounted");
}

fn settle_and_check_clients<P: SimPlatform>(
    world: &SharedWorld,
    checker: &mut Checker<P>,
) {
    apply_and_settle(world, &[]);
    check_and_settle(world, checker, 2);
    let outcome = checker.check_clients();
    checker.expect(outcome);
}
