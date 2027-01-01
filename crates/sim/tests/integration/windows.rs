// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{
        LONG_ENOUGH_TO_SETTLE, NANOSECOND, apply_and_settle, changed_since,
        check_and_settle, has_failed_sync, rel,
    },
    platforms::{
        inotify::inotify,
        macos::{fsevents, macos},
        ports::ports,
        windows::windows,
    },
};
use std::{collections::BTreeSet, time::Duration};
use watchy_core::{
    directory_fds::DirectoryFds,
    engine::{Engine, Limits, SyncMode},
    path::RelPath,
    platform::{FileSystem, JournalUse, Platform},
    stat::Permissions,
    store::{Store, Visibility},
    windows::Windows,
};
use watchy_sim::{
    check::Checker,
    dirs::ListedMetadata,
    fs::{CaseRule, Descriptor, EACCES, EIO, ENOENT, FileIds, InodeReuse, Op},
    path::SimPath,
    platform::SimPlatform,
    windows::{JournalLimits, ListingIds, Overtaking, SimJournal, SimWindows},
    world::{Looks, Scheduled, SharedWorld, World},
};

// --- The handles on the root ---

// <llm-prose>
// After a refused request ends the watch, the sync still uses its handle for the
// remaining paths, so the handle must stay open until the next sync.
// </llm-prose>
#[test]
fn a_watch_that_dies_during_a_sync_keeps_its_handles() {
    let mut checker = six_files(windows);
    checker.world().borrow_mut().fail_call(second_request(), EIO);
    checker.expect_round(Vec::new(), SyncMode::Check);
}

pub fn second_request() -> u64 {
    let mut checker = six_files(windows);
    checker.expect_round(Vec::new(), SyncMode::Check);
    let starts = numbers_of_calls(&checker.world().borrow().log(), "start a request");
    *starts.get(1).expect("the sync reads events on its way")
}

pub fn six_files<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    let files = [0, 1, 2, 3, 4, 5].map(|n| Op::Create(format!("root/{n}").into()));
    world.borrow_mut().apply_all(&files);
    let mut checker = Checker::new(&world, platform);
    let limits = Limits { paths_between_events: 2, ..Limits::default() };
    checker.set_limits(limits);
    checker
}

// <llm-prose>
// Under Windows's older delete behavior, a deleted root's path stays occupied while
// watchy holds handles on it, so nobody can recreate the root until watchy closes them.
// </llm-prose>
#[test]
fn a_deleted_roots_path_is_free_after_two_syncs() {
    let mut checker = make_deleted_root_again(windows);
    let world = checker.world().clone();
    let is_free = world.borrow().fs.resolve(&SimPath::root()).is_ok();
    assert!(is_free, "the path is free\n{}", world.borrow().log());
    checker.expect_round(Vec::new(), SyncMode::Events);
}

pub fn make_deleted_root_again<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.deletes_stay_pending = true;
    let mut checker = Checker::new(&world, platform);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let root = SimPath::root();
    apply_and_settle(&world, &[Op::Remove(root.clone())]);
    apply_and_settle(&world, &[Op::Mkdir(root.clone())]);
    let is_taken = world.borrow().fs.resolve(&root).is_err();
    assert!(is_taken, "watchy's handles keep the path taken");
    for _ in 0..2 {
        checker.expect_unchecked_round(Vec::new(), SyncMode::Events);
    }
    let made = [Op::Mkdir(root), Op::Create("root/f".into())];
    apply_and_settle(&world, &made);
    checker
}

// <llm-prose>
// Comparing the root's file ID isn't enough:
//
// 1. A sync opens a handle on B (which replaced the root) and fails on its first read
//    below it, leaving A's files in the view.
// 2. A write in A keeps the size and timestamps, and B's handle doesn't report it. A then
//    returns with the file ID and metadata the view already has.
// </llm-prose>
#[test]
fn a_root_that_was_away_for_a_failed_sync_counts_as_changed() {
    let mut checker = move_root_away_and_back(windows, Some(first_look_at_new_root()));
    checker.expect_round(Vec::new(), SyncMode::Events);
}

pub fn first_look_at_new_root() -> u64 {
    let checker = move_root_away_and_back(windows, None);
    let log = checker.world().borrow().log();
    let sync = log.split("=== sync ").nth(3).expect("the sync after the move ran");
    let lists = numbers_of_calls(sync, "open \"\"");
    *lists.first().expect("the sync lists the new root")
}

pub fn move_root_away_and_back<P, F>(platform: F, failing_call: Option<u64>) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().apply(&Op::Create("root/f".into()));
    let mut checker = Checker::new(&world, platform);
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    checker.expect_round(Vec::new(), SyncMode::Events);
    apply_and_settle(&world, &[rename("root", "out/a"), Op::Mkdir("root".into())]);
    if let Some(call) = failing_call {
        world.borrow_mut().fail_call(call, EIO);
    }
    checker.expect_unchecked_round(Vec::new(), SyncMode::Events);
    let back = [
        Op::WriteKeepingTimes("out/a/f".into()),
        rename("root", "out/b"),
        rename("out/a", "root"),
    ];
    apply_and_settle(&world, &back);
    checker
}

fn numbers_of_calls(log: &str, wanted: &str) -> Vec<u64> {
    let calls =
        log.lines().filter(|line| line.starts_with("  ") && line.trim() != "waiting");
    let numbered = (1..).zip(calls);
    numbered.filter(|(_, call)| call.trim() == wanted).map(|(number, _)| number).collect()
}

// --- Events ---

// <llm-prose>
// On Windows, a stat can stay stale for many seconds after a memory-mapped write, so a
// `Modified` hint must record a change even when the metadata is unchanged.
// </llm-prose>
#[test]
fn a_write_that_keeps_the_times_is_found_by_its_event() {
    let mut checker = write_keeping_times(windows);
    checker.expect_round(Vec::new(), SyncMode::Events);
}

pub fn write_keeping_times<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().apply(&Op::Create("root/f".into()));
    let mut checker = Checker::new(&world, platform);
    // <llm-prose>
    // The file's timestamps must stop being recent so watchy trusts them.
    // </llm-prose>
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    checker.expect_round(Vec::new(), SyncMode::Events);
    apply_and_settle(&world, &[Op::WriteKeepingTimes("root/f".into())]);
    checker
}

