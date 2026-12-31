// SPDX-License-Identifier: MPL-2.0

use std::{collections::BTreeSet, env, time::Duration};
use watchy_core::{
    engine::{Limits, SyncMode},
    path::RelPath,
    platform::Platform,
    store::{Store, Tick},
};
use watchy_sim::{
    check::Checker,
    fs::{CaseRule, EIO, Op},
    world::{Scheduled, SharedWorld, World},
};

pub const A_DAY: Duration = Duration::from_secs(24 * 3_600);
pub const NANOSECOND: Duration = Duration::from_nanos(1);

pub const LONG_ENOUGH_TO_SETTLE: Duration = Duration::from_secs(40);

pub fn rel(path: &str) -> RelPath {
    RelPath::new(path.as_bytes()).expect("path is valid")
}

pub fn apply_and_settle(world: &SharedWorld, ops: &[Op]) {
    world.borrow_mut().apply_all(ops);
    world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
}

pub fn check_and_settle<P: Platform>(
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

pub fn owed_after<P, F>(platform: F, before: &[Op], during: &[Op]) -> Result<(), String>
where
    P: Platform,
    F: FnOnce(SharedWorld) -> P,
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
    // <llm-prose>
    // The sync finishes well before call 1,000.
    // </llm-prose>
    world.borrow_mut().fail_call(1_000, EIO);
    // <llm-prose>
    // On Linux, the barrier takes fewer than 7 calls.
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

pub fn cases(base: u64) -> u64 {
    match env::var("WATCHY_TEST_SCALE") {
        Ok(scale) => base * scale.parse::<u64>().expect("WATCHY_TEST_SCALE is a number"),
        Err(_) => base,
    }
}
