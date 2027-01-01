// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Harness` checks every `Answer` against the promises in "Watching a single file" in
//! `docs/design.md`.
// </llm-prose>

use crate::helpers::cases;
use hegel::{TestCase, generators as gs};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
use watchgoose_core::{
    errno::{Errno, ErrnoKind},
    file_watch::{
        Answer, FileChange, FileClock, FileKey, FileMistake, FilePath, FileQueue,
        FileWatchId, FileWatches, LOOK_INTERVAL, Look, Notice, Observation, Registered,
        StartedLook, TargetState, Turn,
    },
    stat::{Permissions, Timestamp},
    store::Tick,
};
use watchgoose_sim::{
    file_watch::{FileOp, FileWorld, SimFileQueue, SimFileSys, Truth},
    fs::{CaseRule, Descriptor, Object, Op},
    path::SimPath,
    world::System,
};

const CHECK_INTERVAL: Duration = Duration::from_secs(10);
// <llm-prose>
/// No test reaches this interval, so anything reported then was reported because of an
/// event.
// </llm-prose>
const NO_CHECKS: Duration = Duration::from_secs(1_000_000);
const NANOSECOND: Duration = Duration::from_nanos(1);
const MICROSECOND: Duration = Duration::from_micros(1);
const SETTLE: Duration = Duration::from_millis(50);

const PATHS: [&str; 9] = [
    "/root/a",
    "/root/d/a",
    "/root/l",
    "/root/l/a",
    "/root/d/../a",
    "/root/a/",
    "/root/l/.",
    "/root/a/..",
    "/root/l/d/..",
];

#[derive(Clone, Debug)]
enum Step {
    Change(FileOp),
    Advance(Duration),
    Query(usize),
    QueryOld(usize, usize),
    Next(usize, Duration),
    DropNext(usize),
    Drop(usize),
}

#[derive(Clone, Debug)]
struct Scheduled {
    after_calls: u64,
    step: Step,
}

#[derive(Clone, Debug)]
struct Scenario {
    system: System,
    granularity: Duration,
    check_interval: Duration,
    has_remote_dirs: bool,
    reports_writes: bool,
    queue_limit: usize,
    watch_limit: usize,
    port_capacity: usize,
    paths: Vec<&'static str>,
    setup: Vec<FileOp>,
    // <llm-prose>
    /// Each round runs the first list, then runs the scheduled steps during the looks
    /// that follow.
    // </llm-prose>
    rounds: Vec<(Vec<Step>, Vec<Scheduled>)>,
}

impl Scenario {
    fn new(system: System, paths: &[&'static str], setup: &[FileOp]) -> Self {
        Self {
            system,
            granularity: NANOSECOND,
            check_interval: NO_CHECKS,
            has_remote_dirs: false,
            reports_writes: true,
            queue_limit: usize::MAX,
            watch_limit: usize::MAX,
            port_capacity: usize::MAX,
            paths: paths.to_vec(),
            setup: setup.to_vec(),
            rounds: Vec::new(),
        }
    }

    fn run(&self, mistake: Option<FileMistake>) {
        let harness = Harness::new(self, mistake);
        for (steps, during) in &self.rounds {
            harness.schedule.borrow_mut().extend(during.iter().cloned());
            for step in steps {
                harness.step(step);
            }
            harness.finish_schedule();
            harness.expect_no_late_notice();
        }
        harness.finish();
    }
}

struct Explain<'a> {
    scenario: &'a Scenario,
    mistake: Option<FileMistake>,
}

impl Drop for Explain<'_> {
    fn drop(&mut self) {
        if thread::panicking() && self.mistake.is_none() {
            eprintln!("{:?}", self.scenario);
        }
    }
}

