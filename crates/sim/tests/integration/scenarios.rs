// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{A_DAY, ENOMEM, Fault, LONG_ENOUGH_TO_SETTLE, NANOSECOND, cases, rel},
    macos::{Neighbor, is_awake},
    platforms::{inotify::inotify, macos::macos, ports::ports, windows::windows},
    ports::SPARE_PLACES,
};
use hegel::{TestCase, generators as gs};
use std::{slice, time::Duration};
use watchgoose_core::{
    directory_fds::DirectoryFds,
    engine::{EngineMistake, Limits, SyncMode},
    errno::Errno,
    path::RelPath,
    platform::FileSystem,
    stat::{FileKind, Ino, Permissions},
    store::Visibility,
};
use watchgoose_sim::{
    check::{Checker, coverage::looks_at},
    client::Plan,
    dirs::{ListedMetadata, ListingRule},
    fs::{
        CaseRule, Descriptor, EACCES, EIO, EMFILE, ENOENT, FileIds, InodeReuse, Op,
        PartsPerMillion, PortFailure, SimFs,
    },
    fsevents::{MergeRule, MissingEvents, Spelling, swap_case},
    kqueue::QueueId,
    path::SimPath,
    platform::SimPlatform,
    windows::{JournalLimits, Overtaking, SimJournal},
    world::{Scheduled, SharedWorld, System, World},
};

// --- The random tests ---

#[hegel::test(test_cases = cases(20_000))]
fn inotify_keeps_its_promises(tc: TestCase) {
    let scenario = tc.draw(scenarios(LINUX));
    expect_pass(&scenario, |scenario| check(scenario, None, inotify));
}

#[hegel::test(test_cases = cases(20_000))]
fn event_ports_keep_their_promises(tc: TestCase) {
    let scenario = tc.draw(scenarios(ILLUMOS));
    expect_pass(&scenario, |scenario| check(scenario, None, ports));
}

#[hegel::test(test_cases = cases(20_000))]
fn windows_keeps_its_promises(tc: TestCase) {
    let scenario = tc.draw(windows_scenarios());
    expect_pass(&scenario, |scenario| check(scenario, None, windows));
}

// <llm-prose>
// `Mkdir("root")` fails here because gander still holds the deleted root open. So `root/b`
// is a directory when it is renamed, and without that failure it would be a file.
// </llm-prose>
#[test]
fn windows_keeps_its_promises_if_a_file_turns_out_to_be_a_directory() {
    let round = |before: Vec<Op>, during: Vec<Scheduled>| Round {
        rename: None,
        starts_quiet: false,
        before,
        during,
        faults: Vec::new(),
        mode: SyncMode::Normal,
        cookie_is_lost: false,
        cookie_overtakes: 0,
        plan: Plan::Finish,
    };
    let remade = round(
        vec![
            Op::Remove("root".into()),
            Op::Mkdir("out/b".into()),
            Op::Mkdir("root".into()),
            Op::Create("root/b".into()),
        ],
        vec![
            Scheduled::new(1, Op::Rename("out/b".into(), "root".into())),
            Scheduled::new(0, Op::Mkdir("root/b".into())),
        ],
    );
    let renamed = round(vec![Op::Rename("root/b".into(), "root/B".into())], Vec::new());
    for file_system in [FileSystem::Ntfs, FileSystem::Refs] {
        let scenario = Scenario {
            case: CaseRule::Insensitive,
            setup: Vec::new(),
            rounds: vec![round(Vec::new(), Vec::new()), remade.clone(), renamed.clone()],
            granularity: NANOSECOND,
            queue_limit: usize::MAX,
            watch_limit: usize::MAX,
            has_proc: true,
            has_counter: true,
            clock_drift: PartsPerMillion(0),
            has_mount_table: true,
            failing_watches: 0,
            directory_fds: 0,
            descriptor_limit: usize::MAX,
            lists_names_only: false,
            has_neighbor: false,
            hidden: None,
            merge: MergeRule::Never,
            listing: ListingRule::Live,
            listed_metadata: ListedMetadata::None,
            deleted_dirs_are_open: false,
            missing_events: MissingEvents::Nothing,
            limits: Limits { paths_between_events: 1, ..Limits::default() },
            has_remote_dirs: false,
            deletes_stay_pending: true,
            file_system,
            journal: None,
            overtaking: Overtaking::Never,
            closes_move_times: false,
            short_names: false,
            reuse_mount_ids: false,
            engine_mistake: None,
            logging: false,
        };
        expect_pass(&scenario, |scenario| check(scenario, None, windows));
    }
}

#[hegel::test(test_cases = cases(20_000))]
fn fsevents_keeps_its_promises(tc: TestCase) {
    let scenario = tc.draw(scenarios(MACOS));
    expect_pass(&scenario, |scenario| check_macos(scenario, Spelling::AsListed));
}

#[hegel::test(test_cases = cases(20_000))]
fn fsevents_keeps_its_promises_when_case_is_ignored(tc: TestCase) {
    let scenario = tc.draw(scenarios(MACOS_IGNORING_CASE));
    let spelling =
        if tc.draw(gs::booleans()) { Spelling::Swapped } else { Spelling::AsListed };
    expect_pass(&scenario, |scenario| check_macos(scenario, spelling));
}

// <llm-prose>
// Formatting the log accounts for most of a run's cost, so we enable it only on a rerun.
// </llm-prose>
fn expect_pass<F>(scenario: &Scenario, run: F)
where
    F: Fn(&Scenario) -> Result<Activity, String>,
{
    if run(scenario).is_err() {
        let scenario = Scenario { logging: true, ..scenario.clone() };
        let message = run(&scenario).expect_err("the same run gives the same result");
        panic!("{message}");
    }
}

