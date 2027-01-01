// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Exhaustive tests of gander against the simulated kernel for Linux, illumos, macOS, and
//! Windows.
//!
//! Each run sets up a small tree, syncs while files change (the _raced sync_), and syncs
//! once more. Many runs start with an earlier sync and one change (the _trigger_). The
//! tests try every sequence of up to `WATCHGOOSE_EXHAUSTIVE_DEPTH` changes (2 by default)
//! from a fixed list.
// </llm-prose>

use crate::platforms::{inotify::inotify, macos::macos, ports::ports, windows::windows};
use std::{
    fmt::Debug,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    thread,
    time::Duration,
};
use watchgoose_core::{
    directory_fds::DirectoryFds,
    engine::{Limits, SyncMode},
    fsevents::Fsevents,
    kqueue::KqueueSys,
    platform::FileSystem,
    stat::Permissions,
};
use watchgoose_sim::{
    check::{Checker, SavedRun},
    dirs::{ListedMetadata, ListingRule, SimDirs},
    fs::{CaseRule, Descriptor, FileIds, Op, PortFailure},
    fsevents::{MissingEvents, SimStream, Spelling},
    kqueue::SimKqueue,
    platform::SimPlatform,
    windows::{JournalLimits, Overtaking, SimJournal},
    world::{Scheduled, SharedWorld, System, World},
};

#[derive(Clone, Copy, Debug)]
enum Kernel {
    Inotify { watch_limit: usize },
    Ports,
    Fsevents { stream: Stream, directory_fds: usize },
    Windows { volume: Volume, overtaking: Overtaking },
}

#[derive(Clone, Copy, Debug)]
enum Volume {
    Ntfs,
    NtfsWithoutJournal,
    NtfsWithShortNames,
    Refs,
}