type Watches = FileWatches<SimFileQueue, Caller>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NextId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Next {
    id: NextId,
    after: FileClock,
    settle: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caller {
    Query { file: usize, asked: Moment, since: Option<FileClock> },
    Next { file: usize, id: NextId, after: FileClock },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Moment(usize);

#[derive(Clone, Copy, Debug)]
struct Past {
    from: Moment,
    truth: Result<Truth, Errno>,
    is_hidden: bool,
}

struct File {
    path: &'static str,
    key: FileKey,
    is_dropped: bool,
    past: Vec<Past>,
    touched: Option<Moment>,
    // <llm-prose>
    /// The last change that only a check of the file finds, while no look started after
    /// it has answered.
    // </llm-prose>
    hidden: Option<Moment>,
    answers: BTreeMap<Tick, Answered>,
    // <llm-prose>
    /// The number of the last look at this file, counting the looks at all files.
    // </llm-prose>
    look: u32,
    // <llm-prose>
    /// The last look that started while the file wasn't covered. A write before it can have
    /// left the metadata unchanged, and then no result reports it.
    // </llm-prose>
    look_after_gap: u32,
    look_started: Moment,
    dropped_before_look: usize,
    // <llm-prose>
    /// What the last look asked the queue to watch.
    // </llm-prose>
    wanted: BTreeSet<Object>,
    // <llm-prose>
    /// In `/root/a/..`, the target can also be the directory of `a`.
    // </llm-prose>
    wanted_one_twice: bool,
    was_refused: bool,
    next: Option<Next>,
    is_covered: bool,
}

#[derive(Clone, Copy, Debug)]
struct Answered {
    observation: Observation,
    started: Moment,
    ended: Moment,
    dropped_before: usize,
    // <llm-prose>
    /// What the caller knows: it reads the file after each `Changed` and keeps only what
    /// `stat` agrees with.
    // </llm-prose>
    known: Option<Truth>,
    // <llm-prose>
    /// Whether a result since that read reported `may_have_missed`.
    // </llm-prose>
    is_warned: bool,
    look: u32,
    // <llm-prose>
    /// Whether a gap in the coverage is newer than `known`.
    // </llm-prose>
    has_gap: bool,
}

impl File {
    fn has_gap_since(&self, answer: &Answered) -> bool {
        answer.has_gap || self.look_after_gap > answer.look
    }

    fn truth_at(&self, moment: Moment) -> Result<Truth, Errno> {
        let past = self.past.iter().rev().find(|past| past.from <= moment);
        past.expect("the first one is from the start").truth
    }

    fn last_clock(&self) -> Option<FileClock> {
        self.old_clock(0)
    }

    fn old_clock(&self, back: usize) -> Option<FileClock> {
        self.answers.values().rev().nth(back).map(|answer| answer.observation.clock)
    }
}

struct Harness {
    world: FileWorld,
    watches: RefCell<Watches>,
    files: RefCell<Vec<File>>,
    schedule: RefCell<VecDeque<Scheduled>>,
    calls_until_next: Cell<Option<u64>>,
    moment: Cell<Moment>,
    looks: Cell<u32>,
    nexts: Cell<usize>,
    reports_writes: bool,
    is_nested: Cell<u32>,
}

impl Harness {
    fn new(scenario: &Scenario, mistake: Option<FileMistake>) -> Rc<Self> {
        let world = FileWorld::new(
            scenario.system,
            CaseRule::Sensitive,
            scenario.granularity,
            scenario.check_interval,
        );
        for op in [Op::Mkdir("root".into()), Op::Mkdir("out".into())] {
            world.apply(&FileOp::Fs(op));
        }
        world.has_remote_dirs(scenario.has_remote_dirs);
        world.report_writes(scenario.reports_writes);
        for op in &scenario.setup {
            world.apply(op);
        }
        // <llm-prose>
        // Nothing from setup should have a recent timestamp.
        // </llm-prose>
        world.apply(&FileOp::Fs(Op::AdvanceClock(Duration::from_secs(60))));
        world.limit(scenario.queue_limit, scenario.watch_limit);
        world.limit_port(scenario.port_capacity);
        let mut watches = FileWatches::new(SimFileQueue(world.clone()));
        watches.set_mistake(mistake);
        let files = scenario.paths.iter().enumerate().map(|(index, path)| File {
            path,
            key: watches.watch(FilePath::new(path.as_bytes()), FileWatchId(index as u64)),
            is_dropped: false,
            past: vec![Past {
                from: Moment(0),
                truth: world.truth(path),
                is_hidden: false,
            }],
            touched: None,
            hidden: None,
            answers: BTreeMap::new(),
            look: 0,
            look_after_gap: 0,
            look_started: Moment(0),
            dropped_before_look: 0,
            wanted: BTreeSet::new(),
            wanted_one_twice: false,
            was_refused: false,
            next: None,
            is_covered: false,
        });
        let files = RefCell::new(files.collect());
        let harness = Rc::new(Self {
            world,
            watches: RefCell::new(watches),
            files,
            schedule: RefCell::default(),
            calls_until_next: Cell::new(None),
            moment: Cell::new(Moment(0)),
            looks: Cell::new(0),
            nexts: Cell::new(0),
            reports_writes: scenario.reports_writes,
            is_nested: Cell::new(0),
        });
        let weak = Rc::downgrade(&harness);
        harness.world.set_before_call(Some(Rc::new(move || {
            weak.upgrade().expect("the harness runs the look").run_scheduled();
        })));
        for file in 0..scenario.paths.len() {
            harness.step(&Step::Query(file));
        }
        harness.settle();
        harness
    }

    fn now(&self) -> Instant {
        self.world.now()
    }

    fn finish_schedule(&self) {
        // <llm-prose>
        // An earlier look can delay the next one by `LOOK_INTERVAL`.
        // </llm-prose>
        self.advance(3 * LOOK_INTERVAL);
        while let Some(scheduled) = self.pop_scheduled() {
            self.step(&scheduled.step);
            self.settle();
        }
    }

    fn pop_scheduled(&self) -> Option<Scheduled> {
        self.calls_until_next.set(None);
        self.schedule.borrow_mut().pop_front()
    }

    fn run_scheduled(&self) {
        loop {
            let Some(next) = self.schedule.borrow().front().map(|next| next.after_calls)
            else {
                return;
            };
            let left = self.calls_until_next.get().unwrap_or(next);
            if left > 0 {
                self.calls_until_next.set(Some(left - 1));
                return;
            }
            let scheduled = self.pop_scheduled().expect("there is one");
            self.step(&scheduled.step);
            // <llm-prose>
            // The task doesn't immediately read the events from a change.
            // </llm-prose>
            match scheduled.step {
                Step::Change(_) => {}
                Step::Advance(_)
                | Step::Query(_)
                | Step::QueryOld(..)
                | Step::Next(..)
                | Step::DropNext(_)
                | Step::Drop(_) => {
                    self.settle();
                }
            }
        }
    }

    fn step(&self, step: &Step) {
        match step {
            Step::Change(op) => self.change(op),
            Step::Advance(time) => self.advance(*time),
            Step::Query(file) => self.step(&Step::QueryOld(*file, 0)),
            Step::QueryOld(file, back) => {
                let files = self.files.borrow();
                if files[*file].is_dropped {
                    return;
                }
                let since = files[*file].old_clock(*back);
                let asked = self.moment.get();
                let caller = Caller::Query { file: *file, asked, since };
                self.watches.borrow_mut().query(files[*file].key, since, caller);
            }
            Step::Next(file, settle) => {
                let mut files = self.files.borrow_mut();
                let Some(after) = files[*file].last_clock() else { return };
                if files[*file].is_dropped {
                    return;
                }
                let id = NextId(self.nexts.get());
                self.nexts.set(id.0 + 1);
                // <llm-prose>
                // A subscription has only one wait at a time.
                // </llm-prose>
                files[*file].next = Some(Next { id, after, settle: *settle });
                let caller = Caller::Next { file: *file, id, after };
                let mut watches = self.watches.borrow_mut();
                watches.wait(files[*file].key, after, *settle, caller, self.now());
            }
            Step::DropNext(file) => self.files.borrow_mut()[*file].next = None,
            Step::Drop(file) => {
                let mut files = self.files.borrow_mut();
                files[*file].is_dropped = true;
                files[*file].wanted.clear();
                files[*file].next = None;
                self.watches.borrow_mut().unwatch(files[*file].key);
            }
        }
    }

    fn change(&self, op: &FileOp) {
        let mut files = self.files.borrow_mut();
        let places: Vec<_> =
            files.iter().map(|file| self.world.watched_places(file.path)).collect();
        self.world.apply(&FileOp::Fs(Op::AdvanceClock(MICROSECOND)));
        let effects = self.world.apply(op);
        if effects.is_empty() {
            return;
        }
        let moment = Moment(self.moment.get().0 + 1);
        self.moment.set(moment);
        for (file, places) in files.iter_mut().zip(places) {
            let truth = self.world.truth(file.path);
            let before = file.past.last().expect("there is always one").truth;
            let is_touched = effects.iter().any(|effect| places.are_touched(effect));
            // <llm-prose>
            // After a hidden change, gander may be watching the wrong places until the
            // next look.
            // </llm-prose>
            let is_hidden = !is_touched || file.hidden.is_some();
            if truth != before {
                file.past.push(Past { from: moment, truth, is_hidden });
            }
            if is_touched {
                file.touched = Some(moment);
            } else if truth != before || self.world.watched_places(file.path) != places {
                file.hidden = Some(moment);
            }
        }
    }

    fn advance(&self, time: Duration) {
        let end = self.now() + time;
        let pass = |time| self.world.apply(&FileOp::Fs(Op::AdvanceClock(time)));
        if self.is_nested.get() > 0 {
            pass(time);
            return;
        }
        loop {
            let next = self.settle();
            let now = self.now();
            match next {
                Some(next) if next < end => {
                    assert!(next > now, "what was due has been done");
                    pass(next - now);
                }
                Some(_) | None => {
                    pass(end.saturating_duration_since(now));
                    break;
                }
            }
        }
        self.settle();
    }

    fn settle(&self) -> Option<Instant> {
        for _ in 0..1_000 {
            let turn = self.turn();
            let has_looks = !turn.looks.is_empty();
            self.run_looks(turn.looks);
            let has_events = turn.listens && self.world.has_events();
            let is_due = turn.wakeup.is_some_and(|wakeup| wakeup <= self.now());
            if !has_looks && !has_events && !is_due {
                return turn.wakeup;
            }
        }
        panic!("the looks never end");
    }

    fn turn(&self) -> Turn {
        let files = self.files.borrow();
        self.watches.borrow_mut().turn(self.now(), usize::MAX, |caller| match caller {
            Caller::Query { .. } => true,
            Caller::Next { file, id, .. } => {
                files[*file].next.is_some_and(|next| next.id == *id)
            }
        })
    }

    fn run_looks(&self, started: Vec<StartedLook>) {
        for look in &started {
            let index = self.index_of(look.key);
            let file = &mut self.files.borrow_mut()[index];
            file.look_started = self.moment.get();
            file.dropped_before_look = self.world.dropped_events();
        }
        for look in started {
            let index = self.index_of(look.key);
            self.looks.set(self.looks.get() + 1);
            self.files.borrow_mut()[index].look = self.looks.get();
            self.is_nested.set(self.is_nested.get() + 1);
            let mut sys = SimFileSys(self.world.clone());
            let mut was_refused = false;
            let mut objects = BTreeSet::new();
            let mut wanted_one_twice = false;
            let found = look.plan.look(&mut sys, |wanted| {
                let directory = wanted.directory.as_ref().map(|name| &name.directory);
                let opened = [wanted.target.as_ref(), wanted.link.as_ref(), directory];
                let opened = opened.into_iter().flatten().map(|opened| opened.object);
                let count = opened.clone().count();
                objects = opened.collect();
                wanted_one_twice = objects.len() < count;
                self.run_scheduled();
                let Registered { is_watched, turn_is_due: _ } =
                    self.watches.borrow_mut().register(look.key, wanted, self.now());
                was_refused = !is_watched;
                is_watched
            });
            self.run_scheduled();
            self.is_nested.set(self.is_nested.get() - 1);
            {
                let file = &mut self.files.borrow_mut()[index];
                if !file.is_covered {
                    file.look_after_gap = file.look;
                }
                file.was_refused = was_refused;
                file.wanted = objects;
                file.wanted_one_twice = wanted_one_twice;
                let reports_writes = self.reports_writes || found.state.stat().is_none();
                file.is_covered = found.is_covered && reports_writes;
            }
            let answers = self.watches.borrow_mut().finish_look(
                look.key,
                found.clone(),
                self.now(),
            );
            for answer in answers {
                self.check(answer);
            }
        }
    }

    fn last_observation(&self) -> Observation {
        let files = self.files.borrow();
        files[0].answers.last_key_value().expect("there is a result").1.observation
    }

    fn index_of(&self, key: FileKey) -> usize {
        let files = self.files.borrow();
        files.iter().position(|file| file.key == key).expect("the file is watched")
    }

    fn check(&self, Answer { caller, observation }: Answer<Caller>) {
        let index = match caller {
            Caller::Query { file, .. } | Caller::Next { file, .. } => file,
        };
        let mut files = self.files.borrow_mut();
        let file = &mut files[index];
        assert!(!file.is_dropped, "a file that was dropped has no response");
        let now = self.moment.get();
        let started = file.look_started;
        let asked = match caller {
            Caller::Query { asked, .. } => asked,
            Caller::Next { .. } => started,
        };

        // <llm-prose>
        // F1 and F5: the reported state held at some moment during the query.
        // </llm-prose>
        let mut possible = (asked.0..=now.0).map(|at| file.truth_at(Moment(at)));
        let is_state = |truth: Result<Truth, Errno>| state_of(truth) == observation.state;
        assert!(
            possible.any(is_state),
            "{observation:?} was never there: {:?}",
            file.past
        );

        let since = match caller {
            Caller::Query { since, .. } => since,
            Caller::Next { after, .. } => Some(after),
        };
        match since {
            None => assert_eq!(observation.change, FileChange::Initial),
            Some(since) => {
                let earlier = file.answers.get(&since.tick).expect("it was an answer");
                self.check_change(file, earlier, &observation);
            }
        }
        match caller {
            Caller::Next { .. } => {
                assert_eq!(observation.change, FileChange::Changed);
                file.next = None;
            }
            Caller::Query { .. } => {}
        }
        // <llm-prose>
        // F3 for file contents. A write during an earlier look may leave metadata
        // unchanged, but some result must eventually report `Changed`.
        // </llm-prose>
        let earlier = since.map(|since| file.answers[&since.tick]);
        let (known, is_warned, has_gap) = match (observation.change, earlier) {
            (FileChange::Unchanged, Some(earlier)) => {
                let is_warned = earlier.is_warned || observation.may_have_missed;
                let mut truths = (asked.0..=now.0)
                    .map(|at| file.truth_at(Moment(at)))
                    .filter(|truth| is_state(*truth));
                assert!(
                    truths.any(|truth| truth.ok() == earlier.known) || is_warned,
                    "a write is missed: only {:?} is known",
                    earlier.known
                );
                let mut missed = file.past.iter().filter(|past| {
                    // <llm-prose>
                    // Switching between different ways of being missing doesn't have to
                    // be reported.
                    // </llm-prose>
                    let was_there = past.truth.is_ok();
                    let is_between = past.from > earlier.ended && past.from <= asked;
                    was_there && is_between && !past.is_hidden
                });
                // <llm-prose>
                // When the file is present, the caller already knows this version. A
                // symlink can briefly point elsewhere without being reported.
                // </llm-prose>
                assert!(
                    earlier.known.is_some() || missed.next().is_none() || is_warned,
                    "a change is missed"
                );
                (earlier.known, is_warned, file.has_gap_since(&earlier))
            }
            (_, _) => {
                let past = (asked.0..=now.0).rev().map(|at| file.truth_at(Moment(at)));
                let seen = past.into_iter().find(|truth| is_state(*truth));
                (seen.expect("the state was there").ok(), false, false)
            }
        };
        file.hidden = file.hidden.filter(|hidden| *hidden > started);
        let dropped_before = file.dropped_before_look;
        let answered = Answered {
            observation,
            started,
            ended: now,
            dropped_before,
            known,
            is_warned,
            look: file.look,
            has_gap,
        };
        file.answers.insert(observation.clock.tick, answered);
    }

    fn check_change(&self, file: &File, earlier: &Answered, observation: &Observation) {
        let is_changed = match observation.change {
            FileChange::Changed => true,
            FileChange::Unchanged => false,
            FileChange::Initial => panic!("the query had a clock"),
        };
        // <llm-prose>
        // F3.
        // </llm-prose>
        if earlier.observation.state != observation.state {
            assert!(is_changed, "{earlier:?} became {observation:?}");
        }
        // <llm-prose>
        // W2.
        // </llm-prose>
        let is_about = |moment: Moment| moment > earlier.started;
        let has_reason = file.past.last().is_some_and(|past| is_about(past.from))
            || file.touched.is_some_and(is_about)
            || self.world.dropped_events() > earlier.dropped_before
            || file.has_gap_since(earlier)
            || earlier.observation.notice == Notice::AtNextCheck;
        assert!(!is_changed || has_reason, "nothing happened since {earlier:?}");
    }

    // <llm-prose>
    /// W1 without a check of the file: if events covered everything, no caller is still
    /// waiting for a change.
    // </llm-prose>
    fn expect_no_late_notice(&self) {
        self.advance(SETTLE + 3 * LOOK_INTERVAL);
        self.expect_nothing_late(|file| file.is_covered && file.hidden.is_none());
        // <llm-prose>
        // From here on, the kernel rather than the look decides coverage. When nobody is
        // waiting, events may not have triggered a look yet.
        // </llm-prose>
        let mut files = self.files.borrow_mut();
        let wanted: Vec<_> = files.iter().map(|file| file.wanted.clone()).collect();
        for (index, file) in files.iter_mut().enumerate() {
            if file.next.is_none() {
                continue;
            }
            let is_covered = self.world.is_covered(file.path);
            let is_past = |change: Option<Moment>| {
                change.is_none_or(|change| change <= file.look_started)
            };
            if is_past(file.touched) && file.hidden.is_none() {
                let path = file.path;
                assert!(is_covered || !file.is_covered, "{path} isn't watched");
                // <llm-prose>
                // Even when this look lacked permission or hit a limit, the kernel can
                // still watch the same object for another file or purpose.
                // </llm-prose>
                let has_other_watch = || {
                    let mut others = wanted.iter().enumerate();
                    file.wanted_one_twice
                        || others.any(|(other, objects)| {
                            other != index && !objects.is_disjoint(&file.wanted)
                        })
                };
                assert!(
                    file.is_covered
                        || !is_covered
                        || file.was_refused && has_other_watch(),
                    "{path} is watched"
                );
            }
            file.is_covered &= is_covered;
        }
    }

    fn expect_nothing_late<F: Fn(&File) -> bool>(&self, applies: F) {
        for file in &*self.files.borrow() {
            let Some(Next { after, settle, .. }) = file.next else { continue };
            let last = &file.answers[&after.tick];
            if settle == Duration::MAX || !applies(file) {
                continue;
            }
            let now = file.truth_at(self.moment.get());
            let path = file.path;
            assert_eq!(
                last.observation.state,
                state_of(now),
                "nobody was told at {path}"
            );
            if file.is_covered && !last.is_warned && !file.has_gap_since(last) {
                assert_eq!(last.known, now.ok(), "nobody was told of a write at {path}");
            }
        }
    }

    fn finish(&self) {
        let check = SimFileQueue(self.world.clone());
        let interval = check.rules().check_interval;
        if interval < NO_CHECKS {
            self.advance(2 * interval + SETTLE + 3 * LOOK_INTERVAL);
            self.expect_nothing_late(|_| true);
        }
        let looks = self.looks.get();
        self.advance(100 * CHECK_INTERVAL);
        let awaited = self.files.borrow().len() as u32;
        let checks = (100 * CHECK_INTERVAL).div_duration_f64(interval) as u32 + 1;
        assert!(self.looks.get() - looks <= awaited * checks, "too many looks");
        let files = self.files.borrow().len();
        for file in 0..files {
            self.step(&Step::Drop(file));
        }
        assert_eq!(self.world.watch_count(), 0, "no watch is left");
        self.world.set_before_call(None);
    }
}

fn state_of(truth: Result<Truth, Errno>) -> TargetState {
    match truth {
        Ok(Truth { stat, .. }) => TargetState::Present { stat },
        Err(error) if error.kind() == ErrnoKind::Gone => TargetState::Missing,
        Err(error) => TargetState::Unknown { error },
    }
}

// --- Random runs ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checks {
    Never,
    Regular,
}

const NAMES: [&str; 8] =
    ["root/a", "root/b", "root/d", "root/d/a", "root/d/b", "root/l", "out/a", "out/d"];
const LINK_TARGETS: [&str; 8] =
    ["a", "b", "d", "d/a", "../out", "/root/d/a", "/out/a", "l"];

#[hegel::composite]
fn changes(tc: &TestCase) -> FileOp {
    let path = || SimPath::from(tc.draw(gs::sampled_from(NAMES.to_vec())));
    let descriptor = || Descriptor(tc.draw(gs::integers::<usize>().max_value(2)));
    let op = match tc.draw(gs::integers::<u8>().max_value(17)) {
        0 | 1 => Op::Create(path()),
        2 => Op::Mkdir(path()),
        3 | 4 => {
            let target = tc.draw(gs::sampled_from(LINK_TARGETS.to_vec()));
            return FileOp::SymlinkTo(path(), target);
        }
        5 => Op::Link(path(), path()),
        6 | 7 => Op::Remove(path()),
        8 | 9 => Op::Rename(path(), path()),
        10 => Op::Exchange(path(), path()),
        11 | 12 => Op::Write(path()),
        13 => Op::WriteKeepingTimes(path()),
        14 => Op::Open(path()),
        15 => Op::WriteOpen(descriptor()),
        16 => Op::Close(descriptor()),
        _ => {
            let modes = vec![0, 0o600, 0o700];
            Op::Chmod(path(), Permissions::new(tc.draw(gs::sampled_from(modes))))
        }
    };
    FileOp::Fs(op)
}

#[hegel::composite]
fn steps(tc: &TestCase, files: usize) -> Step {
    let file = tc.draw(gs::integers::<usize>().max_value(files - 1));
    let time =
        |millis: Vec<u64>| Duration::from_millis(tc.draw(gs::sampled_from(millis)));
    match tc.draw(gs::integers::<u8>().max_value(15)) {
        0..=8 => Step::Change(tc.draw(changes())),
        9 | 10 => {
            let settles = vec![Duration::ZERO, Duration::ZERO, SETTLE, Duration::MAX];
            Step::Next(file, tc.draw(gs::sampled_from(settles)))
        }
        11 => Step::Query(file),
        12 => Step::QueryOld(file, tc.draw(gs::integers::<usize>().max_value(4))),
        13 => Step::Advance(time(vec![1, 60, 200, 3_000])),
        14 => Step::DropNext(file),
        _ => Step::Drop(file),
    }
}

#[hegel::composite]
fn scenarios(tc: &TestCase, system: System, checks: Checks) -> Scenario {
    let count = |min, max| tc.draw(gs::integers::<usize>().min_value(min).max_value(max));
    let paths: Vec<_> =
        (0..count(1, 3)).map(|_| tc.draw(gs::sampled_from(PATHS.to_vec()))).collect();
    let files = paths.len();
    let setup: Vec<_> = (0..count(0, 6)).map(|_| tc.draw(changes())).collect();
    let rounds = (0..count(1, 4)).map(|_| {
        let next = (0..files).map(|file| Step::Next(file, Duration::ZERO));
        let first = (0..count(1, 4)).map(|_| tc.draw(steps(files)));
        let during = (0..count(0, 4)).map(|_| Scheduled {
            after_calls: count(0, 9) as u64,
            step: tc.draw(steps(files)),
        });
        (next.chain(first).collect(), during.collect())
    });
    let rounds = rounds.collect();
    let granularity = Duration::from_millis(4);
    let scenario =
        Scenario { rounds, granularity, ..Scenario::new(system, &paths, &setup) };
    match checks {
        Checks::Never => scenario,
        Checks::Regular => {
            let limits = vec![1, 3, usize::MAX, usize::MAX];
            Scenario {
                check_interval: CHECK_INTERVAL,
                has_remote_dirs: tc.draw(gs::booleans()),
                reports_writes: tc.draw(gs::booleans()),
                queue_limit: tc.draw(gs::sampled_from(limits.clone())),
                watch_limit: tc.draw(gs::sampled_from(limits)),
                ..scenario
            }
        }
    }
}

#[hegel::test(test_cases = cases(20_000))]
fn events_report_changes_without_a_check(tc: TestCase) {
    let system = tc.draw(gs::sampled_from(System::ALL.to_vec()));
    let scenario = tc.draw(scenarios(system, Checks::Never));
    scenario.run(None);
}

#[hegel::test(test_cases = cases(20_000))]
fn a_check_finds_what_events_miss(tc: TestCase) {
    let system = tc.draw(gs::sampled_from(System::ALL.to_vec()));
    let scenario = tc.draw(scenarios(system, Checks::Regular));
    scenario.run(None);
}

// --- All short runs ---

fn setups() -> Vec<Vec<FileOp>> {
    let [a, b, c, d] = ["root/a", "root/b", "root/c", "root/d"].map(SimPath::from);
    let [d_a, out] = ["root/d/a", "out/a"].map(SimPath::from);
    let create = |path: &SimPath| FileOp::Fs(Op::Create(path.clone()));
    let mkdir = |path: &SimPath| FileOp::Fs(Op::Mkdir(path.clone()));
    vec![
        vec![create(&out)],
        vec![create(&a), create(&b)],
        vec![mkdir(&d), create(&d_a), create(&out), create(&b)],
        vec![
            create(&b),
            create(&out),
            FileOp::SymlinkTo(a, "b"),
            FileOp::SymlinkTo(c, "../out/a"),
        ],
    ]
}

fn short_changes() -> Vec<FileOp> {
    let [a, b, c, d] = ["root/a", "root/b", "root/c", "root/d"].map(SimPath::from);
    let [d_a, out] = ["root/d/a", "out/a"].map(SimPath::from);
    let ops = [
        Op::Create(a.clone()),
        Op::Create(d_a.clone()),
        Op::Mkdir(d.clone()),
        Op::Remove(a.clone()),
        Op::Remove(d_a.clone()),
        Op::Rename(b.clone(), a.clone()),
        Op::Rename(c, a.clone()),
        Op::Rename(out, d_a.clone()),
        Op::Rename(d, SimPath::from("out/d")),
        Op::Write(d_a),
        Op::WriteKeepingTimes(a.clone()),
        Op::WriteKeepingTimes(b),
    ];
    let links = ["d/a", "../out/d/a"].map(|to| FileOp::SymlinkTo(a.clone(), to));
    ops.map(FileOp::Fs).into_iter().chain(links).collect()
}

fn run_all_short(system: System, mistake: Option<FileMistake>) {
    run_all_short_with_queue(system, usize::MAX, mistake);
}

fn run_all_short_with_queue(
    system: System,
    queue_limit: usize,
    mistake: Option<FileMistake>,
) {
    let wait = [0, 1].map(|file| Step::Next(file, Duration::ZERO));
    let round = |change: &FileOp, during: Vec<Scheduled>| {
        let change = Step::Change(change.clone());
        (wait.iter().cloned().chain([change]).collect(), during)
    };
    for setup in setups() {
        let scenario = Scenario::new(system, &["/root/a", "/root/d/a"], &setup);
        let scenario = Scenario { queue_limit, ..scenario };
        for first in short_changes() {
            for second in short_changes() {
                for after_calls in 0..MOST_CALLS {
                    let step = Step::Change(second.clone());
                    let change = Scheduled { after_calls, step };
                    // <llm-prose>
                    // With `rest`, events are read during the look rather than after it.
                    // </llm-prose>
                    let step = Step::Advance(LOOK_INTERVAL);
                    let rest = Scheduled { after_calls: 0, step };
                    for during in [vec![change.clone()], vec![change, rest]] {
                        for third in short_changes() {
                            let rounds = vec![
                                round(&first, during.clone()),
                                round(&third, Vec::new()),
                            ];
                            let scenario = Scenario { rounds, ..scenario.clone() };
                            let _explain = Explain { scenario: &scenario, mistake };
                            scenario.run(mistake);
                        }
                    }
                }
            }
        }
    }
}

// <llm-prose>
/// Even two looks that both restart make fewer calls than this.
// </llm-prose>
const MOST_CALLS: u64 = 14;

#[test]
fn all_short_runs_on_linux() {
    run_all_short(System::Linux, None);
}

#[test]
fn all_short_runs_on_macos() {
    run_all_short(System::MacOs, None);
}

#[test]
fn all_short_runs_on_illumos() {
    run_all_short(System::Illumos, None);
}

#[test]
fn all_short_runs_on_windows() {
    run_all_short(System::Windows, None);
}

// --- Single cases ---

const WITH_EVENTS: [System; 3] = [System::Linux, System::MacOs, System::Illumos];

fn change(op: Op) -> Step {
    Step::Change(FileOp::Fs(op))
}

fn missing_name_appears(mistake: Option<FileMistake>) {
    // <llm-prose>
    // The look tries to open the directory on its third call.
    // </llm-prose>
    const CALLS_BEFORE_REMOVAL: u64 = 2;
    let next = Step::Next(0, Duration::ZERO);
    let [d, d_a] = ["root/d", "root/d/a"].map(SimPath::from);
    let setup = [Op::Mkdir(d.clone()), Op::Create(d_a.clone())].map(FileOp::Fs);
    let scenario = Scenario::new(System::MacOs, &["/root/d/a"], &setup);
    for calls_before_return in 0..MOST_CALLS {
        let harness = Harness::new(&scenario, mistake);
        harness.schedule.borrow_mut().extend([
            Scheduled {
                after_calls: CALLS_BEFORE_REMOVAL,
                step: change(Op::Rename(d.clone(), "out/d".into())),
            },
            Scheduled {
                after_calls: calls_before_return,
                step: change(Op::Mkdir(d.clone())),
            },
        ]);
        harness.step(&next);
        harness.step(&change(Op::Remove(d_a.clone())));
        harness.finish_schedule();
        // <llm-prose>
        // The look had to see that the directory was gone, so the next change can't be
        // treated as hidden.
        // </llm-prose>
        harness.files.borrow_mut()[0].hidden = None;
        harness.step(&next);
        harness.step(&change(Op::Create(d_a.clone())));
        harness.expect_no_late_notice();
        harness.finish();
    }
}

fn long_settle(mistake: Option<FileMistake>) {
    let write = Op::Write("root/a".into());
    let setup = [FileOp::Fs(Op::Create("root/a".into()))];
    let settle = 3 * CHECK_INTERVAL / 2;
    let wait = Step::Next(0, settle);
    // <llm-prose>
    // The recent-timestamp rule reports this write once more.
    // </llm-prose>
    let steps = vec![
        wait.clone(),
        change(write),
        Step::Advance(CHECK_INTERVAL + settle + SETTLE),
    ];
    let scenario = Scenario::new(System::Windows, &["/root/a"], &setup);
    let scenario = Scenario {
        check_interval: CHECK_INTERVAL,
        rounds: vec![(steps, Vec::new())],
        ..scenario
    };
    scenario.run(mistake);
}

fn new_file_with_the_same_number(mistake: Option<FileMistake>) {
    let a = SimPath::from("root/a");
    let create = Op::Create(a.clone());
    let setup = [FileOp::Fs(create.clone())];
    let steps =
        vec![Step::Next(0, Duration::ZERO), change(Op::Remove(a)), change(create)];
    let again = vec![Step::Next(0, Duration::ZERO)];
    let rounds = vec![(steps, Vec::new()), (again, Vec::new())];
    let scenario = Scenario::new(System::Illumos, &["/root/a"], &setup);
    Scenario { rounds, ..scenario }.run(mistake);
}

fn missing_file_beside_another(mistake: Option<FileMistake>) {
    let setup = [FileOp::Fs(Op::Create("root/b".into()))];
    let steps = [0, 1].map(|file| Step::Next(file, Duration::ZERO)).to_vec();
    for system in WITH_EVENTS {
        let scenario = Scenario::new(system, &["/root/a", "/root/b"], &setup);
        let rounds = vec![(steps.clone(), Vec::new())];
        Scenario { rounds, ..scenario }.run(mistake);
    }
}

fn clock_from_another_watch(mistake: Option<FileMistake>) {
    let world = FileWorld::new(System::Linux, CaseRule::Sensitive, NANOSECOND, NO_CHECKS);
    let mut watches = FileWatches::new(SimFileQueue(world.clone()));
    watches.set_mistake(mistake);
    let mut ask = |id, since| {
        let key = watches.watch(FilePath::new(b"/a"), FileWatchId(id));
        watches.query(key, since, ());
        let looks = watches.turn(world.now(), usize::MAX, |()| true).looks;
        let look = looks.into_iter().next().expect("a query needs a look");
        let register = |wanted| watches.register(key, wanted, world.now()).is_watched;
        let found = look.plan.look(&mut SimFileSys(world.clone()), register);
        let mut answers = watches.finish_look(key, found, world.now());
        answers.pop().expect("the query is answered").observation
    };
    let earlier = ask(1, None);
    assert_eq!(earlier.change, FileChange::Initial);
    let later = ask(2, Some(earlier.clock));
    let found = (later.change, later.may_have_missed);
    assert_eq!(found, (FileChange::Changed, true), "the clock is from another watch");
}

#[test]
fn a_symlink_can_be_switched_and_switched_back() {
    let to_a = FileOp::SymlinkTo("root/l".into(), "a");
    let to_out = FileOp::SymlinkTo("root/l".into(), "../out");
    let create = FileOp::Fs(Op::Create("root/a".into()));
    let remove = FileOp::Fs(Op::Remove("root/l".into()));
    for link in [to_a, to_out] {
        let setup = [create.clone(), link.clone()];
        let scenario = Scenario::new(System::Linux, &["/root/l"], &setup);
        let steps = vec![
            Step::Query(0),
            Step::Change(remove.clone()),
            Step::Change(link),
            Step::Query(0),
        ];
        Scenario { rounds: vec![(steps, Vec::new())], ..scenario }.run(None);
    }
}

#[test]
fn a_missing_name_can_appear_before_its_directory_is_watched() {
    missing_name_appears(None);
}

#[test]
fn lost_events_count_as_a_change() {
    let a = SimPath::from("root/a");
    let setup = [FileOp::Fs(Op::Create(a.clone()))];
    let steps = vec![
        Step::Next(0, Duration::ZERO),
        // <llm-prose>
        // This fills the only slot in the queue.
        // </llm-prose>
        change(Op::Create("root/b".into())),
        change(Op::WriteKeepingTimes(a)),
    ];
    let scenario = Scenario::new(System::Linux, &["/root/a"], &setup);
    let rounds = vec![(steps, Vec::new())];
    Scenario { queue_limit: 1, rounds, ..scenario }.run(None);
}

// <llm-prose>
// Only one of two callers can watch the file. The other one only gets a watch in the look
// after the write, which leaves the metadata as it was, so nobody can tell it about the write
// (a known limit). A query with an old clock gets `Changed` in the meantime, but the caller
// that waits doesn't hear about that.
// </llm-prose>
#[test]
fn a_query_with_an_old_clock_tells_a_waiting_caller_nothing() {
    let a = SimPath::from("root/a");
    let setup = [FileOp::Fs(Op::Create(a.clone()))];
    let next = [0, 1].map(|file| Step::Next(file, Duration::ZERO)).to_vec();
    let first = [next.clone(), vec![Step::Drop(0)]].concat();
    let second = [next, vec![change(Op::WriteKeepingTimes(a))]].concat();
    let query = Scheduled { after_calls: 0, step: Step::QueryOld(1, 1) };
    let scenario = Scenario::new(System::MacOs, &["/root/a", "/root/a"], &setup);
    let scenario = Scenario {
        granularity: Duration::from_millis(4),
        check_interval: CHECK_INTERVAL,
        queue_limit: 1,
        watch_limit: 1,
        rounds: vec![(first, Vec::new()), (second, vec![query])],
        ..scenario
    };
    scenario.run(None);
}

// <llm-prose>
// `a` is swapped with a symlink to its new name, and then the symlink goes away too. If both
// happen during one look, `a` still leads to the same file in between, but its name needs a
// watch. The caller has to hear about the last change without a check of the file.
// </llm-prose>
#[test]
fn a_symlink_can_come_and_go_during_a_look() {
    let [a, b] = ["root/a", "root/b"].map(SimPath::from);
    let setup = [FileOp::SymlinkTo(b.clone(), "b")];
    let next = Step::Next(0, Duration::ZERO);
    let gone = [Op::Remove(a.clone()), Op::Rename("root/c".into(), a.clone())];
    for system in WITH_EVENTS {
        for gone in &gone {
            for swapped in 0..8 {
                for removed in 0..8 {
                    let first = vec![
                        next.clone(),
                        change(Op::Create("root/c".into())),
                        change(Op::Create(a.clone())),
                    ];
                    let swap = change(Op::Exchange(a.clone(), b.clone()));
                    let during = vec![
                        Scheduled { after_calls: swapped, step: swap },
                        Scheduled { after_calls: removed, step: change(gone.clone()) },
                    ];
                    let second = vec![next.clone(), change(Op::Create(a.clone()))];
                    let scenario = Scenario::new(system, &["/root/a"], &setup);
                    let rounds = vec![(first, during), (second, Vec::new())];
                    Scenario { rounds, ..scenario }.run(None);
                }
            }
        }
    }
}

#[test]
fn a_new_file_can_look_like_the_old_one() {
    let a = SimPath::from("root/a");
    let setup = [FileOp::Fs(Op::Create(a.clone()))];
    let next = Step::Next(0, Duration::ZERO);
    for system in WITH_EVENTS {
        let rounds = vec![
            (vec![next.clone(), change(Op::Write(a.clone()))], Vec::new()),
            // <llm-prose>
            // The new file reuses the old inode number and, within the same second, its
            // timestamps.
            // </llm-prose>
            (
                vec![
                    next.clone(),
                    change(Op::Remove(a.clone())),
                    change(Op::Create(a.clone())),
                ],
                Vec::new(),
            ),
        ];
        let granularity = Duration::from_secs(1);
        let scenario = Scenario::new(system, &["/root/a"], &setup);
        Scenario { granularity, rounds, ..scenario }.run(None);
    }
}

#[test]
fn the_symlink_that_is_there_at_the_end_is_watched() {
    let [a, b] = ["root/a", "root/b"].map(SimPath::from);
    let link = |path: &str, target| FileOp::SymlinkTo(path.into(), target);
    let setup = [
        FileOp::Fs(Op::Create(b)),
        FileOp::Fs(Op::Create("out/a".into())),
        FileOp::SymlinkTo(a.clone(), "b"),
        link("out/1", "b"),
        link("out/2", "b"),
        link("out/3", "../out/a"),
    ];
    let replace = |with: &str| change(Op::Rename(with.into(), a.clone()));
    let next = Step::Next(0, Duration::ZERO);
    for system in WITH_EVENTS {
        for after_calls in 0..MOST_CALLS {
            let during = vec![Scheduled { after_calls, step: replace("out/2") }];
            let rounds = vec![
                (vec![next.clone(), replace("out/1")], during),
                (vec![next.clone(), replace("out/3")], Vec::new()),
            ];
            Scenario { rounds, ..Scenario::new(system, &["/root/a"], &setup) }.run(None);
        }
    }
}

#[test]
fn a_result_says_when_the_next_change_is_noticed() {
    let [a, d] = ["root/a", "root/d"].map(SimPath::from);
    let link = |target| FileOp::SymlinkTo(a.clone(), target);
    let create = FileOp::Fs(Op::Create(a.clone()));
    let mkdir = FileOp::Fs(Op::Mkdir(d.clone()));
    let lock = FileOp::Fs(Op::Chmod(d, Permissions::new(0)));
    let file = FileOp::Fs(Op::Create("root/b".into()));
    let create_again = create.clone();
    let lock_file = FileOp::Fs(Op::Chmod(a.clone(), Permissions::new(0)));
    for (path, setup, notice) in [
        ("/root/a", vec![create.clone()], Notice::EventDriven),
        ("/root/a", vec![], Notice::EventDriven),
        ("/root/a/b", vec![], Notice::EventDriven),
        ("/root/a/b", vec![create.clone()], Notice::EventDriven),
        ("/root/a/..", vec![create.clone()], Notice::EventDriven),
        ("/root/a/", vec![create], Notice::EventDriven),
        ("/root/a", vec![file, link("b")], Notice::EventDriven),
        ("/root/a", vec![link("b")], Notice::AtNextCheck),
        ("/root/a/b", vec![link("b")], Notice::AtNextCheck),
        ("/root/a", vec![link("a")], Notice::AtNextCheck),
        ("/root/d/a", vec![mkdir, lock], Notice::AtNextCheck),
        ("/root/a", vec![create_again, lock_file], Notice::AtNextCheck),
    ] {
        for system in System::ALL {
            let harness = Harness::new(&Scenario::new(system, &[path], &setup), None);
            let expected = match system {
                System::Linux | System::MacOs | System::Illumos => notice,
                System::Windows => Notice::AtNextCheck,
            };
            let files = harness.files.borrow();
            let first =
                files[0].answers.first_key_value().expect("the query is answered").1;
            assert_eq!(
                first.observation.notice, expected,
                "{path} {setup:?} on {system:?}"
            );
        }
    }
}

// <llm-prose>
// `/` has no name that a look could compare with the target.
// </llm-prose>
#[test]
fn on_macos_the_top_directory_is_covered() {
    let harness = Harness::new(&Scenario::new(System::MacOs, &["/"], &[]), None);
    harness.step(&Step::Query(0));
    harness.settle();
    assert_eq!(harness.last_observation().notice, Notice::EventDriven);
}

#[test]
fn a_switched_directory_is_found_by_a_check_or_a_query() {
    let [link, new_link] = ["root/l", "out/l"].map(SimPath::from);
    let setup = [
        FileOp::Fs(Op::Mkdir("root/d".into())),
        FileOp::Fs(Op::Create("root/d/a".into())),
        FileOp::Fs(Op::Create("out/a".into())),
        FileOp::SymlinkTo(link.clone(), "d"),
        FileOp::SymlinkTo(new_link.clone(), "../out"),
    ];
    for system in WITH_EVENTS {
        let scenario = Scenario::new(system, &["/root/l/a"], &setup);
        let scenario = Scenario { check_interval: CHECK_INTERVAL, ..scenario };
        let switched = || {
            let harness = Harness::new(&scenario, None);
            harness.step(&Step::Next(0, Duration::ZERO));
            harness.step(&change(Op::Rename(new_link.clone(), link.clone())));
            harness.advance(CHECK_INTERVAL - LOOK_INTERVAL);
            let old = harness.last_observation();
            assert_eq!(old.notice, Notice::EventDriven, "{system:?}");
            let new = state_of(harness.world.truth("/root/l/a"));
            assert_ne!(old.state, new, "no event has led to a look on {system:?}");
            (harness, new)
        };

        let (harness, new) = switched();
        harness.step(&Step::Query(0));
        harness.settle();
        assert_eq!(harness.last_observation().state, new, "a query looks on {system:?}");

        let (harness, new) = switched();
        harness.advance(LOOK_INTERVAL);
        assert_eq!(harness.last_observation().state, new, "a check looks on {system:?}");
    }
}

#[test]
fn a_system_can_have_no_event_for_a_write() {
    let a = SimPath::from("root/a");
    let setup = [FileOp::Fs(Op::Create(a.clone()))];
    let steps = vec![
        Step::Next(0, Duration::ZERO),
        change(Op::Write(a.clone())),
        // <llm-prose>
        // A check of the file has just seen the write, so its timestamps don't show the
        // next one.
        // </llm-prose>
        Step::Advance(CHECK_INTERVAL),
        Step::Next(0, Duration::ZERO),
        change(Op::Write(a)),
    ];
    let scenario = Scenario::new(System::MacOs, &["/root/a"], &setup);
    let scenario = Scenario {
        check_interval: CHECK_INTERVAL,
        reports_writes: false,
        rounds: vec![(steps, Vec::new())],
        ..scenario
    };
    let harness = Harness::new(&scenario, None);
    let notice = harness.files.borrow()[0]
        .answers
        .first_key_value()
        .map(|(_, first)| first.observation.notice);
    assert_eq!(notice, Some(Notice::AtNextCheck));
    scenario.run(None);
}

#[test]
fn a_target_that_was_gone_is_looked_at_once_more() {
    let file = SimPath::from("out/a");
    let create = Op::Create(file.clone());
    let setup =
        [FileOp::Fs(create.clone()), FileOp::SymlinkTo("root/a".into(), "../out/a")];
    let next = Step::Next(0, Duration::ZERO);
    for system in WITH_EVENTS {
        for (comes_back, has_query) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let harness =
                Harness::new(&Scenario::new(system, &["/root/a"], &setup), None);
            harness.step(&next);
            harness.step(&change(Op::Remove(file.clone())));
            harness.advance(LOOK_INTERVAL / 2);
            if has_query {
                harness.step(&Step::Query(0));
                harness.settle();
            }
            let looks = harness.looks.get();
            harness.step(&next);
            if comes_back {
                harness.step(&change(create.clone()));
            }
            harness.advance(100 * LOOK_INTERVAL);
            let files = harness.files.borrow();
            let last = files[0].answers.last_key_value().expect("there is a result").1;
            let is_there = last.observation.state.stat().is_some();
            assert_eq!(is_there, comes_back, "{system:?}");
            assert_eq!(harness.looks.get(), looks + 1, "{system:?}");
        }
    }
}