fn check_macos(scenario: &Scenario, spelling: Spelling) -> Result<Activity, String> {
    let fds = DirectoryFds::at_most(scenario.directory_fds);
    let mut shared_world = None;
    let neighbor_fds = scenario.has_neighbor.then(|| fds.clone());
    let outcome = check(scenario, neighbor_fds, |world| {
        world.borrow_mut().fsevents.spelling = spelling;
        shared_world = Some(world.clone());
        macos(world, fds.clone())
    });
    let world = shared_world.expect("the platform was made");
    let world = world.borrow();
    let most = world.most_registrations;
    assert!(most <= scenario.directory_fds, "{most} directories were open at once");
    assert_eq!(fds.used(), 0, "every descriptor was given back");
    outcome
}

pub fn check<P: SimPlatform, F: FnOnce(SharedWorld) -> P>(
    scenario: &Scenario,
    neighbor_fds: Option<DirectoryFds>,
    platform: F,
) -> Result<Activity, String> {
    let world = World::new(scenario.case, scenario.granularity);
    scenario.set_up(&mut world.borrow_mut());
    let mut checker = Checker::new(&world, platform);
    if let Some((path, visibility)) = &scenario.hidden {
        checker.hide(path.clone(), *visibility);
    }
    checker.set_limits(scenario.limits);
    checker.engine.set_mistake(scenario.engine_mistake);
    let neighbor = neighbor_fds.map(|fds| Neighbor::new(world.clone(), fds));
    let activity = Activity::default();
    let mut run = Run { scenario, world: world.clone(), checker, neighbor, activity };
    match run.run() {
        Ok(()) => Ok(run.activity()),
        Err(message) => Err(format!("{message}\n{}", world.borrow().log())),
    }
}

struct Run<'a, P> {
    scenario: &'a Scenario,
    world: SharedWorld,
    checker: Checker<P>,
    neighbor: Option<Neighbor>,
    activity: Activity,
}

impl<P: SimPlatform> Run<'_, P> {
    fn run(&mut self) -> Result<(), String> {
        for round in &self.scenario.rounds {
            self.run_round(round)?;
        }
        self.stop_delays();
        self.check_the_end()?;
        if self.scenario.settles() && self.world.borrow().system == System::Illumos {
            settle(&mut self.checker)?;
        }
        self.check_neighbor()
    }

    fn run_round(&mut self, round: &Round) -> Result<(), String> {
        self.checker.clients.plan = round.plan;
        if let Some(rename) = &round.rename {
            self.world.borrow_mut().apply(rename);
        }
        if round.starts_quiet {
            self.world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
            if self.can_be_crowded_out() {
                self.checker.crowded_round(Vec::new(), SyncMode::Check)?;
            } else {
                self.checker.round(Vec::new(), SyncMode::Check)?;
            }
        }
        self.world.borrow_mut().apply_all(&round.before);
        if let Some(neighbor) = &mut self.neighbor {
            neighbor.sync();
        }
        for fault in &round.faults {
            self.world.borrow_mut().fail_call(fault.call, fault.error);
        }
        self.world.borrow_mut().fsevents.time_out = round.cookie_is_lost;
        self.world.borrow_mut().fsevents.cookie_overtakes = round.cookie_overtakes;
        let during = round.during.clone();
        if round.mode == SyncMode::EventsOnly {
            self.checker.unchecked_round(during, round.mode)?;
        } else if self.can_be_crowded_out() {
            self.checker.crowded_round(during, round.mode)?;
        } else {
            self.checker.faulted_round(during, round.mode)?;
        }
        self.world.borrow_mut().clear_faults();
        self.activity.scheduled += round.during.len();
        self.activity.too_late += self.checker.changes_left_after_sync;
        Ok(())
    }

    // <llm-prose>
    /// The neighbor can exhaust the process's file descriptors and release some only when
    /// it syncs.
    // </llm-prose>
    fn can_be_crowded_out(&self) -> bool {
        self.neighbor.is_some() && self.scenario.descriptor_limit != usize::MAX
    }

    fn stop_delays(&mut self) {
        let mut world = self.world.borrow_mut();
        world.fsevents.time_out = false;
        world.fsevents.cookie_overtakes = 0;
    }

    // <llm-prose>
    /// When events are permanently lost (`missing_events`), the earlier rounds need to
    /// get only the names right, and the crawl fixes the rest.
    // </llm-prose>
    fn check_the_end(&mut self) -> Result<(), String> {
        let Self { scenario, checker, neighbor, .. } = self;
        checker.resume_clients();
        if let Some(neighbor) = neighbor {
            neighbor.crowded_round_that_works(checker, SyncMode::Check)?;
        }
        // <llm-prose>
        // Unless a system defect left a path uncovered, a normal query brings clients up
        // to date without a background check.
        // </llm-prose>
        let mut uncovered = checker.engine.uncovered().counts().keys();
        let last = if uncovered.all(|reason| looks_at(SyncMode::Normal, *reason)) {
            SyncMode::Normal
        } else {
            SyncMode::Check
        };
        checker.round(Vec::new(), last)?;
        match (scenario.missing_events, neighbor) {
            (MissingEvents::Nothing, _) => {
                checker.check_clients()?;
                // <llm-prose>
                // Doubts don't reach subscriptions until a check announces them.
                // </llm-prose>
                if checker.store.has_doubts() {
                    checker.round(Vec::new(), SyncMode::Check)?;
                    checker.check_clients()?;
                }
                self.activity.excused += checker.clients.excused;
                Ok(())
            }
            (MissingEvents::EveryOther | MissingEvents::Everything, None) => {
                checker.round(Vec::new(), SyncMode::Crawl)
            }
            (MissingEvents::EveryOther | MissingEvents::Everything, Some(neighbor)) => {
                neighbor.crowded_round_that_works(checker, SyncMode::Crawl)
            }
        }
    }

    // <llm-prose>
    /// The checker's watch may hold every descriptor. In the library, a kqueue wakeup
    /// starts a background sync that can release some, so we mimic that between the
    /// neighbor's attempts.
    // </llm-prose>
    fn check_neighbor(&mut self) -> Result<(), String> {
        let Some(neighbor) = &mut self.neighbor else { return Ok(()) };
        for _ in 0..8 {
            if neighbor.sync() {
                break;
            }
            if is_awake(&self.world, QueueId(0)) {
                self.checker.crowded_round(Vec::new(), SyncMode::EventsOnly)?;
            }
        }
        neighbor.check_names()
    }

    fn activity(&self) -> Activity {
        let world = self.world.borrow();
        Activity {
            outdated_syncs: self.checker.outdated_syncs,
            excused_paths: self.checker.excused_paths.get(),
            missed_looks: world.missed_looks,
            changes: world.changes,
            failed: world.failed_changes,
            ..self.activity
        }
    }
}