// <llm-prose>
// A Windows directory handle generates no events for its own directory, so moving the
// root away and back generates no event for paths below it.
// </llm-prose>
#[test]
fn on_windows_a_root_that_moves_away_and_back_names_no_path() {
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    let made = ["root/d", "root/d/e"].map(|path| Op::Mkdir(path.into()));
    world.borrow_mut().apply_all(&made);
    let mut checker = Checker::new(&world, windows);
    let round = |checker: &mut Checker<_>, ops: &[Op]| {
        apply_and_settle(&world, ops);
        checker.expect_round(Vec::new(), SyncMode::Events);
    };
    round(&mut checker, &[]);
    // <llm-prose>
    // Without read permission, `root/d` can't be listed, so the view forgets its
    // contents.
    // </llm-prose>
    round(&mut checker, &[Op::Chmod("root/d".into(), Permissions::new(0o100))]);
    round(&mut checker, &[Op::Rename("root".into(), "out/away".into())]);
    round(&mut checker, &[Op::Rename("out/away".into(), "root".into())]);
}

// <llm-prose>
// The root has no `Modified` event of its own, so after it moves away and back, a
// replacement directly inside it must not be overtaken, or nothing would lead watchy to
// it.
// </llm-prose>
#[test]
fn on_windows_without_a_journal_a_replacement_in_a_root_that_moved_has_an_event() {
    for overtaking in [Overtaking::OldPath, Overtaking::NoEvent] {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.overtaking = overtaking;
        world.borrow_mut().windows.overtakes_only_replacements = true;
        let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
        let made = [
            rename("root", "out/a"),
            rename("out/a", "root"),
            Op::Create("root/a".into()),
        ];
        world.borrow_mut().apply_all(&made);
        let mut checker = Checker::new(&world, windows);
        checker.expect_round(Vec::new(), SyncMode::Events);
        // <llm-prose>
        // We leave the system clock alone here so the root's timestamps don't change.
        // </llm-prose>
        let replaced = [Op::Create("out/a".into()), rename("out/a", "root/a")];
        world.borrow_mut().apply_all(&replaced);
        checker.expect_round(Vec::new(), SyncMode::Events);
        view_matches(&checker.store, &world, "a")
            .unwrap_or_else(|message| panic!("{overtaking:?}: {message}"));
    }
}

// <llm-prose>
// The event about the new file `b` has the short name `b~1`, and `b` is deleted before watchy
// stats that name. The change journal was deleted and created again, so its record about `b` is
// lost too, and nothing says which file the event was about. The caller already knows `b`, and
// the next result reports the deletion.
// </llm-prose>
#[test]
fn on_windows_a_short_name_can_lead_nowhere_after_the_journal_was_made_again() {
    for removed in 0..20 {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.short_names = true;
        let limits = JournalLimits { remade_after: Some(1), ..JournalLimits::default() };
        world.borrow_mut().windows.journal = Some(SimJournal::new(limits));
        // <llm-prose>
        // `WindowsKernel::next_shortened` shortens the name in the sixth change's event.
        // </llm-prose>
        let setup = ["root/a", "out/a", "out/b", "out/c", "out/d"];
        world.borrow_mut().apply_all(&setup.map(|path| Op::Create(path.into())));
        let mut checker = Checker::new(&world, windows);
        checker.case = format!("removed after {removed} calls");
        let created = Scheduled {
            entered_early: Some(2),
            reported_late: Some(2),
            ..Scheduled::new(0, Op::Create("root/b".into()))
        };
        checker.expect_round(vec![created], SyncMode::Normal);
        let failing = Scheduled {
            entered_early: Some(4),
            reported_late: Some(2),
            ..Scheduled::new(0, Op::Create("root".into()))
        };
        let removal = Scheduled {
            announced_early: Some(3),
            entered_early: Some(6),
            reported_late: Some(1),
            ..Scheduled::new(removed, Op::Remove("root/b".into()))
        };
        checker.expect_round(vec![failing, removal], SyncMode::Normal);
        checker.expect_round(Vec::new(), SyncMode::Normal);
    }
}

// <llm-prose>
// `a` is created right before watchy starts to read the journal, so only the event is about it.
// The event has the short name `a~1`, and arrives after the first result has listed `a`. If `a`
// is deleted before watchy stats `a~1`, nothing says which file the event was about.
// </llm-prose>
#[test]
fn on_windows_a_short_name_can_lead_nowhere_before_the_journal_starts() {
    for created in 0..8 {
        for removed in 0..30 {
            let world = World::new(CaseRule::Insensitive, NANOSECOND);
            world.borrow_mut().windows.short_names = true;
            world.borrow_mut().windows.journal =
                Some(SimJournal::new(JournalLimits::default()));
            // <llm-prose>
            // `WindowsKernel::next_shortened` shortens the name in the sixth change's event.
            // </llm-prose>
            let setup = ["root/b", "out/a", "out/b", "out/c", "out/d"];
            let setup = setup.map(|path| Op::Create(path.into()));
            world.borrow_mut().apply_all(&setup);
            let mut checker = Checker::new(&world, windows);
            checker.case = format!("created after {created}, removed after {removed}");
            let creation = Scheduled {
                entered_early: Some(4),
                ..Scheduled::new(created, Op::Mkdir("root/a".into()))
            };
            checker.expect_round(vec![creation], SyncMode::Normal);
            let removal = Scheduled {
                announced_early: Some(2),
                entered_early: Some(6),
                ..Scheduled::new(removed, Op::Remove("root/a".into()))
            };
            checker.expect_round(vec![removal], SyncMode::Crawl);
            checker.expect_round(Vec::new(), SyncMode::Normal);
        }
    }
}

