// SPDX-License-Identifier: MPL-2.0

use std::{collections::BTreeSet, env, time::Duration};
use watchgoose_core::{
    engine::{Limits, SyncMode},
    errno::Errno,
    path::RelPath,
    store::{Delta, Store, Tick},
};
use watchgoose_sim::{
    check::Checker,
    fs::{CaseRule, EIO, Op},
    path::SimPath,
    platform::SimPlatform,
    world::{Scheduled, SharedWorld, World},
};

pub const EAGAIN: Errno = Errno::from_unix(11);
pub const ENOMEM: Errno = Errno::from_unix(12);
pub const A_DAY: Duration = Duration::from_secs(24 * 3_600);
pub const NANOSECOND: Duration = Duration::from_nanos(1);

// <llm-prose>
/// On illumos, a new association takes 30 seconds to settle.
// </llm-prose>
pub const LONG_ENOUGH_TO_SETTLE: Duration = Duration::from_secs(40);

// <llm-prose>
/// Fails one system call of a sync with `error`. `call` is 1-based.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Fault {
    pub call: u64,
    pub error: Errno,
}

pub fn rel(path: &str) -> RelPath {
    RelPath::new(path.as_bytes()).expect("path is valid")
}

pub fn apply_and_settle(world: &SharedWorld, ops: &[Op]) {
    world.borrow_mut().apply_all(ops);
    world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
}

// <llm-prose>
/// Two rounds settle every association.
// </llm-prose>
pub fn check_and_settle<P: SimPlatform>(
    world: &SharedWorld,
    checker: &mut Checker<P>,
    rounds: usize,
) {
    for _ in 0..rounds {
        checker.expect_round(Vec::new(), SyncMode::Check);
        apply_and_settle(world, &[]);
    }
}

pub fn has_failed_sync(world: &SharedWorld) -> bool {
    world.borrow().log().contains("=== synced Err")
}

pub fn lose_events(world: &SharedWorld) {
    let mut world = world.borrow_mut();
    world.inotify.take_events();
    world.inotify.queue_limit = 0;
    world.fsevents.take_events();
    world.fsevents.queue_limit = 0;
    world.apply(&Op::Create("root/lost".into()));
    world.inotify.queue_limit = usize::MAX;
    world.fsevents.queue_limit = usize::MAX;
}

pub fn swap_for_a_moment(
    at: &str,
    other: &str,
    after: u32,
    back_after: u32,
) -> Vec<Scheduled> {
    let rename = |after, from: &str, to: &str| {
        Scheduled::new(after, Op::Rename(from.into(), to.into()))
    };
    vec![
        rename(after, at, "out/away"),
        rename(0, other, at),
        rename(back_after, at, other),
        rename(0, "out/away", at),
    ]
}

pub fn away_and_back(path: &str, after: u32, back_after: u32) -> Vec<Scheduled> {
    let away = || SimPath::from("out/away");
    vec![
        Scheduled::new(after, Op::Rename(path.into(), away())),
        Scheduled::new(back_after, Op::Rename(away(), path.into())),
    ]
}

pub fn owed_after<P, F, M>(
    platform: F,
    before: &[Op],
    during: &[Op],
    plant_mistake: M,
) -> Result<(), String>
where
    P: SimPlatform,
    F: FnOnce(SharedWorld) -> P,
    M: FnOnce(&mut Checker<P>),
{
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    let files = ["root/a", "root/b"].map(|path| Op::Create(path.into()));
    apply_and_settle(&world, &files);
    let mut checker = Checker::new(&world, platform);
    checker.set_limits(Limits {
        paths_between_events: 1,
        pending_paths: Some(3),
        ..Limits::default()
    });
    check_and_settle(&world, &mut checker, 2);
    world.borrow_mut().apply_all(before);
    world.borrow_mut().fsevents.cookie_overtakes = 1;
    // <llm-prose>
    // The sync finishes well before call 1,000.
    // </llm-prose>
    world.borrow_mut().fail_call(1_000, EIO);
    plant_mistake(&mut checker);
    // <llm-prose>
    // On Linux and macOS, the barrier takes fewer than 7 calls.
    // </llm-prose>
    let delay = |index: usize| if index == 0 { 7 } else { 0 };
    let during = during.iter().enumerate();
    let during = during.map(|(index, op)| Scheduled::new(delay(index), op.clone()));
    checker.faulted_round(during.collect(), SyncMode::Events)
}

pub fn changed_since(store: &Store, before: Tick) -> BTreeSet<RelPath> {
    let deltas = store.since(before).expect("nothing is forgotten");
    deltas.map(|(path, ..)| path).collect()
}

pub fn deleted_since(store: &Store, before: Tick) -> BTreeSet<RelPath> {
    let deltas = store.since(before).expect("nothing is forgotten");
    let deleted = deltas.filter_map(|(path, delta, _)| match delta {
        Delta::Deleted { .. } => Some(path),
        Delta::Present(_) => None,
    });
    deleted.collect()
}

pub fn cases(base: u64) -> u64 {
    match env::var("WATCHGOOSE_TEST_SCALE") {
        Ok(scale) => {
            base * scale.parse::<u64>().expect("WATCHGOOSE_TEST_SCALE is a number")
        }
        Err(_) => base,
    }
}