fn settle<P: SimPlatform>(checker: &mut Checker<P>) -> Result<(), String> {
    let world = checker.world().clone();
    world.borrow_mut().ports.stop_failing();
    // <llm-prose>
    // 1. After a day, no directory timestamp is in the future, though system clock drift
    //    over a day can look like a setback and make every association settle again.
    // 2. The second check can find that the kernel never created an association, so
    //    gander creates one that also has to settle.
    // 3. By the third check, nothing is left to settle.
    // </llm-prose>
    for time in [A_DAY, LONG_ENOUGH_TO_SETTLE, LONG_ENOUGH_TO_SETTLE] {
        world.borrow_mut().apply(&Op::AdvanceClock(time));
        checker.round(Vec::new(), SyncMode::Check)?;
    }
    checker.check_settled()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Activity {
    pub changes: usize,
    pub failed: usize,
    pub scheduled: usize,
    pub too_late: usize,
    pub outdated_syncs: usize,
    pub missed_looks: usize,
    pub excused: usize,
    pub excused_paths: usize,
}

// --- What a scenario is ---

#[derive(Clone, Debug)]
pub struct Scenario {
    pub case: CaseRule,
    pub setup: Vec<Op>,
    pub rounds: Vec<Round>,
    pub granularity: Duration,
    pub queue_limit: usize,
    pub watch_limit: usize,
    // <llm-prose>
    /// Gander never relies on events without `/proc`, because it can't verify which file
    /// `port_associate` is watching.
    // </llm-prose>
    pub has_proc: bool,
    // <llm-prose>
    /// Gander crawls on every query without illumos's failed memory allocation counter,
    /// because some lost events go undetected.
    // </llm-prose>
    pub has_counter: bool,
    pub clock_drift: PartsPerMillion,
    pub has_mount_table: bool,
    // <llm-prose>
    /// This many initial watch attempts fail: Linux returns an error, and illumos fails
    /// silently.
    // </llm-prose>
    pub failing_watches: usize,
    // <llm-prose>
    /// Zero leaves gander without a kqueue on macOS.
    // </llm-prose>
    pub directory_fds: usize,
    // <llm-prose>
    /// This can be below `directory_fds`. The simulator enforces it only on macOS.
    // </llm-prose>
    pub descriptor_limit: usize,
    pub lists_names_only: bool,
    pub has_neighbor: bool,
    pub hidden: Option<(RelPath, Visibility)>,
    pub merge: MergeRule,
    pub listing: ListingRule,
    pub listed_metadata: ListedMetadata,
    pub deleted_dirs_are_open: bool,
    pub missing_events: MissingEvents,
    pub limits: Limits,
    pub has_remote_dirs: bool,
    pub deletes_stay_pending: bool,
    pub file_system: FileSystem,
    pub journal: Option<JournalLimits>,
    pub overtaking: Overtaking,
    pub closes_move_times: bool,
    pub short_names: bool,
    pub reuse_mount_ids: bool,
    pub engine_mistake: Option<EngineMistake>,
    pub logging: bool,
}

impl Scenario {
    fn set_up(&self, world: &mut World) {
        world.logging = self.logging;
        world.inotify.queue_limit = self.queue_limit;
        world.inotify.watch_limit = self.watch_limit;
        world.inotify.failing_watches = self.failing_watches;
        world.ports.limit = self.watch_limit.saturating_add(SPARE_PLACES);
        world.ports.has_proc = self.has_proc;
        world.ports.has_counter = self.has_counter;
        world.fs.clock_drift = self.clock_drift;
        world.ports.has_mount_table = self.has_mount_table;
        world.ports.failing_silently = self.failing_watches;
        world.fsevents.queue_limit = self.queue_limit;
        world.windows.buffer_limit = self.queue_limit;
        world.descriptor_limit = self.descriptor_limit;
        world.lists_names_only = self.lists_names_only;
        world.fsevents.merge = self.merge;
        world.fsevents.missing = self.missing_events;
        world.listing = self.listing;
        world.listed_metadata = self.listed_metadata;
        world.inotify.deleted_dirs_are_open = self.deleted_dirs_are_open;
        world.fs.has_remote_dirs = self.has_remote_dirs;
        world.windows.deletes_stay_pending = self.deletes_stay_pending;
        // <llm-prose>
        // `Changes::is_unreported_rename` can miss a case-only directory rename, because
        // its file system can have a file where the simulated one has a directory. For
        // example, only the simulated one knows that gander's handle keeps a deleted
        // root's path taken.
        // </llm-prose>
        world.windows.refuses_case_renames_of_dirs = true;
        world.windows.file_system = self.file_system;
        world.fs.file_ids = match self.file_system {
            FileSystem::Refs => FileIds::Refs,
            FileSystem::Ntfs | FileSystem::Other | FileSystem::Unknown(_) => {
                FileIds::Ntfs
            }
        };
        world.windows.journal = self.journal.map(SimJournal::new);
        world.windows.overtaking = self.overtaking;
        // <llm-prose>
        // A change finishing after its directory is renamed is _overtaken_, which is
        // mostly a known limit without the volume's change journal. Without the journal
        // or with faults, only renames over existing names are overtaken, which file IDs
        // in a listing detect.
        // </llm-prose>
        let has_faults = self.rounds.iter().any(|round| !round.faults.is_empty());
        world.windows.overtakes_only_replacements =
            world.windows.journal.is_none() || has_faults;
        world.windows.closes_move_times =
            self.closes_move_times && self.file_system == FileSystem::Refs;
        world.windows.short_names =
            self.short_names && self.file_system == FileSystem::Ntfs;
        if self.reuse_mount_ids {
            world.fs.reuse_mount_ids();
        }
        // <llm-prose>
        // Because a kernel can't reuse an open directory's inode number, we disable inode
        // reuse altogether. (`ports` overrides this on illumos.)
        // </llm-prose>
        if self.deleted_dirs_are_open {
            world.fs.inode_reuse = InodeReuse::Never;
        }
        world.apply_all(&self.setup);
    }

    fn settles(&self) -> bool {
        self.watch_limit == usize::MAX
            && self.has_proc
            && self.has_counter
            && self.has_mount_table
    }
}

#[derive(Clone, Debug)]
pub struct Round {
    // <llm-prose>
    /// This renames a directory before `starts_quiet` syncs, and `before` then changes
    /// something inside it.
    // </llm-prose>
    rename: Option<Op>,
    // <llm-prose>
    /// When true, the round advances the system clock by 40 seconds and runs a check
    /// first.
    ///
    /// Otherwise, recent changes make gander report most files regardless, so metadata
    /// comparison is rarely tested. On illumos, this also lets associations settle.
    // </llm-prose>
    starts_quiet: bool,
    before: Vec<Op>,
    during: Vec<Scheduled>,
    faults: Vec<Fault>,
    mode: SyncMode,
    cookie_is_lost: bool,
    // <llm-prose>
    /// This many events queued before the cookie's event arrive after it.
    // </llm-prose>
    cookie_overtakes: usize,
    plan: Plan,
}

#[derive(Clone, Copy, Debug)]
pub struct Abilities {
    case: CaseRule,
    can_exchange: bool,
    can_mount: bool,
    can_run_out_of_memory: bool,
    // <llm-prose>
    // We measured on illumos that `zfs rollback` changes files with no event, and we
    // haven't tested Linux.
    // </llm-prose>
    can_roll_back: bool,
    can_miss_events: bool,
    // <llm-prose>
    // On Windows, an ordinary user can traverse every directory, so an ACL can block only
    // listing.
    // </llm-prose>
    can_deny_search: bool,
    reports_case_of_dirs: bool,
}

pub const LINUX: Abilities = Abilities {
    case: CaseRule::Sensitive,
    can_exchange: true,
    can_mount: true,
    can_run_out_of_memory: false,
    can_roll_back: false,
    can_miss_events: false,
    can_deny_search: true,
    reports_case_of_dirs: true,
};

pub const ILLUMOS: Abilities = Abilities {
    can_exchange: false,
    can_run_out_of_memory: true,
    can_roll_back: true,
    ..LINUX
};

pub const MACOS: Abilities =
    Abilities { can_mount: false, can_miss_events: true, ..LINUX };
const MACOS_IGNORING_CASE: Abilities = Abilities { case: CaseRule::Insensitive, ..MACOS };

// <llm-prose>
// Windows has no call to swap two names, and gander treats mounted volumes there as
// leaves.
// </llm-prose>
const WINDOWS: Abilities = Abilities {
    case: CaseRule::Insensitive,
    can_exchange: false,
    can_mount: false,
    can_deny_search: false,
    reports_case_of_dirs: false,
    ..LINUX
};

// --- Drawing a scenario ---

// <llm-prose>
/// Gander accepts Windows roots only on local volumes.
// </llm-prose>
#[hegel::composite]
pub fn windows_scenarios(tc: &TestCase) -> Scenario {
    Scenario { has_remote_dirs: false, ..tc.draw(scenarios(WINDOWS)) }
}

#[hegel::composite]
pub fn scenarios(tc: &TestCase, abilities: Abilities) -> Scenario {
    let granularity = tc.draw(gs::sampled_from(vec![
        NANOSECOND,
        Duration::from_millis(1),
        Duration::from_secs(1),
    ]));
    let mut changes = Changes::new(tc, abilities);
    let mut setup = changes.several(12);
    let has_bursts = tc.draw(gs::integers::<u8>().max_value(3)) == 3;
    if has_bursts {
        // <llm-prose>
        // `Changes::change_in_renamed_dir` requires a file inside a subdirectory.
        // </llm-prose>
        let tree = [Op::Mkdir("root/z".into()), Op::Create("root/z/f".into())];
        changes.apply_all(&tree);
        setup.extend(tree);
    }
    let few = gs::integers::<usize>().min_value(1).max_value(5);
    let kept_hints = has_bursts.then(|| tc.draw(few));
    let lists_names_only = tc.draw(gs::integers::<u8>().max_value(4)) == 4;
    let rounds: Vec<Round> =
        (0..=changes.number(4)).map(|_| changes.round(kept_hints)).collect();
    Scenario {
        case: abilities.case,
        setup,
        rounds,
        granularity,
        queue_limit: tc.draw(limits(1)),
        watch_limit: tc.draw(limits(0)),
        has_proc: tc.draw(gs::integers::<u8>().max_value(5)) != 5,
        has_counter: tc.draw(gs::integers::<u8>().max_value(7)) != 7,
        clock_drift: changes.clock_drift,
        has_mount_table: tc.draw(gs::integers::<u8>().max_value(7)) != 7,
        failing_watches: tc.draw(gs::sampled_from(vec![0, 0, 0, 1, 2, 5])),
        directory_fds: tc.draw(gs::sampled_from(vec![
            0,
            1,
            2,
            3,
            usize::MAX,
            usize::MAX,
        ])),
        lists_names_only,
        // <llm-prose>
        // Syncing holds the root open, listing any directory (including the root) needs a
        // second descriptor, and `lists_names_only` needs a third.
        // </llm-prose>
        descriptor_limit: tc.draw(limits(if lists_names_only { 3 } else { 2 })),
        has_neighbor: tc.draw(gs::integers::<u8>().max_value(3)) == 3,
        hidden: tc
            .draw(gs::sampled_from(vec![None, None, None, Some("b"), Some("a/b")]))
            .map(|path| {
                let path = rel(path);
                let visibility = tc.draw(gs::sampled_from(vec![
                    Visibility::ContentsHidden,
                    Visibility::HiddenWithContents,
                    Visibility::Hidden,
                ]));
                (path, visibility)
            }),
        merge: if tc.draw(gs::booleans()) {
            MergeRule::IntoEarlier
        } else {
            MergeRule::Never
        },
        listing: if tc.draw(gs::booleans()) {
            ListingRule::FrozenAtOpen
        } else {
            ListingRule::Live
        },
        listed_metadata: if tc.draw(gs::booleans()) {
            ListedMetadata::Files
        } else {
            ListedMetadata::None
        },
        deleted_dirs_are_open: tc.draw(gs::booleans()),
        limits: Limits {
            tombstones: tc.draw(gs::sampled_from(vec![None, Some(1), Some(2), Some(4)])),
            paths_between_events: tc.draw(
                gs::integers::<usize>().min_value(1).max_value(if has_bursts {
                    2
                } else {
                    6
                }),
            ),
            pending_paths: Some(kept_hints.unwrap_or_else(|| tc.draw(limits(0)))),
            changed_ids: tc.draw(gs::sampled_from(vec![0, 1, 3, 65_536])),
        },
        missing_events: if abilities.can_miss_events {
            tc.draw(gs::sampled_from(vec![
                MissingEvents::Nothing,
                MissingEvents::Nothing,
                MissingEvents::EveryOther,
                MissingEvents::Everything,
            ]))
        } else {
            MissingEvents::Nothing
        },
        has_remote_dirs: tc.draw(gs::integers::<u8>().max_value(3)) == 3,
        deletes_stay_pending: tc.draw(gs::booleans()),
        file_system: tc.draw(gs::sampled_from(vec![FileSystem::Ntfs, FileSystem::Refs])),
        journal: tc.draw(gs::sampled_from(vec![
            None,
            Some(JournalLimits::default()),
            Some(JournalLimits { batch: 1, ..JournalLimits::default() }),
            Some(JournalLimits { capacity: 1, batch: 1, remade_after: None }),
            Some(JournalLimits {
                batch: 2,
                remade_after: Some(3),
                ..JournalLimits::default()
            }),
        ])),
        overtaking: tc.draw(gs::sampled_from(vec![
            Overtaking::Never,
            Overtaking::OldPath,
            Overtaking::NoEvent,
        ])),
        closes_move_times: tc.draw(gs::booleans()),
        short_names: tc.draw(gs::booleans()),
        reuse_mount_ids: tc.draw(gs::booleans()),
        engine_mistake: None,
        logging: false,
    }
}

#[hegel::composite]
fn limits(tc: &TestCase, smallest: usize) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(3)) {
        3 => tc.draw(gs::integers::<usize>().min_value(smallest).max_value(5)),
        _ => usize::MAX,
    }
}

