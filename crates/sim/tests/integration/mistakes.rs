// SPDX-License-Identifier: MPL-2.0

use crate::{
    clients::fail_sync_with_hints,
    helpers::{
        EAGAIN, NANOSECOND, apply_and_settle, away_and_back, check_and_settle, owed_after,
    },
    inotify::{
        changes_with_later_ones, drop_hints, read_tree_for_the_first_time,
        write_to_a_reused_inode,
    },
    macos::fail_sync_after_loss,
    platforms::{
        inotify::inotify,
        macos::{fsevents, macos},
        ports::ports,
        windows::windows,
    },
    ports::{SPARE_PLACES, throw_event_of_directory_away},
    scenarios::{
        Activity, ILLUMOS, LINUX, MACOS, Scenario, check, scenarios, windows_scenarios,
    },
    windows::{
        Broken, Gap, Needs, OvertakenCase, Replacement, delete_before_gap,
        delete_with_journal, delete_without_events, first_look_at_new_root,
        make_deleted_root_again, move_root_away_and_back, overtake, overtaken_changes,
        peek_after_new_dir, second_request, six_files, stop_journal, write_keeping_times,
    },
    windows_mistakes::{WindowsMistake, mistaken_windows},
};
use hegel::TestCase;
use std::{
    mem,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use watchgoose_core::{
    clock::Moment,
    directory_fds::DirectoryFds,
    engine::{EngineMistake, Limits, SyncMode},
    errno::Errno,
    full_crawls::FullCrawls,
    path::RelPath,
    platform::{
        Barrier, ChangedDirs, Coverage, Hint, JournalLosses, ListError, Listed, Looked,
        LossReason, MountState, Platform, Scope, WatcherStats,
    },
    ports::AssociationId,
    store::Evidence,
    uncovered::Uncovered,
};
use watchgoose_sim::{
    check::Checker,
    fs::{CaseRule, EIO, ENOENT, ENOSPC, FileIds, Op},
    path::SimPath,
    platform::SimPlatform,
    world::{Scheduled, SharedWorld, System, World},
};

// --- Mistakes in the random tests ---

#[test]
fn the_checker_notices_mistakes_on_linux() {
    expect_mistakes_are_noticed(System::Linux);
}

#[test]
fn the_checker_notices_mistakes_on_macos() {
    expect_mistakes_are_noticed(System::MacOs);
}

#[test]
fn the_checker_notices_mistakes_on_illumos() {
    expect_mistakes_are_noticed(System::Illumos);
}

#[test]
fn the_checker_notices_mistakes_on_windows() {
    expect_mistakes_are_noticed(System::Windows);
}

// <llm-prose>
// We run the scenarios through `check_mistaken` with no mistake to make sure the
// `Mistaken` wrapper itself doesn't cause failures.
// </llm-prose>
#[test]
fn scenarios_have_enough_races() {
    static TOTAL: Mutex<Activity> = Mutex::new(Activity {
        changes: 0,
        failed: 0,
        scheduled: 0,
        too_late: 0,
        outdated_syncs: 0,
        missed_looks: 0,
        excused: 0,
        excused_paths: 0,
    });

    #[hegel::standalone_function(test_cases = 2_000, seed = SEED)]
    fn count(tc: TestCase, system: System) {
        let scenario = Scenario { logging: true, ..tc.draw(scenarios_on(system)) };
        let outcome = check_mistaken(&scenario, system, None);
        let activity = outcome.unwrap_or_else(|message| panic!("{message}"));
        let mut total = TOTAL.lock().expect("no test case panicked with this lock");
        total.changes += activity.changes;
        total.failed += activity.failed;
        total.scheduled += activity.scheduled;
        total.too_late += activity.too_late;
        total.outdated_syncs += activity.outdated_syncs;
        total.missed_looks += activity.missed_looks;
        total.excused += activity.excused;
        total.excused_paths += activity.excused_paths;
    }

    let total = |system| {
        *TOTAL.lock().expect("no test case panicked with this lock") =
            Activity::default();
        count(system);
        *TOTAL.lock().expect("no test case panicked with this lock")
    };
    // <llm-prose>
    // Because `SEED` is fixed, these counts change only when the scenarios or the
    // simulator change. Each system had about 55,000 changes (a third failed, and up to a
    // third of the scheduled ones arrived too late), 310 to 520 `missed_looks`, and 26,
    // 7, 36, and 3 excused paths in the order below.
    // </llm-prose>
    for (system, most_excused_paths) in [
        (System::Linux, 40),
        (System::MacOs, 20),
        (System::Illumos, 60),
        (System::Windows, 10),
    ] {
        let activity = total(system);
        assert!(
            activity.failed * 2 < activity.changes,
            "most changes work on {system:?}: {activity:?}"
        );
        assert!(
            activity.too_late * 2 < activity.scheduled,
            "changes race with syncs on {system:?}: {activity:?}"
        );
        assert!(
            activity.missed_looks > 100,
            "files disappear during looks on {system:?}: {activity:?}"
        );
        assert!(
            activity.excused * 1_000 < activity.changes,
            "clients are rarely excused on {system:?}: {activity:?}"
        );
        assert!(
            activity.excused_paths <= most_excused_paths,
            "wrong paths are rarely excused on {system:?}: {activity:?}"
        );
        if system == System::MacOs {
            assert!(
                activity.outdated_syncs > 200,
                "late events hide changes: {activity:?}"
            );
        }
    }
}

fn expect_mistakes_are_noticed(system: System) {
    static CAUGHT: AtomicBool = AtomicBool::new(false);

    #[hegel::standalone_function(test_cases = 100_000, seed = SEED)]
    fn try_mistake(tc: TestCase, system: System, bug: Bug, findings: Findings) {
        if CAUGHT.load(Ordering::Relaxed) {
            return;
        }
        let scenario = tc.draw(scenarios_on(system));
        let Err(message) = check_mistaken(&scenario, system, Some(bug)) else { return };
        if let Err(message) = check_mistaken(&scenario, system, None) {
            panic!("this fails without {bug:?} too: {message}");
        }
        let finding = message.lines().next().unwrap_or_default();
        if findings.iter().any(|expected| finding.contains(expected)) {
            CAUGHT.store(true, Ordering::Relaxed);
        }
    }

    for (bug, findings) in mistakes_on(system) {
        CAUGHT.store(false, Ordering::Relaxed);
        try_mistake(system, bug, findings);
        assert!(CAUGHT.load(Ordering::Relaxed), "{system:?}: {bug:?} is caught");
    }
}

// <llm-prose>
/// We pin the seed because tests that expect a mistake or race could otherwise fail by
/// chance.
// </llm-prose>
const SEED: Option<u64> = Some(1);

fn mistakes_on(system: System) -> Vec<(Bug, Findings)> {
    let in_platform = |mistake, findings| (Bug::InPlatform(mistake), findings);
    let in_engine = |mistake, findings| (Bug::InEngine(mistake), findings);
    let of_windows = |mistake, findings| (Bug::OfWindows(mistake), findings);
    let skips = |reason| in_engine(EngineMistake::SkipsUncovered(reason), SKIPPED);
    let mut mistakes = vec![
        in_platform(Mistake::LosesHint, UNHEARD_CHANGE),
        in_platform(Mistake::HidesFailedBarrier, LOST_CHANGE),
        in_platform(Mistake::DiscardsLateEvents, UNHEARD_CHANGE),
        in_platform(Mistake::HidesStatErrors, LOST_CHANGE),
        in_platform(Mistake::LosesEventsNeedlessly, WITHOUT_REASON),
        in_engine(EngineMistake::DropsHintsEarly, WITHOUT_REASON),
        in_engine(EngineMistake::ReportsOnlyTheTop, NOT_REPORTED),
        in_engine(EngineMistake::KeepsHistory, &["is from before a gap"]),
        in_engine(EngineMistake::ForgetsFailedSync, FORGOTTEN_LOSS),
        in_engine(EngineMistake::IgnoresUnopenedDirs, &["P2: "]),
        in_engine(EngineMistake::KeepsDoubts, &["no check announces the doubt"]),
        in_engine(EngineMistake::SkipsRequestedCrawl, &["a crawl was requested"]),
        in_engine(
            EngineMistake::FailsForAnyPath,
            &["sync failed although the root is there"],
        ),
    ];
    // <llm-prose>
    // Other tests catch the remaining mistakes because the random scenarios don't trigger
    // them or take too long:
    //
    // - `KeepsDirIds` shows up only in `Engine::peek`, which compares the directory IDs
    //   in records of the Windows change journal with the view's set. The scenarios never
    //   call `peek`.
    // - `CoversUnlistedDirs` needs a name created and deleted at the time of its
    //   directory's last change.
    // - `ClosesHandlesAtOnce` shows up only in a sync with a failed call, which the
    //   scenarios don't check against the files.
    // - `KeepsDeadHandles` only stops other programs from recreating the root.
    // - `HidesNewRoot` needs a write that preserves a file's timestamps in a root that
    //   was away during a failed sync.
    // - `SkipsUncovered(KeepsChanging)` doesn't trigger because simulated directories
    //   generate events.
    // - `GivesUpJournalQuietly`, `ComparesHalfIds`, and (on illumos)
    //   `SkipsUncovered(SeveralLinks)` take too long.
    // </llm-prose>
    mistakes.extend(match system {
        System::Linux => vec![
            in_platform(Mistake::ClaimsEvents, &["isn't watched, and gander can't know"]),
            in_platform(Mistake::NeverSettles, WRONG_REASON),
            skips(Uncovered::Refused(ENOSPC)),
            skips(Uncovered::NoEvents),
            skips(Uncovered::Unreadable),
            skips(Uncovered::SeveralLinks),
            skips(Uncovered::MountPoint),
            in_engine(EngineMistake::KeepsOldTombstones, NOT_REPORTED),
            // <llm-prose>
            // Only the Linux platform can return true from `Platform::can_miss_new_root`,
            // and only if the root's mount ID is missing or reusable rather than unique.
            // The other systems always return false, so on them a loss alone doesn't give
            // new ticks to files that look unchanged.
            // </llm-prose>
            in_engine(EngineMistake::KeepsTicksAfterLoss, NOT_REPORTED),
        ],
        System::MacOs => vec![
            in_platform(Mistake::NeverSettles, WRONG_REASON),
            in_platform(Mistake::ClaimsEvents, &["but isn't uncovered either"]),
            skips(Uncovered::NoEvents),
            skips(Uncovered::Unreadable),
            skips(Uncovered::SeveralLinks),
            in_platform(Mistake::LosesNotes, UNHEARD_CHANGE),
            in_platform(Mistake::LosesOwnHints, &["but isn't uncovered either"]),
            in_engine(EngineMistake::KeepsOldTombstones, NOT_REPORTED),
        ],
        // <llm-prose>
        // `KeepsOldTombstones` can't trigger here because illumos events never name a
        // file that has only a tombstone.
        // </llm-prose>
        System::Illumos => vec![
            in_platform(Mistake::ClaimsEvents, &["and gander can't know"]),
            in_platform(Mistake::NeverSettles, &["never settles"]),
            skips(Uncovered::Refused(EAGAIN)),
            skips(Uncovered::NoEvents),
            skips(Uncovered::Unreadable),
        ],
        System::Windows => vec![
            in_platform(Mistake::NeverSettles, WRONG_REASON),
            // <llm-prose>
            // When deletions generate no events, claiming coverage leaves checks with no
            // reason to list directories.
            // </llm-prose>
            in_platform(Mistake::ClaimsEvents, WRONG_VIEW),
            skips(Uncovered::Unreadable),
            skips(Uncovered::SeveralLinks),
            in_platform(Mistake::DowngradesModified, LOST_CHANGE),
            in_platform(Mistake::ReadsJournalOnce, LOST_CHANGE),
            in_platform(Mistake::ForgetsJournalGap, LOST_CHANGE),
            in_platform(Mistake::LosesTrackNeedlessly, &["for no reason"]),
            in_engine(EngineMistake::KeepsOldTombstones, NOT_REPORTED),
            in_engine(EngineMistake::HintsOneChangedDir, LOST_CHANGE),
            in_engine(EngineMistake::RecordsOnlyList, LOST_CHANGE),
            in_engine(EngineMistake::IgnoresListedIds, LOST_CHANGE),
            in_engine(EngineMistake::IgnoresUnlistedNames, LOST_CHANGE),
            in_engine(EngineMistake::ListsAfterLoss, LOST_CHANGE),
            in_engine(EngineMistake::ListsManyFiles, LOST_CHANGE),
            of_windows(WindowsMistake::ReadsOnce, LOST_CHANGE),
            of_windows(WindowsMistake::TakesLossAsEmpty, LOST_CHANGE),
            of_windows(WindowsMistake::DropsModified, LOST_CHANGE),
            of_windows(WindowsMistake::SkipsRootComparison, WRONG_VIEW),
            of_windows(
                WindowsMistake::AcceptsRefusedStart,
                &["sync failed although the root is there", "P3: "],
            ),
            of_windows(WindowsMistake::IgnoresFailedPacket, LOST_CHANGE),
            of_windows(WindowsMistake::StartsFirstRequestLate, LOST_CHANGE),
            of_windows(WindowsMistake::NoJournalOnNtfs, LOST_CHANGE),
            of_windows(WindowsMistake::DropsEventsWithJournal, LOST_CHANGE),
            of_windows(WindowsMistake::DropsParentsHighHalf, LOST_CHANGE),
            of_windows(WindowsMistake::DropsFilesHighHalf, LOST_CHANGE),
        ],
    });
    mistakes
}

type Findings = &'static [&'static str];