impl Volume {
    // <llm-prose>
    // Trying every `Overtaking` here is much slower. The random tests in `scenarios.rs`
    // try them all.
    // </llm-prose>
    fn overtakings(self) -> &'static [Overtaking] {
        match self {
            Self::Ntfs => &[Overtaking::Never, Overtaking::NoEvent],
            Self::NtfsWithoutJournal => &[Overtaking::OldPath, Overtaking::NoEvent],
            Self::NtfsWithShortNames => &[Overtaking::OldPath],
            Self::Refs => &[Overtaking::Never, Overtaking::OldPath],
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Stream {
    InOrder,
    OtherSpelling,
    Late,
    Missing,
    MissingWithCrawl,
}

// <llm-prose>
// `out/a/f` lets changes during a sync replace `root/a` with `out/a`, leaving only
// metadata such as the inode number to distinguish the new `root/a/f`.
// </llm-prose>
fn trees(kernel: Kernel) -> Vec<Vec<Op>> {
    let dir = |path: &str| Op::Mkdir(path.into());
    let file = |path: &str| Op::Create(path.into());
    let link = |from: &str, to: &str| Op::Link(from.into(), to.into());
    let mut trees = vec![
        vec![dir("root/a"), file("root/a/f"), dir("out/a"), file("out/a/f")],
        vec![dir("root/a"), dir("root/b"), file("root/b/f"), dir("root/a/c")],
        vec![file("root/a"), file("root/b")],
        vec![file("root/b"), dir("root/a"), link("root/b", "root/a/f")],
    ];
    match kernel {
        Kernel::Windows { .. } => {
            // <llm-prose>
            // Opening one file during setup lets `WriteOpen` and `Close` interleave in
            // any order with other changes.
            // </llm-prose>
            for (tree, open) in
                trees.iter_mut().zip(["root/a/f", "root/b/f", "root/b", "root/a/f"])
            {
                tree.push(Op::Open(open.into()));
            }
            // <llm-prose>
            // Only an empty root can be deleted.
            // </llm-prose>
            trees.push(vec![dir("out/a"), file("out/a/f")]);
        }
        Kernel::Inotify { .. } | Kernel::Ports | Kernel::Fsevents { .. } => {}
    }
    trees
}

fn changes(kernel: Kernel) -> Vec<Scheduled> {
    let paths = ["root/a", "root/b", "root/a/f", "out/a"];
    let mut ops = Vec::new();
    for path in paths {
        ops.push(Op::Create(path.into()));
        ops.push(Op::Mkdir(path.into()));
        ops.push(Op::Write(path.into()));
        ops.push(Op::Remove(path.into()));
        for to in paths {
            if to != path {
                ops.push(Op::Rename(path.into(), to.into()));
            }
        }
    }
    ops.push(Op::Remove("root/b/f".into()));
    // <llm-prose>
    // On Windows, only listing a directory can be denied.
    // </llm-prose>
    let unreadable = match kernel {
        Kernel::Windows { .. } => 0o100,
        Kernel::Inotify { .. } | Kernel::Ports | Kernel::Fsevents { .. } => 0o000,
    };
    ops.push(Op::Chmod("root/a".into(), Permissions::new(unreadable)));
    ops.push(Op::Chmod("root/a".into(), Permissions::new(0o755)));
    ops.push(Op::Link("root/a/f".into(), "root/b".into()));
    ops.push(Op::Link("root/b".into(), "root/a/f".into()));
    match kernel {
        Kernel::Windows { .. } => {
            let open = Descriptor(0);
            let rename = |from: &str, to: &str| Op::Rename(from.into(), to.into());
            ops.extend([
                Op::WriteOpen(open),
                Op::Close(open),
                // <llm-prose>
                // The next three changes can be overtaken after a directory is renamed
                // (see `Overtaking`).
                // </llm-prose>
                Op::Write("root/b/f".into()),
                rename("out/a/f", "root/b/f"),
                rename("out/a/f", "root/a/F"),
                Op::Remove("root".into()),
                Op::Mkdir("root".into()),
                rename("out/a", "root"),
                rename("root", "out/b"),
                rename("out/b", "root"),
            ]);
        }
        Kernel::Inotify { .. } | Kernel::Ports | Kernel::Fsevents { .. } => {}
    }
    let mut changes: Vec<Scheduled> =
        ops.into_iter().map(|op| Scheduled::new(0, op)).collect();
    match kernel {
        Kernel::Ports => {
            for path in paths {
                for delay in [1, 3] {
                    changes.push(Scheduled {
                        announced_early: Some(delay),
                        ..Scheduled::new(0, Op::Remove(path.into()))
                    });
                }
            }
            for path in ["root/a", "root/a/f"] {
                for delay in [2, 5] {
                    for op in [Op::Create(path.into()), Op::Write(path.into())] {
                        changes.push(Scheduled {
                            entered_early: Some(delay),
                            ..Scheduled::new(0, op)
                        });
                    }
                }
            }
        }
        Kernel::Inotify { .. } | Kernel::Fsevents { .. } => {
            let exchange = Op::Exchange("root/a".into(), "out/a".into());
            changes.push(Scheduled::new(0, exchange));
        }
        Kernel::Windows { .. } => {}
    }
    match kernel {
        Kernel::Inotify { .. } => {
            for path in ["root/a", "root/a/f"] {
                for op in [Op::Mount(path.into()), Op::Unmount(path.into())] {
                    changes.push(Scheduled::new(0, op));
                }
            }
        }
        Kernel::Ports | Kernel::Fsevents { .. } | Kernel::Windows { .. } => {}
    }
    changes
}

#[derive(Clone, Debug)]
struct Run<'a> {
    kernel: Kernel,
    listing: ListingRule,
    listed_metadata: ListedMetadata,
    tree: &'a [Op],
    trigger: Option<&'a Op>,
    during: Vec<Scheduled>,
    raced: SyncMode,
}

impl Run<'_> {
    fn execute(&self, logging: bool) -> Outcome {
        match self.kernel {
            Kernel::Inotify { .. } => self.execute_on(inotify, logging),
            Kernel::Ports => self.execute_on(ports, logging),
            Kernel::Fsevents { directory_fds, .. } => self.execute_on(
                |world| macos(world, DirectoryFds::at_most(directory_fds)),
                logging,
            ),
            Kernel::Windows { .. } => self.execute_on(windows, logging),
        }
    }