struct Changes<'a> {
    tc: &'a TestCase,
    fs: SimFs,
    abilities: Abilities,
    goes_back: bool,
    clock_drift: PartsPerMillion,
}

impl<'a> Changes<'a> {
    fn new(tc: &'a TestCase, abilities: Abilities) -> Self {
        let mut fs = SimFs::new(abilities.case, NANOSECOND);
        for dir in ["root", "out"] {
            fs.apply(&Op::Mkdir(dir.into())).expect("the top directory is empty");
        }
        let goes_back = tc.draw(gs::booleans());
        // <llm-prose>
        // A fast system clock that moves back could catch up before the next sync and
        // hide the setback (a known limit), so we cap it at 25 ppm:
        //
        // - Over up to 12 days between syncs, it gains at most 26 seconds, while `draw`
        //   turns it back by at least 40 seconds.
        // - Over one day, it still gains more than `RACY_WINDOW_SECS` (2 seconds),
        //   exposing bugs in setback bounds.
        // </llm-prose>
        let most_drift = if goes_back { 25 } else { 500 };
        let drifts = vec![0, 0, -20, -500, most_drift];
        let clock_drift = PartsPerMillion(tc.draw(gs::sampled_from(drifts)));
        Self { tc, fs, abilities, goes_back, clock_drift }
    }

