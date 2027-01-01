// SPDX-License-Identifier: MPL-2.0

use super::{
    check_claims, check_escapes, check_width,
    generators::{
        check_status, count, events, micros, millis, outside_text, path, printable_path,
        system_error, tree, uncovered_group, unreliable_tree,
    },
};
use crate::display::{
    root_status::write_root_status,
    tests::samples::{
        bytes, group, limit_reached,
        root::{healthy_root, root as root_with, root_config},
    },
};
use hegel::{
    TestCase,
    generators::{self as gs, Generator},
};
use serde_json::json;
use watchgoose_types::{
    paths::PathBytes,
    root_status::{
        FinishedRun, QueryStatus, QueryTimes, RootState, RootStatus, RunOutcome, Signal,
        Subscription, TreeSize, Trigger, TriggerDefinition, TriggerRun, UnreadablePath,
        UnreadablePaths, WatchedRoot,
    },
    uncovered::UncoveredReason,
    units::ProcessId,
};

#[hegel::composite]
pub fn root(tc: &TestCase) -> RootStatus {
    let path = tc.draw(path());
    let state = match tc.draw(gs::integers::<u8>().max_value(9)) {
        2 => RootState::NotWatched,
        0 => RootState::Restoring,
        1 => RootState::Ended(tc.draw(outside_text())),
        _ => RootState::Watched(Box::new(tc.draw(watched_root()))),
    };
    RootStatus { path, state }
}

#[hegel::composite]
fn watched_root(tc: &TestCase) -> WatchedRoot {
    let times = gs::tuples!(micros(), micros())
        .map(|(usual_us, slowest_us)| QueryTimes { usual_us, slowest_us });
    let subscription = gs::tuples!(outside_text(), gs::optional(gs::integers::<u32>()))
        .map(|(name, process)| Subscription { name, process_id: process.map(ProcessId) });
    let unreadable = gs::tuples!(path(), system_error())
        .map(|(path, error)| UnreadablePath { path, error });
    WatchedRoot {
        tree: tc.draw(tree()),
        watched_for_ms: tc.draw(millis()),
        size: TreeSize {
            files: tc.draw(count()),
            directories: tc.draw(count()),
            deleted: tc.draw(count()),
        },
        events: tc.draw(events()),
        queries: QueryStatus {
            count: tc.draw(count()),
            running: tc.draw(count()),
            times: tc.draw(gs::optional(times)),
        },
        checks: tc.draw(check_status()),
        uncovered: tc.draw(gs::vecs(uncovered_group()).max_size(4)),
        unreadable: UnreadablePaths {
            count: tc.draw(count()),
            examples: tc.draw(gs::vecs(unreadable).max_size(3)),
        },
        subscriptions: tc.draw(gs::vecs(subscription).max_size(7)),
        triggers: tc.draw(gs::vecs(trigger()).max_size(7)),
        states: Vec::new(),
        config: root_config(),
        limits: Vec::new(),
    }
}

#[hegel::composite]
fn trigger(tc: &TestCase) -> Trigger {
    let outcomes = vec![
        RunOutcome::Exited(tc.draw(gs::integers::<i32>())),
        RunOutcome::Signalled(Signal { number: 1, name: Some(tc.draw(outside_text())) }),
        RunOutcome::NotStarted(Some(tc.draw(outside_text()))),
        RunOutcome::Replaced,
        RunOutcome::Unknown(tc.draw(system_error())),
        RunOutcome::Other(tc.draw(outside_text())),
    ];
    let pattern = json!(["anyof", ["match", tc.draw(outside_text()), "wholename"]]);
    let expression = vec![pattern, json!(["name", tc.draw(outside_text())])];
    let definition = TriggerDefinition {
        command: tc.draw(gs::vecs(path()).min_size(1).max_size(5)),
        relative_root: tc.draw(gs::optional(path())),
        expression: tc.draw(gs::optional(gs::sampled_from(expression))),
    };
    let started_ago_ms = tc.draw(millis());
    let files = tc.draw(count());
    let last = FinishedRun {
        ended_ago_ms: tc.draw(millis()),
        took_ms: tc.draw(millis()),
        files,
        outcome: tc.draw(gs::sampled_from(outcomes)),
    };
    Trigger {
        name: tc.draw(outside_text()),
        definition: tc.draw(gs::optional(gs::sampled_from(vec![definition]))),
        was_restored: tc.draw(gs::booleans()),
        running: tc.draw(gs::booleans()).then_some(TriggerRun { started_ago_ms, files }),
        last_run: tc.draw(gs::booleans()).then_some(last),
    }
}

#[hegel::composite]
pub fn unreliable_root(tc: &TestCase) -> RootStatus {
    let tree = tc.draw(unreliable_tree());
    root_with(bytes("/root"), WatchedRoot { tree, ..tc.draw(watched_root()) })
}

pub fn root_with_any_numbers(tc: &TestCase, path: &PathBytes) -> RootStatus {
    let mut root = healthy_root();
    root.path = path.clone();
    if let RootState::Watched(watched) = &mut root.state {
        let reasons = [
            limit_reached(),
            UncoveredReason::NoEvents,
            UncoveredReason::SeveralLinks,
            UncoveredReason::MountPoint,
            UncoveredReason::Unregistered,
        ];
        let reasons = gs::vecs(gs::sampled_from(reasons.to_vec())).max_size(3);
        let groups = tc.draw(reasons).into_iter();
        watched.uncovered =
            groups.map(|reason| group(reason, tc.draw(count()), &[])).collect();
        watched.queries.count = tc.draw(count());
        watched.watched_for_ms = tc.draw(millis());
        watched.checks = tc.draw(check_status());
    }
    root
}

#[hegel::test]
fn root_status_has_no_foreign_escapes(tc: TestCase) {
    let status = tc.draw(root());
    check_escapes(&tc, &status, write_root_status);
}

#[hegel::test(test_cases = 1000)]
fn root_status_doesnt_vouch_for_an_unreliable_root(tc: TestCase) {
    let status = tc.draw(unreliable_root());
    check_claims(&status, write_root_status);
}

#[hegel::test]
fn root_status_fits_in_narrow_terminals(tc: TestCase) {
    let path = tc.draw(printable_path());
    let status = root_with_any_numbers(&tc, &path);
    check_width(&tc, &status, &path, write_root_status);
}