    fn execute_on<P, F>(&self, platform: F, logging: bool) -> Outcome
    where
        P: SimPlatform,
        F: FnOnce(SharedWorld) -> P,
    {
        let world = self.set_up(logging);
        let mut checker = Checker::new(&world, platform);
        match self.start(&mut checker) {
            Ok(()) => self.finish(&mut checker),
            Err(message) => self.failure(&world.borrow(), &message),
        }
    }

    fn set_up(&self, logging: bool) -> SharedWorld {
        let case = match self.kernel {
            Kernel::Fsevents { stream: Stream::OtherSpelling, .. }
            | Kernel::Windows { .. } => CaseRule::Insensitive,
            Kernel::Inotify { .. } | Kernel::Ports | Kernel::Fsevents { .. } => {
                CaseRule::Sensitive
            }
        };
        let shared = World::new(case, Duration::from_nanos(1));
        let mut world = shared.borrow_mut();
        world.logging = logging;
        world.listing = self.listing;
        world.listed_metadata = self.listed_metadata;
        match self.kernel {
            Kernel::Inotify { watch_limit } => world.inotify.watch_limit = watch_limit,
            Kernel::Ports => {}
            Kernel::Fsevents { stream, .. } => match stream {
                Stream::InOrder | Stream::Late => {}
                Stream::OtherSpelling => world.fsevents.spelling = Spelling::Swapped,
                Stream::Missing | Stream::MissingWithCrawl => {
                    world.fsevents.missing = MissingEvents::Everything;
                }
            },
            Kernel::Windows { volume, overtaking } => {
                let has_journal = match volume {
                    Volume::Ntfs | Volume::NtfsWithShortNames | Volume::Refs => true,
                    Volume::NtfsWithoutJournal => false,
                };
                // <llm-prose>
                // A batch of 1 lets changes happen between journal reads.
                // </llm-prose>
                let limits = JournalLimits { batch: 1, ..JournalLimits::default() };
                world.windows.journal = has_journal.then(|| SimJournal::new(limits));
                world.windows.overtaking = overtaking;
                world.windows.overtakes_only_replacements = !has_journal;
                match volume {
                    Volume::Ntfs => {}
                    Volume::NtfsWithoutJournal => {
                        // <llm-prose>
                        // `NtfsWithoutJournal` and `Refs` use the older form of deletion
                        // so both forms are tested.
                        // </llm-prose>
                        world.windows.deletes_stay_pending = true;
                    }
                    Volume::NtfsWithShortNames => world.windows.short_names = true,
                    Volume::Refs => {
                        world.windows.deletes_stay_pending = true;
                        world.windows.file_system = FileSystem::Refs;
                        world.windows.closes_move_times = true;
                        world.fs.file_ids = FileIds::Refs;
                    }
                }
            }
        }
        drop(world);
        shared
    }

    // <llm-prose>
    // Defects on illumos, macOS, and Windows can hide changes until the next check or
    // crawl.
    // </llm-prose>
    fn first_and_last_mode(&self) -> SyncMode {
        match self.kernel {
            Kernel::Fsevents { stream: Stream::MissingWithCrawl, .. } => SyncMode::Crawl,
            Kernel::Ports | Kernel::Fsevents { .. } | Kernel::Windows { .. } => {
                SyncMode::Check
            }
            Kernel::Inotify { .. } => SyncMode::Normal,
        }
    }

    // <llm-prose>
    /// `SavedRun` reuses this state across different `during` sequences, so `start` must
    /// not depend on `self.during`.
    // </llm-prose>
    fn start<P: SimPlatform>(&self, checker: &mut Checker<P>) -> Result<(), String> {
        checker.world().borrow_mut().apply_all(self.tree);
        if !self.has_clients() {
            checker.remove_clients();
        }
        // <llm-prose>
        // These small trees never reach the default of 1,024 paths between event reads.
        // We lower it only for `ListingRule::FrozenAtOpen` so syncs without those reads
        // are still tested.
        // </llm-prose>
        if self.listing == ListingRule::FrozenAtOpen {
            let limits = Limits { paths_between_events: 1, ..Limits::default() };
            checker.set_limits(limits);
        }
        if let Some(trigger) = self.trigger {
            checker.round(Vec::new(), self.first_and_last_mode())?;
            let mut world = checker.world().borrow_mut();
            // <llm-prose>
            // Advancing 40 seconds passes `ports::SETTLE`, after which gander relies on
            // events for a path on illumos.
            // </llm-prose>
            world.apply(&Op::AdvanceClock(Duration::from_secs(40)));
            world.apply(trigger);
        }
        Ok(())
    }