    fn number(&self, max: u8) -> u8 {
        self.tc.draw(gs::integers::<u8>().max_value(max))
    }

    fn one_of(&self, paths: Vec<SimPath>) -> SimPath {
        // <llm-prose>
        // Occasionally picking any path from `PATHS` lets some changes fail or hit an
        // unexpected file kind.
        // </llm-prose>
        if paths.is_empty() || self.number(5) == 5 {
            let any: &str = self.tc.draw(gs::sampled_from(PATHS));
            return any.into();
        }
        self.tc.draw(gs::sampled_from(paths))
    }

    fn existing_where<F: Fn(Ino) -> bool>(&self, is_wanted: F) -> SimPath {
        let is_top_level = |path: &SimPath| path.as_rel_path().components().count() == 1;
        let paths = self.fs.live_paths().into_iter();
        let wanted = paths.filter(|(path, ino)| !is_top_level(path) && is_wanted(*ino));
        self.one_of(wanted.map(|(path, _)| path).collect())
    }

    fn existing(&self) -> SimPath {
        self.existing_where(|_| true)
    }

    fn existing_file(&self) -> SimPath {
        self.existing_where(|ino| self.fs.stat_inode(ino).kind == FileKind::File)
    }

    fn missing(&self) -> SimPath {
        self.one_of(self.missing_paths())
    }