#[test]
fn a_busy_file_causes_few_looks() {
    const WRITES: u32 = 1_000;
    let time = Duration::from_secs(1);
    let file = SimPath::from("root/a");
    let setup = [FileOp::Fs(Op::Create(file.clone()))];
    for system in WITH_EVENTS {
        for settle in [Duration::ZERO, NANOSECOND, SETTLE] {
            let harness =
                Harness::new(&Scenario::new(system, &["/root/a"], &setup), None);
            let looks = harness.looks.get();
            for _ in 0..WRITES {
                harness.step(&Step::Next(0, settle));
                harness.step(&change(Op::Write(file.clone())));
                harness.advance(time / WRITES);
            }
            let looks = harness.looks.get() - looks;
            let most = time.div_duration_f64(LOOK_INTERVAL) as u32 + 1;
            assert!(looks <= most, "{looks} looks with {settle:?} on {system:?}");
            harness.finish();
        }
    }
}

#[test]
fn a_write_is_reported_after_one_settle() {
    let settle = 10 * LOOK_INTERVAL;
    let file = SimPath::from("root/a");
    let setup = [Op::Create(file.clone()), Op::Open(file.clone())].map(FileOp::Fs);
    for system in WITH_EVENTS {
        let harness = Harness::new(&Scenario::new(system, &["/root/a"], &setup), None);
        harness.step(&Step::Next(0, settle));
        // <llm-prose>
        // The file stays open, so this generates only a write event.
        // </llm-prose>
        harness.step(&change(Op::WriteOpen(Descriptor(0))));
        harness.advance(settle - NANOSECOND);
        assert_eq!(harness.files.borrow()[0].answers.len(), 1, "too early on {system:?}");
        harness.advance(LOOK_INTERVAL);
        assert_eq!(harness.files.borrow()[0].answers.len(), 2, "too late on {system:?}");
    }
}