const WRONG_VIEW: Findings = &["P1: ", "P5: "];

const LOST_CHANGE: Findings = &["P1: ", "P3: ", "P5: "];

const UNHEARD_CHANGE: Findings = &["P1: ", "P3: ", "and gander can't know"];

const SKIPPED: Findings = &["P1: ", "P3: ", "but not because of"];
const WITHOUT_REASON: Findings = &["without a reason"];
const WRONG_REASON: Findings = &["can't be uncovered because of"];
const NOT_REPORTED: Findings = &["P3: ", "client ", "but it still has the tick"];

const FORGOTTEN_LOSS: Findings =
    &["events were lost, and the sync didn't read the tree", "P3: "];

fn check_mistaken(
    scenario: &Scenario,
    system: System,
    bug: Option<Bug>,
) -> Result<Activity, String> {
    let (mistake, engine_mistake, windows_mistake) = match bug {
        Some(Bug::InPlatform(mistake)) => (Some(mistake), None, None),
        Some(Bug::InEngine(mistake)) => (None, Some(mistake), None),
        Some(Bug::OfWindows(mistake)) => (None, None, Some(mistake)),
        None => (None, None, None),
    };
    let scenario = Scenario { engine_mistake, ..scenario.clone() };
    match system {
        System::Windows => check(&scenario, None, |world| {
            Mistaken::new(mistaken_windows(world, windows_mistake), mistake)
        }),
        System::Linux => {
            check(&scenario, None, |world| Mistaken::new(inotify(world), mistake))
        }
        System::MacOs => {
            let fds = DirectoryFds::at_most(scenario.directory_fds);
            check(&scenario, None, |world| Mistaken::new(macos(world, fds), mistake))
        }
        System::Illumos => {
            check(&scenario, None, |world| Mistaken::new(ports(world), mistake))
        }
    }
}