    fn finish<P: SimPlatform>(&self, checker: &mut Checker<P>) -> Outcome {
        if let Kernel::Fsevents { stream: Stream::Late, .. } = self.kernel {
            checker.world().borrow_mut().fsevents.cookie_overtakes = usize::MAX;
        }
        let raced = checker.round(self.during.clone(), self.raced);
        checker.world().borrow_mut().fsevents.cookie_overtakes = 0;
        if let Err(message) = raced {
            return self.failure(&checker.world().borrow(), &message);
        }
        let changes_left = checker.changes_left_after_looks;
        {
            let world = checker.world().borrow();
            if world.failed_changes > world.refused_changes {
                return Outcome::Redundant;
            }
            if world.refused_changes > 0 {
                return Outcome::Refused { changes_left };
            }
        }
        let last = checker.round(Vec::new(), self.first_and_last_mode());
        match last.and_then(|()| checker.check_clients()) {
            Ok(()) => Outcome::Passed { changes_left },
            Err(message) => self.failure(&checker.world().borrow(), &message),
        }
    }

    fn fail_with_log(&self) -> ! {
        match self.execute(true) {
            Outcome::Failed(message) => panic!("{message}"),
            Outcome::Passed { .. } | Outcome::Refused { .. } | Outcome::Redundant => {
                unreachable!("the same run gives the same result")
            }
        }
    }

    fn failure(&self, world: &World, message: &str) -> Outcome {
        Outcome::Failed(format!("{message}\n{self:#?}\n{}", world.log()))
    }

    // <llm-prose>
    // Clients add many more timings, so only some runs include them.
    // </llm-prose>
    fn has_clients(&self) -> bool {
        let hears_everything = match self.kernel {
            Kernel::Fsevents {
                stream: Stream::Missing | Stream::MissingWithCrawl,
                ..
            } => false,
            Kernel::Inotify { .. }
            | Kernel::Ports
            | Kernel::Fsevents { .. }
            | Kernel::Windows { .. } => true,
        };
        hears_everything
            && self.listing == ListingRule::FrozenAtOpen
            && (self.trigger.is_none() || self.raced == SyncMode::Normal)
    }

    // <llm-prose>
    // Steps to the next timing for `during`, returning `false` when none remain.
    //
    // The `after_calls` delays work like an odometer. The last `changes_left` changes
    // didn't run during the raced sync, and delaying them further can't make them run, so
    // we reset them to 0 and increment the change before them. A two-step change counts
    // as run once its first step has run.
    // </llm-prose>
    fn advance(&mut self, changes_left: usize) -> bool {
        let mut index = self.during.len();
        if changes_left > 0 {
            let first_late = index - changes_left;
            for late in &mut self.during[first_late..] {
                late.after_calls = 0;
            }
            index = first_late;
        }
        match index.checked_sub(1) {
            Some(last) => {
                self.during[last].after_calls += 1;
                true
            }
            None => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Passed { changes_left: usize },
    // <llm-prose>
    // A change had no effect, so this run adds little over one without it and we skip its
    // other timings.
    // </llm-prose>
    Redundant,
    // <llm-prose>
    // A change failed because gander still held a file handle to the deleted root.
    // Another timing can succeed, so we keep trying them.
    // </llm-prose>
    Refused { changes_left: usize },
    Failed(String),
}

fn explore(kernel: Kernel, depth: usize) {
    let trees = trees(kernel);
    let changes = changes(kernel);
    let mut starts = starts_with_changes(kernel, &trees, &changes);
    let first_failure = starts.len();
    starts.extend(starts_with_failures(kernel, &trees, &changes));
    let next = AtomicUsize::new(0);
    let runs = AtomicU64::new(0);
    let threads = thread::available_parallelism().map_or(1, usize::from);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(start) = starts.get(index) else { break };
                    let depth = if index < first_failure { depth } else { 1 };
                    let search = Search { changes: &changes, depth, runs: &runs };
                    search.explore(start);
                }
            });
        }
    });
    println!("{kernel:?}: {} runs", runs.into_inner());
}