#[test]
fn an_endless_settle_leaves_other_waits_alone() {
    let [endless, other] = ["root/a", "root/d/a"].map(SimPath::from);
    let setup = [
        Op::Mkdir("root/d".into()),
        Op::Create(endless.clone()),
        Op::Create(other.clone()),
    ]
    .map(FileOp::Fs);
    let paths = ["/root/a", "/root/d/a"];
    for system in WITH_EVENTS {
        let harness = Harness::new(&Scenario::new(system, &paths, &setup), None);
        harness.step(&Step::Next(0, Duration::MAX));
        harness.step(&Step::Next(1, SETTLE));
        harness.step(&change(Op::Write(endless.clone())));
        harness.step(&change(Op::Write(other.clone())));
        harness.step(&Step::Advance(SETTLE + LOOK_INTERVAL));
        harness.step(&Step::Query(0));
        harness.step(&Step::Advance(LOOK_INTERVAL));
        let files = harness.files.borrow();
        assert!(files[0].next.is_some(), "it still waits on {system:?}");
        assert_eq!(files[1].next, None, "the other file is reported on {system:?}");
    }
}

#[test]
fn a_late_event_for_the_old_target_isnt_about_the_new_one() {
    let [new, link] = ["root/a", "root/l"].map(SimPath::from);
    for system in WITH_EVENTS {
        let setup = [FileOp::SymlinkTo(link.clone(), "../out")];
        let mut scenario = Scenario::new(system, &["/root/l"], &setup);
        scenario.rounds = vec![(
            vec![
                Step::Next(0, Duration::ZERO),
                change(Op::Create(new.clone())),
                change(Op::Rename(new.clone(), link.clone())),
            ],
            vec![
                Scheduled { after_calls: 0, step: change(Op::Create("out/a".into())) },
                Scheduled { after_calls: 20, step: Step::Query(0) },
            ],
        )];
        scenario.run(None);
    }
}