#[test]
fn on_windows_a_failed_sync_keeps_a_hint_with_a_short_name() {
    let mut failed_syncs = 0;
    // <llm-prose>
    // In `WindowsKernel::next_shortened`, the sixth change's event shortens the last path
    // component and the eighth shortens the first.
    // </llm-prose>
    let first_changes = [5, 7];
    let dirs = ["root", "root/d", "root/d/e"];
    let cases = dirs.iter().flat_map(|dir| first_changes.map(|count| (dir, count)));
    for (dir, first_changes) in cases {
        for error in [EIO, ENOENT, EACCES] {
            for call in 1.. {
                let world = World::new(CaseRule::Insensitive, NANOSECOND);
                world.borrow_mut().windows.short_names = true;
                let file = SimPath::from(format!("{dir}/a"));
                let dirs = [Op::Mkdir("root/d".into()), Op::Mkdir("root/d/e".into())];
                world.borrow_mut().apply_all(&dirs);
                world.borrow_mut().apply(&Op::Create(file.clone()));
                for other in 3..first_changes {
                    let path = format!("out/{other}");
                    world.borrow_mut().apply(&Op::Create(path.into()));
                }
                let mut checker = Checker::new(&world, windows);
                checker
                    .set_limits(Limits { pending_paths: Some(3), ..Limits::default() });
                checker.case =
                    format!("{file:?}, {first_changes}, {error:?}, call {call}");
                apply_and_settle(&world, &[]);
                checker.expect_round(Vec::new(), SyncMode::Events);
                apply_and_settle(&world, &[Op::WriteKeepingTimes(file)]);
                world.borrow_mut().fail_call(call, error);
                let outcome = checker.faulted_round(Vec::new(), SyncMode::Events);
                checker.expect(outcome);
                let was_called = !world.borrow().has_faults();
                world.borrow_mut().clear_faults();
                // <llm-prose>
                // If the fault hits a barrier call, the event is lost, and only changed
                // timestamps could show the write (a known limit).
                // </llm-prose>
                let lost = checker.engine.lost_events().map(|lost| lost.reason);
                if checker.engine.made_up_for().or(lost).is_some() {
                    assert!(was_called, "{}: nothing was lost", checker.case);
                    continue;
                }
                if has_failed_sync(&world) {
                    failed_syncs += 1;
                    // <llm-prose>
                    // While the root can't be listed, the hint stays a single entry, so
                    // it doesn't hit `pending_paths`.
                    // </llm-prose>
                    let mode = |bits| Op::Chmod("root".into(), Permissions::new(bits));
                    world.borrow_mut().apply(&mode(0o100));
                    for _ in 0..5 {
                        checker.expect_round(Vec::new(), SyncMode::Events);
                        assert_eq!(
                            checker.engine.lost_events(),
                            None,
                            "{}",
                            checker.case
                        );
                    }
                    world.borrow_mut().apply(&mode(0o755));
                }
                checker.expect_round(Vec::new(), SyncMode::Events);
                if !was_called {
                    break;
                }
            }
        }
    }
    assert!(failed_syncs > 0, "some calls make the sync fail");
}

// <llm-prose>
// ReFS generates no event while another handle to the deleted file is open.
// </llm-prose>
#[test]
fn on_windows_a_check_finds_a_deletion_without_an_event() {
    let mut checker = delete_without_events(windows);
    checker.expect_round(Vec::new(), SyncMode::Events);
    checker.expect_round(Vec::new(), SyncMode::Check);
}

pub fn delete_without_events<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.file_system = FileSystem::Refs;
    let made = [
        Op::Mkdir("root/d".into()),
        Op::Mkdir("root/d/empty".into()),
        Op::Create("root/d/f".into()),
    ];
    world.borrow_mut().apply_all(&made);
    let mut checker = Checker::new(&world, platform);
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let removed = ["root/d/f", "root/d/empty"].map(|path| Op::Remove(path.into()));
    apply_and_settle(&world, &removed);
    checker
}

// <llm-prose>
// On ReFS, closing the last handle to a deleted file updates the timestamps of the
// directory where the file was created, without generating an event. Keeping the old
// timestamps until a check is a known limit.
// </llm-prose>
#[test]
fn on_refs_closing_a_deleted_files_handle_moves_a_directorys_times_unseen() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Times {
        Stay,
        MoveAtClose,
    }
    #[derive(Clone, Copy, Debug)]
    enum Deleted {
        WhereItWasMade,
        AfterARename,
    }
    let check = |times: Times, deleted: Deleted| {
        let closes_move_times = times == Times::MoveAtClose;
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.file_system = FileSystem::Refs;
        world.borrow_mut().windows.journal =
            Some(SimJournal::new(JournalLimits::default()));
        world.borrow_mut().windows.closes_move_times = closes_move_times;
        let made = [
            Op::Mkdir("root/e".into()),
            Op::Mkdir("root/f".into()),
            Op::Create("root/e/x".into()),
        ];
        world.borrow_mut().apply_all(&made);
        let mut checker = Checker::new(&world, windows);
        checker.case = format!("{times:?}, {deleted:?}");
        apply_and_settle(&world, &[]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let (at, moved) = match deleted {
            Deleted::AfterARename => {
                ("root/f/y", Some(Op::Rename("root/e/x".into(), "root/f/y".into())))
            }
            Deleted::WhereItWasMade => ("root/e/x", None),
        };
        let deleted = [Op::Open(at.into()), Op::Remove(at.into())];
        let ops: Vec<Op> = moved.into_iter().chain(deleted).collect();
        apply_and_settle(&world, &ops);
        checker.expect_round(Vec::new(), SyncMode::Events);
        apply_and_settle(&world, &[Op::Close(Descriptor(0))]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let made_in = rel("e");
        let has_old_times = {
            let world = world.borrow();
            let real =
                world.fs.resolve(&"root/e".into()).expect("the directory is there");
            let real = world.fs.stat_inode(real);
            let seen =
                checker.store.get(&made_in).and_then(|state| state.stat().copied());
            seen.map(|seen| (seen.mtime, seen.ctime)) != Some((real.mtime, real.ctime))
        };
        let log = world.borrow().log();
        assert_eq!(has_old_times, closes_move_times, "{}\n{log}", checker.case);
        checker.expect_round(Vec::new(), SyncMode::Check);
    };
    for deleted in [Deleted::WhereItWasMade, Deleted::AfterARename] {
        check(Times::Stay, deleted);
        check(Times::MoveAtClose, deleted);
    }
}

#[test]
fn a_check_finds_a_link_without_an_event_and_a_write_after_it() {
    let link = |to: &str| Op::Link("root/d/a".into(), to.into());
    let write = || Op::Write("root/d/a".into());
    let rename = || Op::Rename("root/e".into(), "root/f".into());
    let orders = [
        vec![link("root/e/b"), write()],
        vec![rename(), link("root/f/b"), write()],
        vec![link("root/e/b"), rename(), write()],
        vec![link("root/e/b"), write(), rename()],
    ];
    let later = [Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE), write()];
    const STEPS: u32 = 8;
    for mode in [SyncMode::Events, SyncMode::EventsOnly, SyncMode::Check] {
        for changes in &orders {
            let combinations = STEPS.pow(changes.len() as u32);
            for combination in 0..combinations {
                let delay = |index| combination / STEPS.pow(index) % STEPS;
                let during = changes.iter().zip(0..);
                let during: Vec<_> = during
                    .map(|(op, index)| Scheduled::new(delay(index), op.clone()))
                    .collect();
                let world = World::new(CaseRule::Insensitive, NANOSECOND);
                world.borrow_mut().windows.file_system = FileSystem::Refs;
                world.borrow_mut().windows.links_are_silent = true;
                let mut checker = Checker::new(&world, windows);
                let tree = [
                    Op::Mkdir("root/d".into()),
                    Op::Mkdir("root/e".into()),
                    Op::Create("root/d/a".into()),
                ];
                apply_and_settle(&world, &tree);
                check_and_settle(&world, &mut checker, 2);
                checker.case = format!("{mode:?}, {during:?}");
                checker.expect_unchecked_round(during, mode);
                checker.expect_unchecked_round(Vec::new(), SyncMode::Events);
                apply_and_settle(&world, &later);
                checker.expect_unchecked_round(Vec::new(), SyncMode::Check);
                let outcome = checker.check_files();
                checker.expect(outcome);
            }
        }
    }
}