    fn missing_paths(&self) -> Vec<SimPath> {
        let is_missing = |path: &SimPath| {
            let (parent, _) = path.split_last().expect("no path is the top directory");
            let parent = self.fs.resolve(&parent);
            parent.is_ok_and(|dir| self.fs.entries(dir).is_ok())
                && self.fs.resolve(path).is_err()
        };
        let paths = PATHS.iter().map(|path| SimPath::from(*path));
        paths.filter(is_missing).collect()
    }

    fn draw(&mut self) -> Op {
        let op = match self.number(48) {
            0..=3 => Op::Create(self.missing()),
            4..=8 => Op::Mkdir(self.missing()),
            9 => Op::Symlink(self.missing()),
            10 | 11 => Op::Link(self.existing_file(), self.missing()),
            12..=15 => Op::Remove(self.existing()),
            16..=20 => Op::Rename(self.existing(), self.missing()),
            21..=23 => Op::Rename(self.existing(), self.existing()),
            24 | 25 if self.abilities.can_exchange => {
                Op::Exchange(self.existing(), self.existing())
            }
            26 | 27 if self.abilities.can_mount => match self.number(1) {
                0 => Op::Mount(self.existing()),
                _ => Op::Unmount(self.one_of(self.fs.mount_points())),
            },
            24..=31 => Op::Write(self.existing_file()),
            32 | 33 => {
                let modes: &[u32] = if self.abilities.can_deny_search {
                    &[0o755, 0o000, 0o400, 0o100, 0o500]
                } else {
                    &[0o755, 0o100, 0o500]
                };
                let mode = self.tc.draw(gs::sampled_from(modes));
                Op::Chmod(self.existing(), Permissions::new(mode))
            }
            34 | 35 => Op::Open(self.existing_file()),
            36 | 37 => Op::WriteOpen(self.descriptor()),
            38 | 39 => Op::Close(self.descriptor()),
            45 if self.abilities.can_run_out_of_memory => {
                let failures = &[PortFailure::Allocation, PortFailure::Comparison];
                let failure = self.tc.draw(gs::sampled_from(failures));
                Op::FailInPorts(failure, usize::from(self.number(2)) + 1)
            }
            46 if self.abilities.can_run_out_of_memory => Op::FailToUnmount,
            47 if self.abilities.can_roll_back => Op::TakeSnapshot,
            48 if self.abilities.can_roll_back => Op::RollBack,
            42 | 43 => Op::SetMtimeAhead(self.existing(), self.clock_step()),
            // <llm-prose>
            // Scenarios jump the system clock in only one direction because gander can't
            // detect jumping back and then ahead between syncs (a known limit). Fast
            // system clocks get larger setbacks because a small one could let them catch
            // up.
            // </llm-prose>
            44 if self.goes_back && self.clock_drift.0 > 0 => {
                let steps = vec![LONG_ENOUGH_TO_SETTLE, Duration::from_secs(100)];
                Op::TurnBackClock(self.tc.draw(gs::sampled_from(steps)))
            }
            44 if self.goes_back => Op::TurnBackClock(self.clock_step()),
            44 => Op::SetClockAhead(self.clock_step()),
            40 | 41 if self.abilities.case == CaseRule::Insensitive => {
                let path = self.existing();
                Op::Rename(path.clone(), in_other_case(&path))
            }
            _ => {
                let steps = [
                    NANOSECOND,
                    Duration::from_millis(1),
                    Duration::from_secs(10),
                    LONG_ENOUGH_TO_SETTLE,
                    A_DAY,
                ];
                Op::AdvanceClock(self.tc.draw(gs::sampled_from(steps.to_vec())))
            }
        };
        // <llm-prose>
        // Impossible operations, like removing a missing path, do nothing here or in the
        // test, so we ignore the error and keep `op`.
        // </llm-prose>
        let op = if self.is_unreported_rename(&op) {
            Op::AdvanceClock(NANOSECOND)
        } else {
            op
        };
        let _ = self.fs.apply(&op);
        op
    }