#[test]
fn a_later_change_starts_settle_again() {
    let settle = 10 * LOOK_INTERVAL;
    let [file, new] = ["root/a", "root/b"].map(SimPath::from);
    let setup = [Op::Create(file.clone()), Op::Create(new.clone())].map(FileOp::Fs);
    for system in WITH_EVENTS {
        let harness = Harness::new(&Scenario::new(system, &["/root/a"], &setup), None);
        harness.step(&Step::Next(0, settle));
        harness.step(&change(Op::Write(file.clone())));
        harness.advance(settle / 2);
        harness.step(&change(Op::Rename(new.clone(), file.clone())));
        harness.advance(settle - NANOSECOND);
        assert_eq!(harness.files.borrow()[0].answers.len(), 1, "too early on {system:?}");
        harness.advance(LOOK_INTERVAL);
        assert_eq!(harness.files.borrow()[0].answers.len(), 2, "too late on {system:?}");
    }
}

// <llm-prose>
/// When an event port is full, illumos watches nothing and doesn't report it.
// </llm-prose>
#[test]
fn a_full_port_isnt_trusted() {
    const FILES: usize = 40;
    const CAPACITY: usize = 70;
    let paths: Vec<&'static str> =
        (0..FILES).map(|file| &*format!("/root/{file}").leak()).collect();
    let create = |path: &&str| FileOp::Fs(Op::Create(SimPath::from(&path[1..])));
    let setup: Vec<_> = paths.iter().map(create).collect();
    let scenario = Scenario::new(System::Illumos, &paths, &setup);
    let harness = Harness::new(&Scenario { port_capacity: CAPACITY, ..scenario }, None);
    let mut watched = 0;
    for file in &*harness.files.borrow() {
        let first = file.answers.first_key_value().expect("the query is answered").1;
        let is_covered = first.observation.notice == Notice::EventDriven;
        assert!(!is_covered || harness.world.is_covered(file.path), "{}", file.path);
        watched += u32::from(is_covered);
    }
    assert!(watched > 0, "there is room for some files");
}