#[hegel::composite]
fn scenarios_on(tc: &TestCase, system: System) -> Scenario {
    match system {
        System::Linux => tc.draw(scenarios(LINUX)),
        System::MacOs => tc.draw(scenarios(MACOS)),
        System::Illumos => tc.draw(scenarios(ILLUMOS)),
        System::Windows => tc.draw(windows_scenarios()),
    }
}

// --- Planting a mistake ---

#[derive(Clone, Copy, Debug)]
enum Bug {
    InPlatform(Mistake),
    InEngine(EngineMistake),
    OfWindows(WindowsMistake),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mistake {
    LosesHint,
    HidesFailedBarrier,
    DiscardsLateEvents,
    HidesStatErrors,
    ClaimsEvents,
    NeverSettles,
    LosesEventsNeedlessly,
    LosesNotes,
    DelaysNotes,
    // <llm-prose>
    // Drops hints for directories that the platform stopped watching.
    // </llm-prose>
    LosesOwnHints,
    // --- Only on Windows ---
    //
    HidesNewRoot,
    DowngradesModified,
    ReadsJournalOnce,
    ForgetsJournalGap,
    GivesUpJournalQuietly,
    LosesTrackNeedlessly,
}

#[derive(Debug)]
struct Mistaken<P> {
    platform: P,
    mistake: Option<Mistake>,
    has_read_journal: bool,
    seen_losses: JournalLosses,
    delayed: Vec<Hint>,
}

impl<P: Platform> Mistaken<P> {
    fn new(platform: P, mistake: Option<Mistake>) -> Self {
        let seen_losses = JournalLosses::default();
        let delayed = Vec::new();
        Self { platform, mistake, has_read_journal: false, seen_losses, delayed }
    }

