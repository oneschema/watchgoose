// SPDX-License-Identifier: MPL-2.0

use crate::display::tests::samples::{all_reasons, bytes, group};
use hegel::{
    TestCase,
    generators::{self as gs, Generator},
};
use std::time::Duration;
use watchgoose_types::{
    error::{SystemError, SystemErrorKind},
    paths::PathBytes,
    root_status::{
        CheckStatus, EventLosses, EventProblem, EventSource, EventStatus, FailingTree,
        FirstRead, LastCheck, LossReason, ReadTree, TreeState, WholeTreeReads,
    },
    uncovered::{Refusal, UncoveredExample, UncoveredGroup, UncoveredReason},
    units::{Micros, Millis},
};

#[hegel::composite]
pub fn outside_text(tc: &TestCase) -> String {
    let pieces =
        ["\u{1b}[31m", "\u{1b}]0;title\u{7}", "\u{9b}2J", "\n", "\r", "`", " ", "a"];
    let pieces = gs::vecs(gs::sampled_from(pieces.to_vec())).max_size(4);
    format!("{}{}", tc.draw(pieces).concat(), tc.draw(gs::text().max_size(30)))
}

#[hegel::composite]
pub fn path(tc: &TestCase) -> PathBytes {
    let start = tc.draw(gs::sampled_from(vec!["/", "/home/user/"]));
    let mut path = start.as_bytes().to_vec();
    if tc.draw(gs::booleans()) {
        path.extend(tc.draw(gs::binary().max_size(100)));
    } else {
        path.extend(tc.draw(outside_text()).into_bytes());
    }
    PathBytes(path)
}

#[hegel::composite]
pub fn duration(tc: &TestCase) -> Duration {
    let millis = tc.draw(gs::integers::<u64>());
    Duration::from_millis(millis >> tc.draw(gs::integers::<u32>().max_value(63)))
}

#[hegel::composite]
pub fn count(tc: &TestCase) -> u64 {
    let n = tc.draw(gs::integers::<u64>());
    n >> tc.draw(gs::integers::<u32>().max_value(63))
}

#[hegel::composite]
pub fn millis(tc: &TestCase) -> Millis {
    tc.draw(duration()).into()
}

#[hegel::composite]
pub fn micros(tc: &TestCase) -> Micros {
    tc.draw(duration()).into()
}

#[hegel::composite]
pub fn system_error(tc: &TestCase) -> SystemError {
    SystemError {
        kind: SystemErrorKind::Other,
        code: Some(1),
        message: tc.draw(outside_text()),
    }
}

#[hegel::composite]
pub fn uncovered_group(tc: &TestCase) -> UncoveredGroup {
    let mut reasons = all_reasons();
    let error = tc.draw(system_error());
    reasons.push(UncoveredReason::Refused(Refusal { error, limit: None }));
    reasons.push(UncoveredReason::Other(tc.draw(outside_text())));
    let group = group(tc.draw(gs::sampled_from(reasons)), tc.draw(count()), &[]);
    let example = path().map(|path| UncoveredExample { path });
    UncoveredGroup { examples: tc.draw(gs::vecs(example).max_size(3)), ..group }
}

#[hegel::composite]
pub fn check_status(tc: &TestCase) -> CheckStatus {
    let last = gs::tuples!(millis(), micros())
        .map(|(started_ago_ms, took_us)| LastCheck { started_ago_ms, took_us });
    CheckStatus {
        last: tc.draw(gs::optional(last)),
        next_due_ms: tc.draw(gs::optional(millis())),
        pause_ms: tc.draw(millis()),
    }
}

#[hegel::composite]
pub fn tree(tc: &TestCase) -> TreeState {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => TreeState::Read(ReadTree {
            sync_running_for_ms: tc.draw(gs::optional(millis())),
            lacks_changes: tc.draw(gs::booleans()),
        }),
        1 => TreeState::FirstRead(FirstRead {
            running_for_ms: tc.draw(gs::optional(millis())),
        }),
        _ => TreeState::Failing(FailingTree {
            error: tc.draw(system_error()),
            failing_for_ms: tc.draw(gs::optional(millis())),
        }),
    }
}

#[hegel::composite]
pub fn unreliable_tree(tc: &TestCase) -> TreeState {
    match tc.draw(tree()) {
        TreeState::Read(read) => {
            TreeState::Read(ReadTree { lacks_changes: true, ..read })
        }
        tree @ (TreeState::FirstRead(_) | TreeState::Failing(_)) => tree,
    }
}

#[hegel::composite]
fn loss_reason(tc: &TestCase) -> LossReason {
    match tc.draw(gs::integers::<u8>().max_value(7)) {
        0 => LossReason::TooManyEvents,
        1 => LossReason::TimedOut,
        2 => LossReason::LossUnknown(tc.draw(system_error())),
        3 => LossReason::SystemCall(tc.draw(system_error())),
        4 => LossReason::OutOfMemory,
        5 => LossReason::EventsDropped,
        6 => LossReason::Other(tc.draw(outside_text())),
        _ => LossReason::TooManyPaths,
    }
}

#[hegel::composite]
pub fn events(tc: &TestCase) -> EventStatus {
    let sources = [
        EventSource::Inotify,
        EventSource::FsEvents,
        EventSource::EventPorts,
        EventSource::ReadDirectoryChanges,
        EventSource::Other(tc.draw(outside_text())),
    ];
    let losses = gs::tuples!(count(), millis(), loss_reason()).map(
        |(count, last_ago_ms, last_reason)| EventLosses {
            count,
            last_ago_ms,
            last_reason,
        },
    );
    let problem = match tc.draw(gs::integers::<u8>().max_value(3)) {
        0 => Some(EventProblem::ReadsWholeTree(WholeTreeReads {
            reason: tc.draw(loss_reason()),
            syncs_in_a_row: tc.draw(gs::integers::<u32>()),
        })),
        1 => Some(EventProblem::JournalUnusable(tc.draw(system_error()))),
        2 => Some(EventProblem::Other(tc.draw(outside_text()))),
        _ => None,
    };
    EventStatus {
        source: tc.draw(gs::sampled_from(sources.to_vec())),
        registered: tc.draw(count()),
        received: tc.draw(count()),
        losses: tc.draw(gs::optional(losses)),
        problem,
    }
}

#[hegel::composite]
pub fn printable_path(tc: &TestCase) -> PathBytes {
    let segment = gs::from_regex("/[a-z日 ]{1,30}").fullmatch(true);
    let segments = tc.draw(gs::vecs(segment).min_size(1).max_size(6));
    bytes(&segments.concat())
}