#[test]
fn a_query_that_waits_for_its_turn_can_be_given_up() {
    let world = FileWorld::new(System::Linux, CaseRule::Sensitive, NANOSECOND, NO_CHECKS);
    let mut watches = FileWatches::new(SimFileQueue(world.clone()));
    let start = world.now();
    let keys = ["/a", "/b", "/c"]
        .map(|path| watches.watch(FilePath::new(path.as_bytes()), FileWatchId(1)));
    let mut has_left = BTreeSet::new();
    let turn = |watches: &mut FileWatches<_, usize>, has_left: &BTreeSet<usize>| {
        let turn = watches.turn(start, 1, |caller| !has_left.contains(caller));
        turn.looks.into_iter().map(|look| look.key).collect::<Vec<_>>()
    };
    for (caller, key) in keys.iter().enumerate() {
        watches.query(*key, None, caller);
    }
    assert_eq!(turn(&mut watches, &has_left), [keys[0]]);
    has_left.insert(1);
    assert_eq!(turn(&mut watches, &has_left), [keys[2]], "the second caller has left");
    assert_eq!(turn(&mut watches, &has_left), [], "nobody else waits");

    let look = Look {
        state: TargetState::Missing,
        observed: Timestamp { secs: 0, nanos: 0 },
        is_covered: false,
    };
    let answers = watches.finish_look(keys[0], look, start);
    assert_eq!(answers.len(), 1);
    watches.query(keys[0], None, 3);
    watches.query(keys[1], None, 4);
    let first = turn(&mut watches, &has_left);
    assert_eq!(first, [keys[1]], "nobody has looked at this file yet");
}