    fn makes(&self, mistake: Mistake) -> bool {
        self.mistake == Some(mistake)
    }

    fn change_hints(&mut self, hints: &mut [Hint]) {
        self.has_read_journal = false;
        if self.makes(Mistake::DowngradesModified) {
            for hint in hints {
                hint.evidence = match hint.evidence {
                    // <llm-prose>
                    // On Windows, only hints for `Modified` events have
                    // `Evidence::Names`.
                    // </llm-prose>
                    Evidence::Names | Evidence::Look => Evidence::Look,
                    Evidence::Event => Evidence::Event,
                };
            }
        }
    }

    fn mount(&self, mount: MountState) -> MountState {
        if self.makes(Mistake::HidesNewRoot) { MountState::Same } else { mount }
    }

    fn hides_loss(&mut self) -> bool {
        let losses = self.platform.watcher_stats().windows;
        let losses =
            losses.map_or_else(JournalLosses::default, |stats| stats.journal_losses);
        let seen = mem::replace(&mut self.seen_losses, losses);
        let has_failed = losses.failed > seen.failed;
        let has_gap =
            JournalLosses { failed: 0, ..losses } != JournalLosses { failed: 0, ..seen };
        (self.makes(Mistake::ForgetsJournalGap) && !has_failed)
            || (self.makes(Mistake::GivesUpJournalQuietly) && !has_gap)
    }

    fn coverage(&self, coverage: Coverage) -> Coverage {
        match coverage {
            Coverage::Uncovered(_) if self.makes(Mistake::ClaimsEvents) => {
                Coverage::Events
            }
            Coverage::Events if self.makes(Mistake::NeverSettles) => {
                Coverage::Uncovered(Uncovered::Unsettled)
            }
            Coverage::Uncovered(_) | Coverage::Events => coverage,
        }
    }
}

impl<P: Platform> Platform for Mistaken<P> {
    type Root = P::Root;

    fn moment(&mut self) -> Moment {
        self.platform.moment()
    }

    fn open_root(&mut self) -> Result<P::Root, Errno> {
        self.platform.open_root()
    }

    fn collect_hints(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let barrier = self.platform.collect_hints(hints);
        self.change_hints(hints);
        hints.append(&mut self.delayed);
        barrier
    }