    // <llm-prose>
    // On ReFS, renaming a directory to another spelling can generate no event, which is a
    // known limit.
    // </llm-prose>
    fn is_unreported_rename(&self, op: &Op) -> bool {
        let Op::Rename(from, to) = op else { return false };
        let is_same_dir = self.fs.resolve(from).is_ok_and(|ino| {
            self.fs.resolve(to) == Ok(ino) && self.fs.entries(ino).is_ok()
        });
        !self.abilities.reports_case_of_dirs && is_same_dir
    }

    // <llm-prose>
    // These values sit on both sides of the 30 seconds an illumos association needs to
    // settle.
    // </llm-prose>
    fn clock_step(&self) -> Duration {
        self.tc.draw(gs::sampled_from(vec![
            Duration::from_millis(1_400),
            Duration::from_secs(5),
            Duration::from_secs(35),
            Duration::from_secs(100),
        ]))
    }

    fn descriptor(&self) -> Descriptor {
        let newest = self.fs.open_count().saturating_sub(1);
        Descriptor(self.tc.draw(gs::integers::<usize>().max_value(newest)))
    }

    fn several(&mut self, max: u8) -> Vec<Op> {
        (0..self.number(max)).map(|_| self.draw()).collect()
    }

    fn scheduled(&mut self, longest_delay: u32) -> Scheduled {
        let tc = self.tc;
        let number = |max| tc.draw(gs::integers::<u32>().max_value(max));
        Scheduled {
            after_calls: number(longest_delay),
            announced_early: number(5).checked_sub(3).map(|delay| delay + 1),
            entered_early: number(11).checked_sub(6).map(|delay| delay + 1),
            // <llm-prose>
            // Both delay a change's events and hold up later changes, so we rarely set
            // them.
            // </llm-prose>
            reported_late: number(12).checked_sub(11).map(|delay| delay + 1),
            removal_stalls: number(12).checked_sub(11).map(|delay| delay + 1),
            op: self.draw(),
        }
    }