#[test]
fn a_path_has_one_look_at_a_time_across_all_of_its_watches() {
    let world = FileWorld::new(System::Linux, CaseRule::Sensitive, NANOSECOND, NO_CHECKS);
    let mut watches = FileWatches::new(SimFileQueue(world.clone()));
    let now = world.now();
    let [first, second, other] = ["/a", "/a", "/b"]
        .map(|path| watches.watch(FilePath::new(path.as_bytes()), FileWatchId(1)));
    for key in [first, second, other] {
        watches.query(key, None, ());
    }
    let turn = |watches: &mut FileWatches<_, ()>| {
        let looks = watches.turn(now, usize::MAX, |()| true).looks;
        looks.into_iter().map(|look| look.key).collect::<Vec<_>>()
    };
    assert_eq!(turn(&mut watches), [first, other]);
    watches.unwatch(first);
    assert_eq!(turn(&mut watches), [], "the look goes on without its watch");
    let look = Look {
        state: TargetState::Missing,
        observed: Timestamp { secs: 0, nanos: 0 },
        is_covered: false,
    };
    assert!(watches.finish_look(first, look, now).is_empty(), "nobody waits for it");
    assert_eq!(turn(&mut watches), [second]);
}

#[test]
fn nothing_is_read_if_nobody_waits() {
    for system in System::ALL {
        let harness = Harness::new(&Scenario::new(system, &["/root/a"], &[]), None);
        harness.step(&change(Op::Create("root/b".into())));
        harness.advance(LOOK_INTERVAL);
        let Turn { looks, wakeup, listens } = harness.turn();
        assert_eq!((looks.len(), wakeup, listens), (0, None, false), "{system:?}");
    }
}