    fn barrier(&mut self, hints: &mut Vec<Hint>) -> Barrier {
        let barrier = self.platform.barrier(hints);
        self.change_hints(hints);
        match self.mistake {
            Some(Mistake::LosesHint) => {
                hints.pop();
                barrier
            }
            Some(Mistake::HidesFailedBarrier) => Ok(()),
            Some(Mistake::LosesEventsNeedlessly) => Err(LossReason::EventsDropped),
            Some(Mistake::DiscardsLateEvents) => {
                let _ = self.platform.collect_hints(&mut Vec::new());
                barrier
            }
            Some(Mistake::LosesNotes) => {
                hints.retain(|hint| hint.scope != Scope::Shallow);
                barrier
            }
            Some(Mistake::DelaysNotes) => {
                let is_note = |hint: &mut Hint| hint.scope == Scope::Shallow;
                self.delayed.extend(hints.extract_if(.., is_note));
                barrier
            }
            Some(
                Mistake::HidesStatErrors
                | Mistake::ClaimsEvents
                | Mistake::NeverSettles
                | Mistake::LosesOwnHints
                | Mistake::HidesNewRoot
                | Mistake::DowngradesModified
                | Mistake::ReadsJournalOnce
                | Mistake::ForgetsJournalGap
                | Mistake::GivesUpJournalQuietly
                | Mistake::LosesTrackNeedlessly,
            )
            | None => barrier,
        }
    }

    fn stat(&mut self, root: &mut P::Root, path: &RelPath) -> Result<Looked, Errno> {
        let looked = self.platform.stat(root, path).map_err(|error| {
            let hides = self.mistake == Some(Mistake::HidesStatErrors);
            if hides { ENOENT } else { error }
        })?;
        let mount = self.mount(looked.mount);
        Ok(Looked { coverage: self.coverage(looked.coverage), mount, ..looked })
    }

    fn can_miss_new_root(&self) -> bool {
        self.platform.can_miss_new_root()
    }

    fn list(
        &mut self,
        root: &mut P::Root,
        path: &RelPath,
        full_crawls: FullCrawls,
    ) -> Result<Listed, ListError> {
        let listed = self.platform.list(root, path, full_crawls)?;
        let mount = self.mount(listed.mount);
        Ok(Listed { coverage: self.coverage(listed.coverage), mount, ..listed })
    }

    fn has_changed_dirs(&self) -> bool {
        !self.has_read_journal && self.platform.has_changed_dirs()
    }

    fn has_unlisted_names(&self) -> bool {
        self.platform.has_unlisted_names()
    }

    fn next_changed_dirs(&mut self) -> Option<ChangedDirs> {
        if self.has_read_journal {
            return None;
        }
        match self.platform.next_changed_dirs()? {
            ChangedDirs::All if self.hides_loss() => self.next_changed_dirs(),
            ChangedDirs::Ids(_) if self.makes(Mistake::LosesTrackNeedlessly) => {
                Some(ChangedDirs::All)
            }
            ChangedDirs::Ids(dirs) => {
                self.has_read_journal = self.makes(Mistake::ReadsJournalOnce);
                Some(ChangedDirs::Ids(dirs))
            }
            ChangedDirs::All => Some(ChangedDirs::All),
        }
    }

    fn take_own_hints(&mut self, hints: &mut Vec<Hint>) {
        self.platform.take_own_hints(hints);
        if let Some(Mistake::LosesOwnHints) = self.mistake {
            hints.clear();
        }
    }

    fn forget(&mut self, path: &RelPath) {
        self.platform.forget(path);
    }

    fn stop_watching(&mut self, path: &RelPath) {
        self.platform.stop_watching(path);
    }

    fn watcher_stats(&self) -> WatcherStats {
        self.platform.watcher_stats()
    }
}

impl<P: SimPlatform> SimPlatform for Mistaken<P> {
    fn reports_names(&self, path: &RelPath) -> bool {
        self.platform.reports_names(path)
    }

    fn association_id(&self, path: &RelPath) -> Option<AssociationId> {
        self.platform.association_id(path)
    }

    fn is_settled(&self, path: &RelPath) -> bool {
        self.platform.is_settled(path)
    }