// --- The journal ---

// <llm-prose>
// Where ReFS generates no event, the volume's change journal still has a record. Each
// read here returns one record, so the barrier has to read twice.
// </llm-prose>
#[test]
fn on_windows_the_journal_leads_a_sync_to_deletions_without_events() {
    let mut checker = delete_with_journal(windows);
    checker.expect_round(Vec::new(), SyncMode::Events);
}

pub fn delete_with_journal<P, F>(platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.file_system = FileSystem::Refs;
    world.borrow_mut().windows.journal =
        Some(SimJournal::new(JournalLimits { batch: 1, ..JournalLimits::default() }));
    let made = ["root/d", "root/e", "root/d/empty", "root/e/empty", "out/empty"];
    world.borrow_mut().apply_all(&made.map(|path| Op::Mkdir(path.into())));
    let mut checker = Checker::new(&world, platform);
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let removed = ["out/empty", "root/d/empty", "root/e/empty"];
    apply_and_settle(&world, &removed.map(|path| Op::Remove(path.into())));
    checker
}

// <llm-prose>
// The journal drops old records when full, and another program can recreate it, either of
// which loses records watchy hasn't read.
// </llm-prose>
#[test]
fn on_windows_a_gap_in_the_journal_makes_the_next_sync_look_at_everything() {
    for gap in Gap::ALL {
        let mut checker = delete_before_gap(gap, windows);
        checker.expect_round(Vec::new(), SyncMode::Events);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Gap {
    Dropped,
    MadeAgain { at_old_numbers: bool },
}

impl Gap {
    pub const ALL: [Self; 3] = [
        Self::Dropped,
        Self::MadeAgain { at_old_numbers: false },
        Self::MadeAgain { at_old_numbers: true },
    ];
}

pub fn delete_before_gap<P, F>(gap: Gap, platform: F) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.file_system = FileSystem::Refs;
    let capacity = match gap {
        Gap::Dropped => 1,
        Gap::MadeAgain { .. } => usize::MAX,
    };
    world.borrow_mut().windows.journal =
        Some(SimJournal::new(JournalLimits { capacity, ..JournalLimits::default() }));
    let made = ["root/d", "root/d/empty", "out/a", "out/b"];
    world.borrow_mut().apply_all(&made.map(|path| Op::Mkdir(path.into())));
    let mut checker = Checker::new(&world, platform);
    checker.case = format!("{gap:?}");
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    // <llm-prose>
    // With a one-record journal, removing `out/a` and `out/b` pushes `root/d`'s record
    // out.
    // </llm-prose>
    let removed = ["root/d/empty", "out/a", "out/b"];
    apply_and_settle(&world, &removed.map(|path| Op::Remove(path.into())));
    match gap {
        Gap::Dropped => {}
        Gap::MadeAgain { at_old_numbers } => {
            let mut world = world.borrow_mut();
            let journal = world.windows.journal.as_mut().expect("the journal is there");
            journal.make_again(at_old_numbers);
        }
    }
    checker
}

// <llm-prose>
// Polling with `peek` marks a sync as due only for journal records about a directory in
// the view, or every build on the volume would keep every root syncing. That means the
// engine must rebuild its set of directory IDs whenever the view's directories change.
// </llm-prose>
#[test]
fn on_windows_a_tick_only_counts_journal_records_about_the_views_directories() {
    let Due { for_other_root, for_new_dir } = peek_after_new_dir(|_| {});
    assert!(!for_other_root, "a removal outside of the root, after a new directory");
    assert!(for_new_dir, "a removal in a directory that is new in the view");
}

pub struct Due {
    pub for_other_root: bool,
    pub for_new_dir: bool,
}

pub fn peek_after_new_dir(plant_mistake: fn(&mut Engine<Windows<SimWindows>>)) -> Due {
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.file_system = FileSystem::Refs;
    world.borrow_mut().windows.journal = Some(SimJournal::new(JournalLimits::default()));
    // <llm-prose>
    // Otherwise a new directory could reuse a removed directory's ID that a stale set
    // still contains.
    // </llm-prose>
    world.borrow_mut().fs.inode_reuse = InodeReuse::Never;
    let made = ["root/d", "root/d/empty", "out/a", "out/b"];
    world.borrow_mut().apply_all(&made.map(|path| Op::Mkdir(path.into())));
    let mut engine = Engine::new(windows(world.clone()));
    plant_mistake(&mut engine);
    let mut store = Store::new();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    assert!(!engine.peek(&store));

    world.borrow_mut().apply(&Op::Remove("out/a".into()));
    assert!(engine.peek(&store), "the first record, before a set is made");
    engine.sync(SyncMode::EventsOnly, &mut store).expect("the root is there");
    world.borrow_mut().apply(&Op::Remove("out/b".into()));
    assert!(!engine.peek(&store), "a removal outside of the root");
    world.borrow_mut().apply(&Op::Create("root/d/file".into()));
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    world.borrow_mut().apply(&Op::Create("out/file".into()));
    assert!(!engine.peek(&store), "a new file outside of the root, after an edit");
    world.borrow_mut().apply(&Op::Remove("root/d/empty".into()));
    assert!(engine.peek(&store), "a removal in a directory of the view");
    assert!(!engine.peek(&store), "the record was read");

    engine.sync(SyncMode::EventsOnly, &mut store).expect("the root is there");
    let empty = rel("d/empty");
    assert_eq!(store.get(&empty), None);

    if let Some(journal) = &mut world.borrow_mut().windows.journal {
        journal.set_batch(1);
    }
    for number in 0..10 {
        let path = format!("out/many{number}");
        world.borrow_mut().apply(&Op::Create(path.into()));
    }
    assert!(!engine.peek(&store), "many files outside of the root");

    let made = ["root/new", "root/new/empty", "root/new/other", "out/c"];
    world.borrow_mut().apply_all(&made.map(|path| Op::Mkdir(path.into())));
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    world.borrow_mut().apply(&Op::Remove("out/c".into()));
    let for_other_root = engine.peek(&store);
    world.borrow_mut().apply(&Op::Remove("root/new/empty".into()));
    Due { for_other_root, for_new_dir: engine.peek(&store) }
}

// <llm-prose>
// A change can finish after its directory is renamed, and its event then carries the old
// path or NTFS generates none. Watchy uses the journal record's file IDs to find it.
// Missing the change without a journal is a known limit.
// </llm-prose>
#[test]
fn on_windows_the_journal_finds_a_change_that_a_rename_overtakes() {
    let broken = [Broken::Nothing, Broken::NoJournal, Broken::Gap, Broken::NoListedIds];
    for case in broken.into_iter().flat_map(OvertakenCase::all) {
        for change in overtaken_changes() {
            let mut checker = overtake(case, &change, windows, |_| {});
            let outcome = checker.round(Vec::new(), SyncMode::Events);
            // <llm-prose>
            // Without a journal, the checker excuses ReFS deletions and renames out until
            // a check.
            // </llm-prose>
            let is_allowed =
                case.file_ids == FileIds::Refs && change.name_goes != NameGoes::No;
            let is_missed = case.broken == Broken::NoJournal
                && case.needs_journal(&change)
                && !is_allowed;
            if is_missed {
                checker.expect_noticed(outcome);
            } else {
                checker.expect(outcome);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OvertakenCase {
    pub overtaking: Overtaking,
    pub makes_new_dir: bool,
    pub file_ids: FileIds,
    pub broken: Broken,
}

impl OvertakenCase {
    pub fn all(broken: Broken) -> Vec<Self> {
        let overtakings = [Overtaking::Never, Overtaking::OldPath, Overtaking::NoEvent];
        let volumes = [
            (false, FileIds::Ntfs),
            (true, FileIds::Ntfs),
            (false, FileIds::Refs),
            (true, FileIds::Refs),
        ];
        let cases = overtakings.into_iter().flat_map(|overtaking| {
            volumes.map(|(makes_new_dir, file_ids)| Self {
                overtaking,
                makes_new_dir,
                file_ids,
                broken,
            })
        });
        cases.collect()
    }

    pub fn needs_journal(&self, change: &OvertakenChange) -> bool {
        match self.overtaking {
            Overtaking::Never => {
                self.file_ids == FileIds::Refs && change.name_goes == NameGoes::Removed
            }
            Overtaking::OldPath | Overtaking::NoEvent => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    Nothing,
    NoJournal,
    Gap,
    NoListedIds,
}

pub struct OvertakenChange {
    pub name: &'static str,
    pub ops: Vec<Op>,
    pub needs: Needs,
    pub name_goes: NameGoes,
}

// <llm-prose>
// Watchy needs this besides the record's parent when a change's event is wrong.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    // <llm-prose>
    // Listing the parent is enough because a name appeared, disappeared, or changed file
    // ID.
    // </llm-prose>
    Listing,
    File,
    Dir,
    // <llm-prose>
    // More files changed than the engine tracks IDs for (`changed_ids` is 8 in this
    // test).
    // </llm-prose>
    OneOfMany,
}

// <llm-prose>
// In the simulator, a volume that doesn't report every deletion reports none, so a
// removal needs the journal even without a rename.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameGoes {
    No,
    Removed,
    RenamedOut,
}

pub fn overtaken_changes() -> [OvertakenChange; 10] {
    let change = |name, ops: Vec<Op>, needs, name_goes| OvertakenChange {
        name,
        ops,
        needs,
        name_goes,
    };
    let siblings: Vec<String> =
        (0..8).map(|number| format!("root/f/s{number}")).collect();
    let write = |path: &str| Op::Write(path.into());
    let many: Vec<Op> = [write("root/f/c")]
        .into_iter()
        .chain(siblings.iter().map(|path| write(path)))
        .collect();
    let read_only = Permissions::new(0o444);
    let rename = |from: &str, to: &str| vec![Op::Rename(from.into(), to.into())];
    [
        change("a write", vec![write("root/f/c")], Needs::File, NameGoes::No),
        change(
            "a removal",
            vec![Op::Remove("root/f/c".into())],
            Needs::Listing,
            NameGoes::Removed,
        ),
        change(
            "an attribute change",
            vec![Op::Chmod("root/f/c".into(), read_only)],
            Needs::File,
            NameGoes::No,
        ),
        change(
            "an attribute change of a directory",
            vec![Op::Chmod("root/f/sub".into(), Permissions::new(0o555))],
            Needs::Dir,
            NameGoes::No,
        ),
        change(
            "a new file",
            vec![Op::Create("root/f/new".into())],
            Needs::Listing,
            NameGoes::No,
        ),
        change(
            "a rename into the directory",
            rename("root/spare", "root/f/in"),
            Needs::Listing,
            NameGoes::No,
        ),
        change(
            "a rename out of the directory",
            rename("root/f/c", "root/gone"),
            Needs::Listing,
            NameGoes::RenamedOut,
        ),
        change(
            "a hard link",
            vec![Op::Link("root/spare".into(), "root/f/link".into())],
            Needs::Listing,
            NameGoes::No,
        ),
        change(
            "a rename over another spelling",
            rename("root/spare", "root/f/C"),
            Needs::Listing,
            NameGoes::No,
        ),
        change("a write beside eight more", many, Needs::OneOfMany, NameGoes::No),
    ]
}

pub fn overtake<P, F, M>(
    case: OvertakenCase,
    change: &OvertakenChange,
    platform: F,
    plant_mistake: M,
) -> Checker<P>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
    M: FnOnce(&mut Checker<P>),
{
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.overtaking = case.overtaking;
    world.borrow_mut().fs.file_ids = case.file_ids;
    world.borrow_mut().windows.file_system = match case.file_ids {
        FileIds::Ntfs => FileSystem::Ntfs,
        FileIds::Refs => FileSystem::Refs,
    };
    let journal = match case.broken {
        Broken::Nothing | Broken::NoListedIds => Some(JournalLimits::default()),
        Broken::NoJournal => None,
        Broken::Gap => Some(JournalLimits { capacity: 1, ..JournalLimits::default() }),
    };
    world.borrow_mut().windows.journal = journal.map(SimJournal::new);
    if case.broken == Broken::NoListedIds {
        world.borrow_mut().windows.listing_ids = ListingIds::Missing;
    }
    // <llm-prose>
    // We create `c` first so it gets the lowest file ID in `e`.
    // </llm-prose>
    let made = [
        Op::Mkdir("root/e".into()),
        Op::Create("root/e/c".into()),
        Op::Mkdir("root/e/sub".into()),
        Op::Create("root/spare".into()),
    ];
    world.borrow_mut().apply_all(&made);
    for number in 0..8 {
        world.borrow_mut().apply(&Op::Create(format!("root/e/s{number}").into()));
    }
    let mut checker = Checker::new(&world, platform);
    checker.case = format!("{}, {case:?}", change.name);
    plant_mistake(&mut checker);
    checker.set_limits(Limits { changed_ids: 8, ..Limits::default() });
    apply_and_settle(&world, &[]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    // <llm-prose>
    // This sync reads the directory at its new path before the change happens.
    // </llm-prose>
    apply_and_settle(&world, &[Op::Rename("root/e".into(), "root/f".into())]);
    checker.expect_round(Vec::new(), SyncMode::Events);
    let new_dir = case.makes_new_dir.then(|| Op::Mkdir("root/e".into()));
    let foreign = match case.broken {
        Broken::Gap => Some(Op::Create("out/foreign".into())),
        Broken::Nothing | Broken::NoJournal | Broken::NoListedIds => None,
    };
    let ops: Vec<Op> =
        new_dir.into_iter().chain(change.ops.iter().cloned()).chain(foreign).collect();
    apply_and_settle(&world, &ops);
    checker
}

// <llm-prose>
// The write's event has the directory's old path, which is outside the root, and the
// journal loses the write's record. Watchy looks at every file, but `d/f` has the same
// size and timestamps as before, so nothing shows the write. That is a known limit.
// </llm-prose>
#[test]
fn on_windows_a_gap_in_the_journal_can_hide_a_write_that_keeps_the_times() {
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.overtaking = Overtaking::OldPath;
    world.borrow_mut().windows.journal =
        Some(SimJournal::new(JournalLimits { capacity: 1, ..JournalLimits::default() }));
    let made = [Op::Mkdir("out/d".into()), Op::Create("out/d/f".into())];
    world.borrow_mut().apply_all(&made);
    let mut checker = Checker::new(&world, windows);
    checker.expect_round(Vec::new(), SyncMode::Normal);
    apply_and_settle(&world, &[Op::Rename("out/d".into(), "root/d".into())]);
    for _ in 0..2 {
        checker.expect_round(Vec::new(), SyncMode::Normal);
    }
    // <llm-prose>
    // The journal only has room for one record, so the new file's record pushes out the
    // write's.
    // </llm-prose>
    let write = || Op::WriteKeepingTimes("root/d/f".into());
    apply_and_settle(&world, &[write(), Op::Create("out/a".into())]);
    for _ in 0..2 {
        checker.expect_round(Vec::new(), SyncMode::Normal);
    }
    checker.resume_clients();
    checker.expect_round(Vec::new(), SyncMode::Normal);
    let outcome = checker.check_clients();
    checker.expect(outcome);
    // <llm-prose>
    // The next write has an event with the right path, so watchy has to report it.
    // </llm-prose>
    let before = checker.store.now();
    apply_and_settle(&world, &[write()]);
    checker.expect_round(Vec::new(), SyncMode::Normal);
    assert_eq!(changed_since(&checker.store, before), [rel("d/f")].into());
}

// <llm-prose>
// Missing an overtaken write while the journal can't be read is a known limit. This test
// follows the failure and recovery:
//
// 1. The journal starts refusing reads, and watchy looks at every file once.
// 2. Watchy misses an overtaken write.
// 3. Every 30 seconds, watchy retries the journal. Even though `journal_state` succeeds,
//    a journal that still refuses reads isn't usable yet.
// 4. Once reads succeed again, watchy looks at every file once.
// </llm-prose>
#[test]
fn on_windows_a_journal_that_stops_working_misses_an_overtaken_write_until_it_is_back() {
    let JournalFailure {
        found_at_failure,
        missed,
        is_still_unusable,
        looks_in_try,
        missed_after_try,
        journal,
        right,
        log,
    } = stop_journal(windows);
    found_at_failure.unwrap_or_else(|message| panic!("{message}\n{log}"));
    assert!(missed.is_err(), "the write is missed without the journal\n{log}");
    assert!(is_still_unusable, "a journal that refuses reads isn't back\n{log}");
    assert_eq!(looks_in_try, 0, "a try that fails looks at no file\n{log}");
    assert!(missed_after_try.is_err(), "{log}");
    assert_eq!(journal, JournalUse::Reading, "{log}");
    right.unwrap_or_else(|message| panic!("{message}\n{log}"));
}

pub struct JournalFailure {
    pub found_at_failure: Result<(), String>,
    pub missed: Result<(), String>,
    pub is_still_unusable: bool,
    pub looks_in_try: usize,
    pub missed_after_try: Result<(), String>,
    pub journal: JournalUse,
    pub right: Result<(), String>,
    pub log: String,
}

pub fn stop_journal<P: Platform>(platform: fn(SharedWorld) -> P) -> JournalFailure {
    let world = World::new(CaseRule::Insensitive, NANOSECOND);
    world.borrow_mut().windows.overtaking = Overtaking::OldPath;
    world.borrow_mut().windows.journal = Some(SimJournal::new(JournalLimits::default()));
    let made = [
        Op::Mkdir("root/e".into()),
        Op::Create("root/e/c".into()),
        Op::Create("root/other".into()),
    ];
    world.borrow_mut().apply_all(&made);
    let mut engine = Engine::new(platform(world.clone()));
    let mut store = Store::new();
    let mut sync = |ops: &[Op]| {
        apply_and_settle(&world, ops);
        engine.sync(SyncMode::Events, &mut store).expect("the root is there");
        (engine.platform().watcher_stats().journal, store.clone())
    };
    let refuse = |refuses: bool| {
        let mut world = world.borrow_mut();
        world.windows.journal.as_mut().expect("the world has a journal").refuses_reads =
            refuses;
    };
    let looks_at_other = || world.borrow().log().matches("stat \"other\"").count();
    let wait = Op::AdvanceClock(Duration::from_secs(31));

    sync(&[]);
    // <llm-prose>
    // Step 1. Reads start failing while an overtaken write's record is in the journal.
    // </llm-prose>
    sync(&[Op::Rename("root/e".into(), "root/d".into())]);
    refuse(true);
    let (journal, view) =
        sync(&[Op::Write("root/d/c".into()), Op::Create("root/new".into())]);
    let found_at_failure = view_matches(&view, &world, "d/c");
    sync(&[Op::Rename("root/d".into(), "root/e".into())]);
    let is_unusable = |journal| match journal {
        JournalUse::Unusable { .. } => true,
        JournalUse::NotNeeded | JournalUse::Reading => false,
    };
    assert!(is_unusable(journal), "{journal:?}\n{}", world.borrow().log());
    // <llm-prose>
    // Step 2.
    // </llm-prose>
    sync(&[Op::Rename("root/e".into(), "root/f".into())]);
    let (_, view) = sync(&[Op::Write("root/f/c".into())]);
    let missed = view_matches(&view, &world, "f/c");
    // <llm-prose>
    // Step 3.
    // </llm-prose>
    let looks_before = looks_at_other();
    let (journal, view) = sync(std::slice::from_ref(&wait));
    let is_still_unusable = is_unusable(journal);
    let looks_in_try = looks_at_other() - looks_before;
    let missed_after_try = view_matches(&view, &world, "f/c");
    // <llm-prose>
    // Step 4.
    // </llm-prose>
    refuse(false);
    let (journal, view) = sync(&[wait.clone(), wait]);
    let right = ["f", "f/c", "other", "new"]
        .iter()
        .try_for_each(|path| view_matches(&view, &world, path));
    let log = world.borrow().log();
    JournalFailure {
        found_at_failure,
        missed,
        is_still_unusable,
        looks_in_try,
        missed_after_try,
        journal,
        right,
        log,
    }
}

// <llm-prose>
// After a journal gap, watchy looks at every file, but clients must hear about only the
// files that changed, or jj would reread its whole repository.
// </llm-prose>
#[test]
fn on_windows_a_look_at_every_file_reports_only_the_files_that_changed() {
    let world_with = |capacity: usize, files: usize| {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.journal =
            Some(SimJournal::new(JournalLimits { capacity, ..JournalLimits::default() }));
        world.borrow_mut().apply(&Op::Mkdir("root/d".into()));
        for number in 0..files {
            let path = format!("root/d/f{number:04}");
            world.borrow_mut().apply(&Op::Create(path.into()));
        }
        world
    };

    let world = world_with(2, 1000);
    let mut engine = Engine::new(windows(world.clone()));
    let mut store = Store::new();
    apply_and_settle(&world, &[]);
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let before = store.now();
    let written = ["root/d/f0003", "root/d/f0500", "root/d/f0999"];
    let ops: Vec<Op> = written.iter().map(|path| Op::Write((*path).into())).collect();
    apply_and_settle(&world, &ops);
    apply_and_settle(&world, &[Op::Create("out/foreign".into())]);
    let looks_before = world.borrow().log().matches("stat \"f0001\"").count();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let looks = world.borrow().log().matches("stat \"f0001\"").count() - looks_before;
    assert_eq!(looks, 1, "the gap makes watchy look at a file that didn't change");
    let expected = BTreeSet::from(["d/f0003", "d/f0500", "d/f0999"].map(rel));
    assert_eq!(changed_since(&store, before), expected, "after a gap");

    let world = world_with(usize::MAX, 109);
    let mut engine = Engine::new(windows(world.clone()));
    let mut store = Store::new();
    apply_and_settle(&world, &[]);
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let before = store.now();
    let written: Vec<String> =
        (0..9).map(|number| format!("d/f{:04}", number * 10)).collect();
    let ops: Vec<Op> =
        written.iter().map(|path| Op::Write(format!("root/{path}").into())).collect();
    apply_and_settle(&world, &ops);
    let looks_before = world.borrow().log().matches("stat \"f0001\"").count();
    engine.sync(SyncMode::Events, &mut store).expect("the root is there");
    let looks = world.borrow().log().matches("stat \"f0001\"").count() - looks_before;
    assert_eq!(looks, 0, "a file that no record names isn't looked at");
    let expected: BTreeSet<RelPath> = written.iter().map(|path| rel(path)).collect();
    assert_eq!(changed_since(&store, before), expected, "with many changed files");
}

// --- The IDs in a listing ---

// <llm-prose>
// A rename over a file can finish after its directory is renamed. The directory's
// `Modified` event triggers a listing, where only the entry's file ID reveals the
// replacement.
//
// On ReFS, every directory's file ID has 0 in its low half, so comparing only that half
// misses a replaced directory.
// </llm-prose>
#[test]
fn on_windows_a_listing_finds_a_file_that_was_replaced_unseen() {
    for right in Replacement::all() {
        let (checker, outcome) = right.run(|_| {});
        checker.expect(outcome);
        let log = checker.world().borrow().log();
        let (_, after_rename) =
            log.rsplit_once("=== sync ").expect("the last sync is in the log");
        let is_read_again = after_rename.contains("stat \"other\"");
        assert!(!is_read_again, "{right:?}: another file isn't read again\n{log}");

        let without_ids = Replacement { listing_ids: ListingIds::Missing, ..right };
        let (checker, outcome) = without_ids.run(|_| {});
        let log = checker.world().borrow().log();
        assert!(outcome.is_err(), "{right:?}: without IDs it is missed\n{log}");
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Replacement {
    pub overtaking: Overtaking,
    pub listing_ids: ListingIds,
    pub file_ids: FileIds,
    pub replaces_dir: bool,
}

impl Replacement {
    pub fn all() -> Vec<Self> {
        let mut all = Vec::new();
        for overtaking in [Overtaking::OldPath, Overtaking::NoEvent] {
            for file_ids in [FileIds::Ntfs, FileIds::Refs] {
                for replaces_dir in [false, true] {
                    let listing_ids = ListingIds::Right;
                    all.push(Self { overtaking, listing_ids, file_ids, replaces_dir });
                }
            }
        }
        all
    }

    pub fn run(
        self,
        plant_mistake: fn(&mut Checker<Windows<SimWindows>>),
    ) -> (Checker<Windows<SimWindows>>, Result<(), String>) {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        world.borrow_mut().windows.overtaking = self.overtaking;
        world.borrow_mut().windows.listing_ids = self.listing_ids;
        world.borrow_mut().fs.file_ids = self.file_ids;
        let entry = |path: &str| {
            if self.replaces_dir {
                Op::Mkdir(path.into())
            } else {
                Op::Create(path.into())
            }
        };
        let made = [
            Op::Mkdir("root/e".into()),
            entry("root/e/c"),
            Op::Create("root/e/other".into()),
            entry("root/spare"),
        ];
        world.borrow_mut().apply_all(&made);
        let mut checker = Checker::new(&world, windows);
        checker.case = format!("{self:?}");
        plant_mistake(&mut checker);
        apply_and_settle(&world, &[]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        apply_and_settle(&world, &[Op::Rename("root/e".into(), "root/f".into())]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let replaced = Op::Rename("root/spare".into(), "root/f/c".into());
        apply_and_settle(&world, &[replaced]);
        let is_moved = world.borrow().fs.resolve(&"root/spare".into()).is_err();
        assert!(is_moved, "the rename works\n{}", world.borrow().log());
        // <llm-prose>
        // Without a journal, the checker would excuse a miss, so we check the view
        // ourselves.
        // </llm-prose>
        let outcome = checker
            .round(Vec::new(), SyncMode::Events)
            .and_then(|()| view_matches(&checker.store, &world, "f/c"));
        (checker, outcome)
    }
}

// <llm-prose>
// Another process can swap a file away and back between the listing and the stat, so the
// stat sees the view's old file. That mustn't make watchy stop comparing listed IDs.
// </llm-prose>
#[test]
fn on_windows_a_file_that_is_swapped_back_during_a_sync_keeps_listed_ids_in_use() {
    let mut seen_between = 0;
    for swapped_back_after in 0..40 {
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        let made = [
            Op::Mkdir("root/e".into()),
            Op::Mkdir("root/hold".into()),
            Op::Create("root/e/x".into()),
            Op::Create("root/b".into()),
            Op::Create("root/c".into()),
        ];
        world.borrow_mut().apply_all(&made);
        let mut checker = Checker::new(&world, windows);
        let log = || world.borrow().log();
        checker.case = format!("after {swapped_back_after} calls");
        apply_and_settle(&world, &[]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        let swap = [
            Op::Rename("root/e/x".into(), "root/hold/a".into()),
            Op::Rename("root/b".into(), "root/e/x".into()),
        ];
        apply_and_settle(&world, &swap);
        let back = vec![
            Scheduled::new(
                swapped_back_after,
                Op::Rename("root/e/x".into(), "root/b".into()),
            ),
            Scheduled::new(0, Op::Rename("root/hold/a".into(), "root/e/x".into())),
            Scheduled::new(0, Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)),
        ];
        checker.expect_round(back, SyncMode::Events);
        let since_swap = log();
        let since_swap = since_swap
            .split_once("Rename(\"root/b\", \"root/e/x\")")
            .expect("the swap is in the log")
            .1;
        let (before_back, after_back) = since_swap
            .split_once("Rename(\"root/hold/a\", \"root/e/x\")")
            .expect("the swap back is in the log");
        let has_listed = before_back
            .split_once("open \"e\"")
            .is_some_and(|(_, rest)| rest.contains("getdents"));
        if has_listed && after_back.contains("stat \"x\"") {
            seen_between += 1;
        }
        checker.expect_round(Vec::new(), SyncMode::Events);
        // <llm-prose>
        // Only the listing's file IDs can catch the replacement below.
        // </llm-prose>
        world.borrow_mut().windows.overtaking = Overtaking::OldPath;
        apply_and_settle(&world, &[Op::Rename("root/e".into(), "root/f".into())]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        apply_and_settle(&world, &[Op::Rename("root/c".into(), "root/f/x".into())]);
        checker.expect_round(Vec::new(), SyncMode::Events);
        // <llm-prose>
        // Without a journal, the checker would excuse a miss here.
        // </llm-prose>
        checker.expect(view_matches(&checker.store, &world, "f/x"));
    }
    assert!(
        seen_between > 0,
        "no case had the swap back between the listing and the look"
    );
}

fn view_matches(store: &Store, world: &SharedWorld, path: &str) -> Result<(), String> {
    let in_root = rel(path);
    let seen = store.get(&in_root).and_then(|state| state.stat().copied());
    let world = world.borrow();
    let real = world.fs.resolve(&SimPath::in_root(&in_root)).ok();
    let real = real.map(|ino| world.fs.stat_inode(ino));
    if seen == real {
        Ok(())
    } else {
        Err(format!("{path}: {real:?}, but the view has {seen:?}"))
    }
}

// --- The same on every system ---

#[test]
fn a_change_in_an_unopened_directory_isnt_a_change_of_it() {
    fn check<P: SimPlatform>(platform: fn(SharedWorld) -> P) {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(&world, &[Op::Mkdir("root/ignored".into())]);
        let mut checker = Checker::new(&world, platform);
        let ignored = rel("ignored");
        checker.hide(ignored.clone(), Visibility::ContentsHidden);
        check_and_settle(&world, &mut checker, 2);
        let is_reported = |checker: &mut Checker<P>, op: Op, mode| {
            let before = checker.store.now();
            apply_and_settle(&world, &[op]);
            checker.expect_round(Vec::new(), mode);
            changed_since(&checker.store, before).contains(&ignored)
        };
        for mode in [SyncMode::Events, SyncMode::Check, SyncMode::Crawl] {
            let inside = Op::Mkdir(format!("root/ignored/{mode:?}").into());
            assert!(!is_reported(&mut checker, inside, mode), "{mode:?}");
        }
        let known = checker.store.get(&ignored).expect("it is listed");
        let ino = world.borrow().fs.resolve(&"root/ignored".into()).expect("it exists");
        let on_disk = world.borrow().fs.stat_inode(ino);
        assert_eq!(known.stat(), Some(&on_disk), "the view has the new times");
        let chmod = Op::Chmod("root/ignored".into(), Permissions::new(0o700));
        assert!(is_reported(&mut checker, chmod, SyncMode::Crawl));
    }
    check(inotify);
    check(ports);
    check(windows);
    check(fsevents);
    check(|world| macos(world, DirectoryFds::at_most(usize::MAX)));
}

// <llm-prose>
// On illumos, no event includes the new file's name.
// </llm-prose>
#[test]
fn a_new_file_doesnt_lead_to_a_look_at_its_neighbors() {
    fn looks<P: SimPlatform>(platform: fn(SharedWorld) -> P, neighbors: u64) -> Looks {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let mut setup = vec![Op::Mkdir("root/d".into())];
        let files = (0..neighbors).map(|n| format!("root/d/{n}"));
        setup.extend(files.map(|path| Op::Create(path.into())));
        apply_and_settle(&world, &setup);
        let mut checker = Checker::new(&world, platform);
        check_and_settle(&world, &mut checker, 3);
        apply_and_settle(&world, &[Op::Create("root/d/new".into())]);
        let before = world.borrow().looks;
        checker.expect_round(Vec::new(), SyncMode::Normal);
        let after = world.borrow().looks;
        Looks {
            stats: after.stats - before.stats,
            listings: after.listings - before.listings,
        }
    }
    // <llm-prose>
    // On macOS, a note has no filename either, but the listing includes every file's
    // metadata.
    // </llm-prose>
    let on_macos = |world: SharedWorld| {
        world.borrow_mut().listed_metadata = ListedMetadata::Files;
        macos(world, DirectoryFds::at_most(usize::MAX))
    };
    for neighbors in [5, 50] {
        let few = Looks { stats: 4, listings: 1 };
        assert_eq!(looks(inotify, neighbors), few);
        assert_eq!(looks(windows, neighbors), few);
        assert_eq!(looks(on_macos, neighbors), Looks { stats: 5, listings: 1 });
        assert_eq!(looks(ports, neighbors), Looks { stats: neighbors + 6, listings: 1 });
    }
}