#[test]
fn a_busy_directory_causes_few_looks() {
    let time = Duration::from_secs(1);
    let steps = 1_000;
    for system in WITH_EVENTS {
        for (is_wanted, path) in [(false, "/root/a"), (true, "/root/b")] {
            let harness = Harness::new(&Scenario::new(system, &[path], &[]), None);
            harness.step(&Step::Next(0, SETTLE));
            let looks = harness.looks.get();
            for step in 0..steps {
                let b = SimPath::from("root/b");
                let op = if step % 2 == 0 { Op::Create(b) } else { Op::Remove(b) };
                harness.step(&change(op));
                harness.advance(time / steps);
            }
            let looks = harness.looks.get() - looks;
            let most = time.div_duration_f64(LOOK_INTERVAL) as u32 + 1;
            let is_free = system == System::Linux && !is_wanted;
            let most = if is_free { 0 } else { most };
            assert!(looks <= most, "{looks} looks at {path} on {system:?}");
            harness.finish();
        }
    }
}

#[test]
fn checks_dont_start_a_long_settle_again() {
    long_settle(None);
}

#[test]
fn a_new_file_with_the_same_number_gets_a_new_watch() {
    new_file_with_the_same_number(None);
}

#[test]
fn a_missing_file_is_covered_beside_another() {
    missing_file_beside_another(None);
}

#[test]
fn a_clock_from_another_watch_means_changed() {
    clock_from_another_watch(None);
}

// <llm-prose>
/// ZFS announces a removal before the name disappears, so a look can still see and watch
/// the old file in vain. Only the directory event triggers another look.
// </llm-prose>
#[test]
fn a_removal_can_be_announced_early() {
    let a = SimPath::from("root/a");
    let create = FileOp::Fs(Op::Create(a.clone()));
    let next = Step::Next(0, Duration::ZERO);
    let steps = vec![
        next,
        Step::Change(FileOp::AnnounceRemoval(a)),
        Step::Advance(LOOK_INTERVAL),
        Step::Change(FileOp::FinishRemovals),
        Step::Change(create.clone()),
    ];
    let rounds = vec![(steps, Vec::new())];
    let scenario = Scenario::new(System::Illumos, &["/root/a"], &[create]);
    Scenario { rounds, ..scenario }.run(None);
}

// --- Mistakes ---

#[test]
fn the_harness_notices_mistakes() {
    let linux = |mistake| run_all_short(System::Linux, mistake);
    let macos = |mistake| run_all_short(System::MacOs, mistake);
    let windows = |mistake| run_all_short(System::Windows, mistake);
    // <llm-prose>
    // The queue never reaches 1,000 entries, so the limit isn't an excuse.
    // </llm-prose>
    let with_limit = |mistake| run_all_short_with_queue(System::Linux, 1_000, mistake);
    type Run<'a> = &'a dyn Fn(Option<FileMistake>);
    let cases: [(FileMistake, Run<'_>, &str); 14] = [
        (FileMistake::StatsBeforeWatching, &linux, "nobody was told at"),
        (FileMistake::StatsBeforeWatching, &macos, "nobody was told at"),
        (FileMistake::ReleasesFirst, &linux, "nobody was told of a write"),
        (FileMistake::ReleasesFirst, &macos, "nobody was told of a write"),
        (FileMistake::SkipsMissingName, &missing_name_appears, "nobody was told at"),
        (FileMistake::DropsUnawaitedEvents, &linux, "nobody was told at"),
        (FileMistake::IgnoresRunningUses, &linux, "nobody was told at"),
        (FileMistake::CountsOldTarget, &linux, "nothing happened since"),
        (FileMistake::CountsOldTarget, &with_limit, "nothing happened since"),
        (FileMistake::SettlesAfterEachLook, &long_settle, "nobody was told at"),
        (FileMistake::LooksAgain, &windows, "too many looks"),
        (
            FileMistake::AcceptsForeignClocks,
            &clock_from_another_watch,
            "the clock is from another watch",
        ),
        (
            FileMistake::KeepsWatchOfSameId,
            &new_file_with_the_same_number,
            "isn't watched",
        ),
        (FileMistake::DoubtsMissingFiles, &missing_file_beside_another, "is watched"),
    ];
    for (mistake, run, finding) in cases {
        let run = AssertUnwindSafe(|| run(Some(mistake)));
        let Err(panic) = catch_unwind(run) else {
            panic!("{mistake:?} is noticed");
        };
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or(panic.downcast_ref::<&str>().copied())
            .expect("the panic has a message");
        assert!(message.contains(finding), "{mistake:?} is found by: {message}");
    }
}