    fn path_of(&self, id: AssociationId) -> Option<&RelPath> {
        self.platform.path_of(id)
    }
}

// --- Mistakes in single cases ---

#[test]
fn a_lost_write_to_a_reused_inode_is_noticed() {
    let mut checker =
        write_to_a_reused_inode(|world| Mistaken::new(inotify(world), None));
    checker.engine.platform_mut().platform.mistake = Some(Mistake::LosesHint);
    let outcome = checker.round(Vec::new(), SyncMode::Events);
    let message = outcome.expect_err("the mistake is noticed");
    assert!(message.starts_with("P3: "), "{message}");
}

#[test]
fn a_clock_that_works_across_a_gap_is_noticed() {
    let keep_history = |checker: &mut Checker<_>| {
        checker.engine.set_mistake(Some(EngineMistake::KeepsHistory));
    };
    read_tree_for_the_first_time(keep_history).expect_err("the mistake is noticed");
    drop_hints(keep_history).expect_err("the mistake is noticed");
}

#[test]
fn a_lost_hint_is_noticed_despite_a_later_change_or_loss() {
    for (before, during) in changes_with_later_ones() {
        let outcome = owed_after_lost_hint(inotify, &before, &during);
        let message = outcome.expect_err("the mistake is noticed");
        assert!(message.starts_with("P3: "), "{message}");
    }
}

#[test]
fn a_lost_hint_is_noticed_despite_a_late_event() {
    let writes = [Op::Write("root/a".into()), Op::Write("root/b".into())];
    let outcome = owed_after_lost_hint(fsevents, &writes, &[]);
    let message = outcome.expect_err("the mistake is noticed");
    assert!(message.contains("\"a\""), "{message}");
}

fn owed_after_lost_hint<P, F>(
    platform: F,
    before: &[Op],
    during: &[Op],
) -> Result<(), String>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
{
    let platform = |world| Mistaken::new(platform(world), None);
    owed_after(platform, before, during, |checker| {
        checker.engine.platform_mut().platform.mistake = Some(Mistake::LosesHint);
    })
}

#[test]
fn an_unlisted_directory_that_counts_as_covered_is_noticed() {
    let outcome = throw_event_of_directory_away(|checker| {
        checker.engine.set_mistake(Some(EngineMistake::CoversUnlistedDirs));
    });
    let message = outcome.expect_err("the mistake is noticed");
    assert!(message.contains("ThrownAway"), "{message}");
}

fn fail_each_call(mistake: Option<EngineMistake>) -> Vec<String> {
    let file = SimPath::from("root/d/f");
    let mut found = Vec::new();
    for call in 1.. {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let setup = [Op::Mkdir("root/d".into()), Op::Create(file.clone())];
        apply_and_settle(&world, &setup);
        let mut checker = Checker::new(&world, inotify);
        checker.expect_round(Vec::new(), SyncMode::Check);
        checker.engine.set_mistake(mistake);
        apply_and_settle(&world, &[Op::Write(file.clone())]);
        world.borrow_mut().fail_call(call, EIO);
        found.extend(checker.faulted_round(Vec::new(), SyncMode::Normal).err());
        if world.borrow().has_faults() {
            return found;
        }
    }
    unreachable!("a sync ends")
}

#[test]
fn a_sync_that_fails_for_one_file_is_noticed() {
    assert_eq!(fail_each_call(None), [""; 0]);
    let found = fail_each_call(Some(EngineMistake::FailsForAnyPath));
    let expected = "sync failed although the root is there";
    assert!(!found.is_empty(), "the mistake is noticed");
    assert!(found.iter().all(|message| message.starts_with(expected)), "{found:?}");
}

#[test]
fn an_error_at_the_wrong_path_is_noticed() {
    let found = fail_each_call(Some(EngineMistake::BlamesDirectory));
    assert!(!found.is_empty(), "the mistake is noticed");
    assert!(found.iter().all(|message| message.starts_with("P5: ")), "{found:?}");
}

#[test]
fn a_loss_that_a_failed_sync_forgets_is_noticed() {
    for outcome in [
        fail_sync_after_loss(inotify, forget_failed_sync),
        fail_sync_after_loss(ports, forget_failed_sync),
        fail_sync_after_loss(fsevents, forget_failed_sync),
    ] {
        let message = outcome.expect_err("the mistake is noticed");
        assert!(message.contains("events were lost"), "{message}");
    }
}

#[test]
fn hints_that_a_failed_sync_forgets_are_noticed() {
    for outcome in [
        fail_sync_with_hints(inotify, forget_failed_sync),
        fail_sync_with_hints(ports, forget_failed_sync),
        fail_sync_with_hints(fsevents, forget_failed_sync),
    ] {
        outcome.expect_err("the mistake is noticed");
    }
}

#[test]
fn a_name_that_is_found_too_late_is_noticed_despite_a_setback() {
    let run = |mistake| {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let written = SimPath::from("root/written");
        let setup = [Op::Mkdir("root/d".into()), Op::Create(written.clone())];
        apply_and_settle(&world, &setup);
        let fds = DirectoryFds::at_most(usize::MAX);
        let mut checker =
            Checker::new(&world, |world| Mistaken::new(macos(world, fds), None));
        checker.set_limits(Limits { paths_between_events: 1, ..Limits::default() });
        check_and_settle(&world, &mut checker, 2);
        // <llm-prose>
        // With `DelaysNotes`, the sync receives the held-back note only when it reads
        // events again after looking at `written`, and keeps it for the next sync.
        // </llm-prose>
        let changes = [Op::Write(written), Op::Create("root/d/a".into())];
        world.borrow_mut().apply_all(&changes);
        world.borrow_mut().fsevents.cookie_overtakes = 1;
        checker.engine.platform_mut().platform.mistake = mistake;
        let setback = Op::TurnBackClock(Duration::from_secs(5));
        checker.round(vec![Scheduled::new(6, setback)], SyncMode::Events)
    };
    run(None).expect("the note is in time");
    let message = run(Some(Mistake::DelaysNotes)).expect_err("the mistake is noticed");
    assert!(message.starts_with("P1: the name \"d"), "{message}");
}

// <llm-prose>
// The event port has no free slot for `root/a`, and the mount happens after the barrier,
// so the next sync stats only the paths gander tried to watch, not `root/a`.
// </llm-prose>
#[test]
fn a_mount_elsewhere_doesnt_excuse_a_file_that_isnt_watched() {
    let run = |mistake| {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        apply_and_settle(
            &world,
            &[Op::Create("root/a".into()), Op::Mkdir("out/disk".into())],
        );
        world.borrow_mut().ports.limit = SPARE_PLACES + 1;
        let mut checker = Checker::new(&world, |world| Mistaken::new(ports(world), None));
        check_and_settle(&world, &mut checker, 2);
        checker.engine.platform_mut().platform.mistake = mistake;
        let mount = Scheduled::new(5, Op::Mount("out/disk".into()));
        let outcome = checker.round(vec![mount], SyncMode::Check);
        assert!(checker.changes_left_after_sync == 0, "the mount comes during the sync");
        outcome
    };
    run(None).expect("the file counts as uncovered");
    let message = run(Some(Mistake::ClaimsEvents)).expect_err("the mistake is noticed");
    assert!(message.contains("\"a\" isn't watched"), "{message}");
}

fn forget_failed_sync<P: SimPlatform>(checker: &mut Checker<P>) {
    checker.engine.set_mistake(Some(EngineMistake::ForgetsFailedSync));
}

// <llm-prose>
// `Op::RollBack` fails here because the test never takes a snapshot to roll back to.
// </llm-prose>
#[test]
fn a_rollback_that_fails_excuses_no_client() {
    let mut caught = 0;
    for away_after in 0..40 {
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        let written = Op::Create("root/d/written".into());
        apply_and_settle(&world, &[Op::Mkdir("root/d".into()), written]);
        let mut checker = Checker::new(&world, inotify);
        checker.engine.set_mistake(Some(EngineMistake::ReportsOnlyTheTop));
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(&world, &[Op::Write("root/d/written".into())]);
        let during = away_and_back("root/d", away_after, 4);
        checker.expect_unchecked_round(during, SyncMode::Events);
        apply_and_settle(&world, &[Op::RollBack]);
        checker.expect_unchecked_round(Vec::new(), SyncMode::Check);
        match checker.check_clients() {
            Ok(()) => assert_eq!(checker.clients.excused, 0, "{}", world.borrow().log()),
            Err(_) => caught += 1,
        }
    }
    assert!(caught > 0, "a client has looked while `d` was away");
}

// --- Mistakes in single cases on Windows ---

#[test]
fn handles_that_are_closed_during_a_sync_are_noticed() {
    let mistake = Some(WindowsMistake::ClosesHandlesAtOnce);
    let mut checker = six_files(|world| mistaken_windows(world, mistake));
    checker.world().borrow_mut().fail_call(second_request(), EIO);
    let outcome = checker.round(Vec::new(), SyncMode::Check);
    checker.expect_noticed(outcome);
}

#[test]
fn handles_that_stay_on_a_deleted_root_are_noticed() {
    let mistake = Some(WindowsMistake::KeepsDeadHandles);
    let checker = make_deleted_root_again(|world| mistaken_windows(world, mistake));
    let world = checker.world().borrow();
    let is_free = world.fs.resolve(&SimPath::root()).is_ok();
    assert!(!is_free, "the mistake is noticed\n{}", world.log());
}

#[test]
fn a_new_root_that_the_engine_isnt_told_about_is_noticed() {
    let mistake = Some(Mistake::HidesNewRoot);
    let mut checker = move_root_away_and_back(
        |world| Mistaken::new(windows(world), mistake),
        Some(first_look_at_new_root()),
    );
    let outcome = checker.round(Vec::new(), SyncMode::Events);
    checker.expect_noticed(outcome);
}

#[test]
fn a_modified_event_that_only_leads_to_a_look_is_noticed() {
    let mistake = Some(Mistake::DowngradesModified);
    let mut checker = write_keeping_times(|world| Mistaken::new(windows(world), mistake));
    let outcome = checker.round(Vec::new(), SyncMode::Events);
    checker.expect_noticed(outcome);
}

#[test]
fn a_volume_that_hides_its_missing_events_is_noticed() {
    let mistake = Some(Mistake::ClaimsEvents);
    let mut checker =
        delete_without_events(|world| Mistaken::new(windows(world), mistake));
    let outcome = checker.round(Vec::new(), SyncMode::Events);
    checker.expect_noticed(outcome);
}

#[test]
fn a_journal_that_is_only_read_once_is_noticed() {
    let mistake = Some(Mistake::ReadsJournalOnce);
    let mut checker = delete_with_journal(|world| Mistaken::new(windows(world), mistake));
    let outcome = checker.round(Vec::new(), SyncMode::Events);
    checker.expect_noticed(outcome);
}

#[test]
fn a_gap_in_the_journal_that_the_engine_isnt_told_about_is_noticed() {
    for gap in Gap::ALL {
        let mistake = Some(Mistake::ForgetsJournalGap);
        let mut checker =
            delete_before_gap(gap, |world| Mistaken::new(windows(world), mistake));
        let outcome = checker.round(Vec::new(), SyncMode::Events);
        checker.expect_noticed(outcome);
    }
}

#[test]
fn an_old_set_of_directory_ids_is_noticed() {
    let due = peek_after_new_dir(|engine| {
        engine.set_mistake(Some(EngineMistake::KeepsDirIds));
    });
    assert!(!due.for_new_dir, "the mistake shows");
}

#[test]
fn on_windows_mistakes_with_an_overtaken_change_are_noticed() {
    let mistakes = [
        (Broken::Gap, Bug::InEngine(EngineMistake::ListsAfterLoss)),
        (Broken::NoListedIds, Bug::InEngine(EngineMistake::NeedsListedIds)),
        (Broken::Nothing, Bug::OfWindows(WindowsMistake::NoJournalOnNtfs)),
        (Broken::Nothing, Bug::OfWindows(WindowsMistake::DropsParentsHighHalf)),
        (Broken::Nothing, Bug::OfWindows(WindowsMistake::DropsFilesHighHalf)),
        (Broken::Nothing, Bug::InEngine(EngineMistake::RecordsOnlyList)),
        (Broken::Nothing, Bug::InEngine(EngineMistake::ListsManyFiles)),
        (Broken::Nothing, Bug::InEngine(EngineMistake::RecordsSkipDirs)),
    ];
    for (broken, bug) in mistakes {
        let (in_windows, in_engine) = match bug {
            Bug::OfWindows(mistake) => (Some(mistake), None),
            Bug::InEngine(mistake) => (None, Some(mistake)),
            Bug::InPlatform(_) => unreachable!("no mistake above is in the platform"),
        };
        for case in OvertakenCase::all(broken) {
            for change in overtaken_changes() {
                let platform = |world| mistaken_windows(world, in_windows);
                let mut checker = overtake(case, &change, platform, |checker| {
                    checker.engine.set_mistake(in_engine);
                });
                checker.case += &format!(", {bug:?}");
                let outcome = checker.round(Vec::new(), SyncMode::Events);
                if case.needs_journal(&change)
                    && hides_change(bug, case.file_ids, change.needs)
                {
                    checker.expect_noticed(outcome);
                } else {
                    checker.expect(outcome);
                }
            }
        }
    }
}

fn hides_change(bug: Bug, file_ids: FileIds, needs: Needs) -> bool {
    let is_refs = file_ids == FileIds::Refs;
    let needs_a_look = match needs {
        Needs::Listing => false,
        Needs::File | Needs::Dir | Needs::OneOfMany => true,
    };
    // <llm-prose>
    // For `Needs::OneOfMany`, no file ID is needed or compared.
    // </llm-prose>
    let needs_an_id = match needs {
        Needs::File | Needs::Dir => true,
        Needs::Listing | Needs::OneOfMany => false,
    };
    match bug {
        // <llm-prose>
        // Gander still reads the journal on a volume that doesn't report every deletion.
        // </llm-prose>
        Bug::OfWindows(WindowsMistake::NoJournalOnNtfs) => !is_refs,
        Bug::OfWindows(WindowsMistake::DropsParentsHighHalf) => is_refs,
        Bug::OfWindows(WindowsMistake::DropsFilesHighHalf) => is_refs && needs_an_id,
        Bug::InEngine(EngineMistake::ListsManyFiles) => needs == Needs::OneOfMany,
        Bug::InEngine(EngineMistake::RecordsSkipDirs) => needs == Needs::Dir,
        // <llm-prose>
        // `ListsAfterLoss` still lists every directory after a loss, which reads each
        // directory's own attributes.
        // </llm-prose>
        Bug::InEngine(EngineMistake::ListsAfterLoss) => {
            needs_a_look && needs != Needs::Dir
        }
        Bug::InEngine(EngineMistake::NeedsListedIds | EngineMistake::RecordsOnlyList) => {
            needs_an_id
        }
        Bug::InPlatform(_) | Bug::InEngine(_) | Bug::OfWindows(_) => {
            panic!("{bug:?} has no expectation in this test")
        }
    }
}

#[test]
fn on_windows_a_listing_whose_ids_are_ignored_is_noticed() {
    for case in Replacement::all() {
        let (checker, outcome) = case.run(|checker| {
            checker.engine.set_mistake(Some(EngineMistake::IgnoresListedIds));
        });
        checker.expect_noticed(outcome);

        let (checker, outcome) = case.run(|checker| {
            checker.engine.set_mistake(Some(EngineMistake::ComparesHalfIds));
        });
        // <llm-prose>
        // Only ReFS directories share the same low half in their file IDs.
        // </llm-prose>
        if case.file_ids == FileIds::Refs && case.replaces_dir {
            checker.expect_noticed(outcome);
        } else {
            checker.expect(outcome);
        }
    }
}

#[test]
fn a_journal_that_counts_as_back_too_early_is_noticed() {
    let failure = stop_journal(|world| {
        mistaken_windows(world, Some(WindowsMistake::TrustsJournalState))
    });
    assert!(failure.looks_in_try > 0, "with the mistake, the try looks at every file");
}

#[test]
fn a_journal_that_is_given_up_quietly_is_noticed() {
    let failure = stop_journal(|world| {
        Mistaken::new(windows(world), Some(Mistake::GivesUpJournalQuietly))
    });
    assert!(
        failure.found_at_failure.is_err(),
        "with the mistake, the failure looks at nothing\n{}",
        failure.log
    );
}