fn raced_modes(kernel: Kernel) -> &'static [SyncMode] {
    match kernel {
        Kernel::Fsevents { stream: Stream::MissingWithCrawl, .. } => &[SyncMode::Crawl],
        Kernel::Inotify { .. }
        | Kernel::Ports
        | Kernel::Fsevents { .. }
        | Kernel::Windows { .. } => &[SyncMode::Check, SyncMode::Normal],
    }
}

fn starts_with_changes<'a>(
    kernel: Kernel,
    trees: &'a [Vec<Op>],
    changes: &'a [Scheduled],
) -> Vec<Run<'a>> {
    let mut starts = Vec::new();
    let mut listings = vec![
        (ListingRule::Live, ListedMetadata::None),
        (ListingRule::FrozenAtOpen, ListedMetadata::None),
    ];
    match kernel {
        Kernel::Fsevents { .. } => {
            listings.push((ListingRule::Live, ListedMetadata::Files));
        }
        Kernel::Inotify { .. } | Kernel::Ports | Kernel::Windows { .. } => {}
    }
    for (listing, listed_metadata) in listings {
        for tree in trees {
            for first in changes {
                let during = vec![first.clone()];
                // <llm-prose>
                // Without a trigger, every sync mode crawls, so we try only one.
                // </llm-prose>
                let run = Run {
                    kernel,
                    listing,
                    listed_metadata,
                    tree,
                    trigger: None,
                    during,
                    raced: raced_modes(kernel)[0],
                };
                starts.push(run.clone());
                for trigger in changes.iter().filter(|change| {
                    change.announced_early.is_none() && change.entered_early.is_none()
                }) {
                    let trigger = Some(&trigger.op);
                    let runs = raced_modes(kernel).iter().map(|raced| Run {
                        trigger,
                        raced: *raced,
                        ..run.clone()
                    });
                    starts.extend(runs);
                }
            }
        }
    }
    starts
}

// <llm-prose>
/// We inject kernel failures without file changes because combining both would take too
/// long. The random tests in `scenarios.rs` mix them.
// </llm-prose>
fn starts_with_failures<'a>(
    kernel: Kernel,
    trees: &'a [Vec<Op>],
    changes: &'a [Scheduled],
) -> Vec<Run<'a>> {
    let failures = kernel_failures(kernel);
    let mut starts = Vec::new();
    for tree in trees {
        for failure in &failures {
            let run = Run {
                kernel,
                listing: ListingRule::Live,
                listed_metadata: ListedMetadata::None,
                tree,
                trigger: None,
                during: vec![failure.clone()],
                raced: raced_modes(kernel)[0],
            };
            starts.push(run.clone());
            let triggers = changes.iter().map(|change| &change.op);
            starts.extend(triggers.map(|op| Run { trigger: Some(op), ..run.clone() }));
        }
    }
    starts
}