    // <llm-prose>
    // Random ops rarely move a directory away and back in the right order while a client
    // looks at it. Advancing the system clock first keeps gander from reporting the file
    // anyway.
    // </llm-prose>
    fn away_for_a_moment(&mut self) -> Option<([Op; 2], Vec<Scheduled>)> {
        let file = self.existing_file();
        let (dir, _) = file.split_last()?;
        dir.relative_to_root().filter(|dir| !dir.is_root())?;
        let away = SimPath::from("out/away");
        let [leave, come_back] = if self.abilities.can_mount && self.number(3) == 3 {
            [Op::Mount(dir.clone()), Op::Unmount(dir)]
        } else {
            [Op::Rename(dir.clone(), away.clone()), Op::Rename(away, dir)]
        };
        let during = vec![
            Scheduled::new(self.number(40).into(), leave),
            Scheduled::new(self.number(8).into(), come_back),
        ];
        let write = [Op::Write(file), Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)];
        for op in write.iter().chain(during.iter().map(|change| &change.op)) {
            let _ = self.fs.apply(op);
        }
        Some((write, during))
    }

    fn remount(&mut self) -> Vec<Op> {
        let remount = match self.fs.mount_points().first() {
            Some(place) => vec![Op::Unmount(place.clone()), Op::Mount(place.clone())],
            None => {
                let file = self.existing_file();
                let dir = file.split_last().map(|(dir, _)| dir);
                let dir = dir.filter(|dir| {
                    let below = dir.relative_to_root();
                    below.is_some_and(|dir| !dir.is_root()) && self.number(1) == 1
                });
                vec![Op::Mount(dir.unwrap_or(file))]
            }
        };
        for op in &remount {
            let _ = self.fs.apply(op);
        }
        remount
    }

    fn owed_change(&mut self) -> OwedChange {
        let kind = self.number(6);
        let ops = match kind {
            0 => vec![Op::Write(self.existing_file())],
            1 => vec![Op::Remove(self.existing())],
            2 => {
                let path = self.missing();
                vec![Op::Create(path.clone()), Op::Remove(path)]
            }
            3 => {
                let dir = self.existing_where(|ino| self.fs.entries(ino).is_ok());
                let away = SimPath::from("out/away");
                vec![Op::Rename(dir.clone(), away.clone()), Op::Rename(away, dir)]
            }
            _ => match self.change_in_renamed_dir() {
                Some(change) => return change,
                None => vec![Op::Write(self.existing_file())],
            },
        };
        self.apply_all(&ops);
        OwedChange { rename: None, ops }
    }

    // <llm-prose>
    // On Windows, only the journal or file IDs in a listing may detect this change.
    // </llm-prose>
    fn change_in_renamed_dir(&mut self) -> Option<OwedChange> {
        let is_below_root =
            |path: &SimPath| path.relative_to_root().is_some_and(|path| !path.is_root());
        let live = self.fs.live_paths().into_iter();
        let files =
            live.filter(|(_, ino)| self.fs.stat_inode(*ino).kind == FileKind::File);
        let files: Vec<SimPath> = files.map(|(path, _)| path).collect();
        let in_dirs = files.iter().filter_map(SimPath::split_last);
        let in_dirs: Vec<_> = in_dirs.filter(|(dir, _)| is_below_root(dir)).collect();
        if in_dirs.is_empty() {
            return None;
        }
        let (dir, name) = self.tc.draw(gs::sampled_from(in_dirs));
        let mut new_dirs = self.missing_paths();
        new_dirs.retain(|path| is_below_root(path) && !path.is_at_or_below(&dir));
        if new_dirs.is_empty() {
            return None;
        }
        let new_dir = self.tc.draw(gs::sampled_from(new_dirs));
        let file = new_dir.join(&name);
        let elsewhere = files.into_iter().filter(|path| !path.is_at_or_below(&dir));
        let elsewhere: Vec<SimPath> = elsewhere.collect();
        let change = if elsewhere.is_empty() || self.number(1) == 0 {
            Op::Write(file)
        } else {
            Op::Rename(self.tc.draw(gs::sampled_from(elsewhere)), file)
        };
        let rename = Op::Rename(dir, new_dir);
        let ops = vec![change];
        self.apply_all(slice::from_ref(&rename));
        self.apply_all(&ops);
        Some(OwedChange { rename: Some(rename), ops })
    }

    fn apply_all(&mut self, ops: &[Op]) {
        for op in ops {
            let _ = self.fs.apply(op);
        }
    }

    // <llm-prose>
    // The burst creates roughly as many files as gander's hint limit, so gander sometimes
    // drops all hints mid-sync.
    // </llm-prose>
    fn burst(&mut self, kept_hints: usize) -> Vec<Scheduled> {
        let first = kept_hints.saturating_sub(1);
        let count = first + usize::from(self.number(3));
        let start = u32::from(self.number(20));
        let burst: Vec<Scheduled> = (0..count)
            .map(|number| {
                let path = format!("root/new{number}");
                let after_calls = if number == 0 { start } else { 0 };
                Scheduled::new(after_calls, Op::Create(path.into()))
            })
            .collect();
        for change in &burst {
            let _ = self.fs.apply(&change.op);
        }
        burst
    }

    fn round(&mut self, kept_hints: Option<usize>) -> Round {
        let tc = self.tc;
        let burst_over = kept_hints.filter(|_| self.number(3) > 0);
        let mut faults = Vec::new();
        // <llm-prose>
        // Faults leave Windows with an event for most changes in a renamed directory, so
        // we inject faults less often when `kept_hints` is set.
        // </llm-prose>
        if self.number(if kept_hints.is_some() { 15 } else { 4 }) == 4 {
            for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(2)) {
                let call = tc.draw(gs::integers::<u64>().min_value(1).max_value(39));
                let errors = &[EIO, ENOMEM, EMFILE, EACCES, ENAMETOOLONG, ENOENT];
                let error = tc.draw(gs::sampled_from(errors));
                faults.push(Fault { call, error });
            }
        }
        let (rename, mut before) = match burst_over.map(|_| self.owed_change()) {
            Some(OwedChange { rename, ops }) => (rename, ops),
            None => (None, Vec::new()),
        };
        if burst_over.is_some() && self.number(1) == 1 {
            // <llm-prose>
            // Gander looks at paths in order, so earlier work at `root/0` means it can
            // read the burst's events before reaching the owed change.
            // </llm-prose>
            let first = SimPath::from("root/0");
            let exists = self.fs.resolve(&first).is_ok();
            let op = if exists { Op::Write(first) } else { Op::Create(first) };
            self.apply_all(slice::from_ref(&op));
            before.push(op);
        }
        before.extend(self.several(if burst_over.is_some() { 1 } else { 5 }));
        if self.abilities.can_mount && self.number(7) == 7 {
            before.extend(self.remount());
        }
        let is_away = burst_over.is_none() && self.number(7) == 7;
        let away = if is_away { self.away_for_a_moment() } else { None };
        let during = if let Some(kept_hints) = burst_over {
            self.burst(kept_hints)
        } else if let Some((write, during)) = away {
            before.extend(write);
            during
        } else {
            // <llm-prose>
            // Delays accumulate, so only the first delay can be long, or the sync would
            // often finish before most changes run.
            // </llm-prose>
            (0..self.number(7))
                .map(|index| self.scheduled(if index == 0 { 8 } else { 2 }))
                .collect()
        };
        Round {
            rename,
            starts_quiet: burst_over.is_some() || tc.draw(gs::booleans()),
            before,
            during,
            faults,
            mode: match self.number(9) {
                8 | 9 => SyncMode::Crawl,
                6 | 7 => SyncMode::EventsOnly,
                5 => SyncMode::Check,
                3 | 4 => SyncMode::Events,
                _ => SyncMode::Normal,
            },
            cookie_is_lost: self.number(9) == 9,
            cookie_overtakes: if self.abilities.can_miss_events {
                tc.draw(gs::sampled_from(vec![0, 0, 1, 2, usize::MAX]))
            } else {
                0
            },
            plan: {
                let calls = tc.draw(gs::integers::<u32>().max_value(12));
                tc.draw(gs::sampled_from(vec![
                    Plan::Finish,
                    Plan::Finish,
                    Plan::KeepClock,
                    Plan::Crash(calls),
                    Plan::Pause(calls),
                ]))
            },
        }
    }
}

const PATHS: &[&str] = &[
    "root",
    "root/a",
    "root/b",
    "root/a/a",
    "root/a/b",
    "root/b/a",
    "root/b/b",
    "root/a/a/a",
    "root/a/a/b",
    "root/b/a/a",
    "out/a",
    "out/b",
    "out/a/a",
    "out/a/b",
    "root/A",
    "root/a/B",
    "root/A/b",
];

const ENAMETOOLONG: Errno = Errno::from_unix(36);

struct OwedChange {
    rename: Option<Op>,
    ops: Vec<Op>,
}

// <llm-prose>
// `root` and `out` keep their case, because the simulator finds the root by its exact
// path.
// </llm-prose>
fn in_other_case(path: &SimPath) -> SimPath {
    let (dir, name) = path.split_last().expect("the path has a name");
    if dir == SimPath::top() {
        return path.clone();
    }
    dir.join(&swap_case(&name))
}