fn kernel_failures(kernel: Kernel) -> Vec<Scheduled> {
    match kernel {
        Kernel::Ports => {
            let failures = [PortFailure::Allocation, PortFailure::Comparison]
                .map(|failure| Scheduled::new(0, Op::FailInPorts(failure, 1)));
            let unmounts = [None, Some(2)].map(|removal_stalls| Scheduled {
                removal_stalls,
                ..Scheduled::new(0, Op::FailToUnmount)
            });
            failures.into_iter().chain(unmounts).collect()
        }
        Kernel::Inotify { .. } | Kernel::Fsevents { .. } | Kernel::Windows { .. } => {
            Vec::new()
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Search<'a> {
    changes: &'a [Scheduled],
    depth: usize,
    runs: &'a AtomicU64,
}

impl Search<'_> {
    fn explore(&self, start: &Run<'_>) {
        match start.kernel {
            Kernel::Inotify { .. } => self.explore_on(start, inotify),
            Kernel::Ports => self.explore_on(start, ports),
            Kernel::Fsevents { directory_fds, .. } => self.explore_on(start, |world| {
                macos(world, DirectoryFds::at_most(directory_fds))
            }),
            Kernel::Windows { .. } => self.explore_on(start, windows),
        }
    }

    fn explore_on<P, F>(&self, start: &Run<'_>, platform: F)
    where
        P: SimPlatform + Clone,
        F: FnOnce(SharedWorld) -> P,
    {
        let world = start.set_up(false);
        let mut checker = Checker::new(&world, platform);
        if start.start(&mut checker).is_err() {
            start.fail_with_log();
        }
        self.explore_sequences(start, &mut SavedRun::new(checker));
    }

    // <llm-prose>
    // If no timing of `prefix` passes, one of its changes did nothing or was always
    // refused, so we skip longer sequences.
    // </llm-prose>
    fn explore_sequences<P: SimPlatform + Clone>(
        &self,
        prefix: &Run<'_>,
        saved: &mut SavedRun<P>,
    ) {
        let mut run = prefix.clone();
        for change in &mut run.during {
            change.after_calls = 0;
        }
        let mut valid = false;
        loop {
            self.runs.fetch_add(1, Ordering::Relaxed);
            match saved.resume(|checker| run.finish(checker)) {
                Outcome::Passed { changes_left } => {
                    valid = true;
                    if !run.advance(changes_left) {
                        break;
                    }
                }
                Outcome::Refused { changes_left } => {
                    if !run.advance(changes_left) {
                        break;
                    }
                }
                Outcome::Redundant => break,
                Outcome::Failed(_) => run.fail_with_log(),
            }
        }
        if valid && run.during.len() < self.depth {
            for change in self.changes {
                let mut longer = run.clone();
                longer.during.push(change.clone());
                self.explore_sequences(&longer, saved);
            }
        }
    }
}

fn timings(change: &Scheduled) -> Vec<u32> {
    let mut run = Run {
        kernel: Kernel::Ports,
        listing: ListingRule::Live,
        listed_metadata: ListedMetadata::None,
        tree: &trees(Kernel::Ports)[0],
        trigger: None,
        during: vec![change.clone()],
        raced: SyncMode::Check,
    };
    let mut timings = Vec::new();
    loop {
        timings.push(run.during[0].after_calls);
        match run.execute(false) {
            Outcome::Passed { changes_left } => {
                if !run.advance(changes_left) {
                    return timings;
                }
            }
            Outcome::Redundant | Outcome::Refused { .. } => {
                panic!("{change:?} does something")
            }
            Outcome::Failed(message) => panic!("{message}"),
        }
    }
}

#[test]
fn a_change_in_two_steps_is_tried_at_every_point() {
    for delay in [1, 3, 5] {
        let remove = Scheduled::new(0, Op::Remove("root/a/f".into()));
        let early = Scheduled { announced_early: Some(delay), ..remove.clone() };
        assert_eq!(timings(&early), timings(&remove), "{early:?}");
        let write = Scheduled::new(0, Op::Write("root/a/f".into()));
        let early = Scheduled { entered_early: Some(delay), ..write.clone() };
        assert_eq!(timings(&early), timings(&write), "{early:?}");
    }
}

fn compare_saved_and_fresh_runs(kernel: Kernel) {
    match kernel {
        Kernel::Inotify { .. } => compare_on(kernel, inotify),
        Kernel::Ports => compare_on(kernel, ports),
        Kernel::Windows { .. } => compare_on(kernel, windows),
        Kernel::Fsevents { directory_fds, .. } => {
            compare_on(kernel, |world| {
                macos(world, DirectoryFds::at_most(directory_fds))
            });
        }
    }
}

fn compare_on<P, F>(kernel: Kernel, platform: F)
where
    P: SimPlatform + Clone + Debug,
    F: Fn(SharedWorld) -> P,
{
    const STARTS: usize = 8;
    const RUNS_PER_COMPARISON: usize = 31;
    // <llm-prose>
    // Stepping by a large prime spreads our sample across different kinds of starts and
    // changes.
    // </llm-prose>
    const STEP: usize = 7_919;
    let trees = trees(kernel);
    let changes = changes(kernel);
    let mut starts = starts_with_changes(kernel, &trees, &changes);
    starts.extend(starts_with_failures(kernel, &trees, &changes));
    let mut with_two_changes = 0;
    for index in (0..starts.len()).map(|index| index * STEP) {
        let start = &starts[index % starts.len()];
        let begin = || {
            let world = start.set_up(false);
            let mut checker = Checker::new(&world, &platform);
            start.start(&mut checker).expect("the first sync is right");
            checker
        };
        let mut saved = SavedRun::new(begin());
        let second = &changes[index % changes.len()];
        let one = start.during.clone();
        let mut two = one.clone();
        two.push(second.clone());
        for during in [one, two] {
            let mut run = Run { during, ..start.clone() };
            let mut has_passed = false;
            for count in 0.. {
                let outcome = if count % RUNS_PER_COMPARISON == 2 {
                    let resumed = saved.resume(|checker| End::new(&run, checker));
                    assert_eq!(resumed, End::new(&run, &mut begin()), "{run:#?}");
                    resumed.outcome
                } else {
                    saved.resume(|checker| run.finish(checker))
                };
                match outcome {
                    Outcome::Passed { changes_left } => {
                        has_passed = true;
                        if !run.advance(changes_left) {
                            break;
                        }
                    }
                    Outcome::Refused { changes_left } => {
                        if !run.advance(changes_left) {
                            break;
                        }
                    }
                    Outcome::Redundant => break,
                    Outcome::Failed(message) => panic!("{message}"),
                }
            }
            if !has_passed {
                break;
            }
            with_two_changes += usize::from(run.during.len() == 2);
        }
        if with_two_changes == STARTS {
            return;
        }
    }
    panic!("only {with_two_changes} starts of {kernel:?} have runs with two changes");
}

#[derive(Debug, PartialEq, Eq)]
struct End {
    outcome: Outcome,
    // <llm-prose>
    // We sort the debug lines because `HashMap` iteration order is random.
    // </llm-prose>
    state: Vec<String>,
}

impl End {
    fn new<P: SimPlatform + Debug>(run: &Run<'_>, checker: &mut Checker<P>) -> Self {
        let outcome = run.finish(checker);
        let state = format!("{checker:#?}");
        // <llm-prose>
        // Wakers print as an address, which differs for each copy.
        // </llm-prose>
        let is_address = |line: &&str| line.trim_start().starts_with("data: 0x");
        let mut state: Vec<String> =
            state.lines().filter(|line| !is_address(line)).map(str::to_owned).collect();
        state.sort_unstable();
        Self { outcome, state }
    }
}

#[test]
fn on_linux_a_saved_run_ends_like_a_fresh_one() {
    for watch_limit in [0, 1, usize::MAX] {
        compare_saved_and_fresh_runs(Kernel::Inotify { watch_limit });
    }
}

#[test]
fn on_illumos_a_saved_run_ends_like_a_fresh_one() {
    compare_saved_and_fresh_runs(Kernel::Ports);
}

#[test]
fn on_windows_a_saved_run_ends_like_a_fresh_one() {
    for volume in [
        Volume::Ntfs,
        Volume::NtfsWithoutJournal,
        Volume::NtfsWithShortNames,
        Volume::Refs,
    ] {
        for overtaking in volume.overtakings() {
            let kernel = Kernel::Windows { volume, overtaking: *overtaking };
            compare_saved_and_fresh_runs(kernel);
        }
    }
}

fn compare_on_macos(directory_fds: usize) {
    for stream in [
        Stream::InOrder,
        Stream::OtherSpelling,
        Stream::Late,
        Stream::Missing,
        Stream::MissingWithCrawl,
    ] {
        compare_saved_and_fresh_runs(Kernel::Fsevents { stream, directory_fds });
    }
}

#[test]
fn on_macos_a_saved_run_ends_like_a_fresh_one() {
    compare_on_macos(0);
}

#[test]
fn with_one_registration_a_saved_run_ends_like_a_fresh_one() {
    compare_on_macos(1);
}

#[test]
fn with_registrations_a_saved_run_ends_like_a_fresh_one() {
    compare_on_macos(usize::MAX);
}

#[test]
fn waking_a_run_doesnt_wake_the_next_one() {
    let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
    world.borrow_mut().system = System::MacOs;
    let kqueue = SimKqueue::new(world.clone());
    let checker = Checker::new(&world, |world| {
        Fsevents::new(
            SimDirs::new(world.clone()),
            SimStream::new(world),
            Some(kqueue.clone()),
            DirectoryFds::at_most(usize::MAX),
        )
    });
    let mut saved = SavedRun::new(checker);
    let is_woken = || world.borrow().kqueues[0].is_readable();
    let old_waker = saved.resume(|_| {
        let waker = kqueue.waker();
        assert!(!is_woken());
        waker.wake_by_ref();
        assert!(is_woken());
        waker
    });
    saved.resume(|_| {
        assert!(!is_woken());
        old_waker.wake();
        assert!(!is_woken());
    });
}

fn explore_fsevents(stream: Stream, directory_fds: usize) {
    explore(Kernel::Fsevents { stream, directory_fds }, depth());
}

fn explore_windows(volume: Volume) {
    for overtaking in volume.overtakings() {
        explore(Kernel::Windows { volume, overtaking: *overtaking }, depth());
    }
}

fn depth() -> usize {
    match std::env::var("WATCHGOOSE_EXHAUSTIVE_DEPTH") {
        Ok(depth) => depth.parse().expect("WATCHGOOSE_EXHAUSTIVE_DEPTH is a number"),
        Err(_) => 2,
    }
}

#[test]
fn inotify_exhaustive() {
    explore(Kernel::Inotify { watch_limit: usize::MAX }, depth());
}

#[test]
fn inotify_without_watches_exhaustive() {
    explore(Kernel::Inotify { watch_limit: 0 }, depth());
}

#[test]
fn inotify_with_one_watch_exhaustive() {
    explore(Kernel::Inotify { watch_limit: 1 }, depth());
}

#[test]
fn event_ports_exhaustive() {
    explore(Kernel::Ports, depth());
}

#[test]
fn fsevents_without_events_exhaustive() {
    explore_fsevents(Stream::MissingWithCrawl, 0);
}

#[test]
fn fsevents_with_late_events_exhaustive() {
    explore_fsevents(Stream::Late, 0);
}

#[test]
fn fsevents_exhaustive() {
    explore_fsevents(Stream::InOrder, 0);
}

#[test]
fn fsevents_with_other_spelling_exhaustive() {
    explore_fsevents(Stream::OtherSpelling, 0);
}

#[test]
fn fsevents_registered_exhaustive() {
    explore_fsevents(Stream::InOrder, usize::MAX);
}

#[test]
fn fsevents_registered_with_other_spelling_exhaustive() {
    explore_fsevents(Stream::OtherSpelling, usize::MAX);
}

#[test]
fn fsevents_registered_with_late_events_exhaustive() {
    explore_fsevents(Stream::Late, usize::MAX);
}

#[test]
fn fsevents_registered_without_events_exhaustive() {
    explore_fsevents(Stream::Missing, usize::MAX);
}

#[test]
fn fsevents_with_one_registration_exhaustive() {
    explore_fsevents(Stream::InOrder, 1);
}

#[test]
fn fsevents_with_one_registration_and_late_events_exhaustive() {
    explore_fsevents(Stream::Late, 1);
}

#[test]
fn fsevents_with_one_registration_and_no_events_exhaustive() {
    explore_fsevents(Stream::Missing, 1);
}

#[test]
fn ntfs_exhaustive() {
    explore_windows(Volume::Ntfs);
}

#[test]
fn ntfs_without_journal_exhaustive() {
    explore_windows(Volume::NtfsWithoutJournal);
}

#[test]
fn ntfs_with_short_names_exhaustive() {
    explore_windows(Volume::NtfsWithShortNames);
}

#[test]
fn refs_exhaustive() {
    explore_windows(Volume::Refs);
}
