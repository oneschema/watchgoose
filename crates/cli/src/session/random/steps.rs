// SPDX-License-Identifier: MPL-2.0

use super::{
    disk::{Change, Entry, TreePath, changes, paths},
    interest::{Interest, interests},
};
use crate::{
    root::{TestHook, TestHooks},
    value::{Object, Value, object},
};
use hegel::{TestCase, generators as gs};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pick(usize);

impl Pick {
    pub(super) const FIRST: Self = Self(0);

    pub(super) fn exactly(index: usize) -> Self {
        Self(index)
    }

    pub(super) fn of(self, len: usize) -> Option<usize> {
        self.0.checked_rem(len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum StateLabel {
    Build,
    Checkout,
}

impl StateLabel {
    pub(super) const ALL: [Self; 2] = [Self::Build, Self::Checkout];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Checkout => "checkout",
        }
    }

    pub(super) fn options(self, metadata: i64) -> Value {
        Value::object([
            ("name", Value::text(self.name())),
            ("metadata", Value::Int(metadata)),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnState {
    SendAnyway,
    Defer,
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sync {
    Normal,
    Skip,
    AfterSettling,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Generator {
    Path { depth: i64 },
    Glob,
    Suffix,
}

impl Generator {
    pub(super) fn option(self) -> (&'static str, Value) {
        let texts = |texts: &[&str]| {
            Value::Array(texts.iter().copied().map(Value::text).collect())
        };
        match self {
            Self::Path { depth } => {
                let path = [("path", Value::text("d")), ("depth", Value::Int(depth))];
                ("path", Value::Array(vec![Value::object(path)]))
            }
            Self::Glob => ("glob", texts(&["**/*.c", "d/*"])),
            Self::Suffix => ("suffix", texts(&["c"])),
        }
    }

    pub(super) fn picks(self, name: &TreePath, entry: &Entry) -> bool {
        let dir = TreePath::new("d");
        match self {
            Self::Path { depth } => match name.below(&dir) {
                Some(below) => {
                    let depth = usize::try_from(depth);
                    depth.map_or(true, |depth| below.depth() <= depth)
                }
                None => *name == dir && *entry != Entry::Dir,
            },
            Self::Glob => {
                name.basename().ends_with(".c") || name.parent().as_ref() == Some(&dir)
            }
            Self::Suffix => name.basename().ends_with(".c"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Source {
    New(Interest),
    ChangedSince(Interest, Pick),
    Resume(Pick),
}

#[derive(Clone, Debug)]
pub(super) enum Command {
    Query { source: Source, sync: Sync, looks_itself: bool },
    QuerySinceTime(Pick),
    QueryCursor { cursor: &'static str, interest: Interest, sync: Sync },
    QueryChosen { generator: Generator, interest: Interest, since: Option<Pick> },
    QueryCompared { interest: Interest, looks_itself: bool },
    Clock { interest: Interest, sync: Sync },
    Subscribe(NewSubscription),
    Unsubscribe { name: &'static str },
    Flush { only: Option<&'static str> },
    SetPaused { name: &'static str, is_paused: bool },
    EnterState(StateLabel),
    LeaveState(StateLabel),
}

#[derive(Clone, Debug)]
pub(super) struct NewSubscription {
    pub(super) name: &'static str,
    pub(super) source: Source,
    pub(super) on_state: [OnState; 2],
    pub(super) defers_vcs: bool,
    pub(super) wants_directory: bool,
    pub(super) looks_itself: bool,
}

impl NewSubscription {
    pub(super) fn drops(&self) -> BTreeSet<StateLabel> {
        let states = StateLabel::ALL.into_iter().zip(self.on_state);
        let dropped = states.filter(|(_, on_state)| *on_state == OnState::Drop);
        dropped.map(|(state, _)| state).collect()
    }

    pub(super) fn options(&self) -> Object {
        let with = |on_state: OnState| {
            let states = StateLabel::ALL.into_iter().zip(self.on_state);
            let states = states.filter(|(_, other)| *other == on_state);
            let names = states.map(|(state, _)| Value::text(state.name()));
            Value::Array(names.collect())
        };
        object([
            ("defer", with(OnState::Defer)),
            ("drop", with(OnState::Drop)),
            ("defer_vcs", Value::Bool(self.defers_vcs)),
            ("watchgoose_directory_changes", Value::Bool(self.wants_directory)),
        ])
    }
}

#[derive(Clone, Debug)]
pub(super) enum TriggerStep {
    Set { name: &'static str, interest: Interest, fails: bool, is_held: bool },
    SetAgain(Pick),
    Delete(Pick),
    Hold(Pick),
    Release(Pick),
    LetWrite(Pick),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handover {
    Synced,
    BeforeComparison,
    BeforeSearch,
    Searched,
}

impl Handover {
    pub(super) const ALL: [Self; 4] =
        [Self::Synced, Self::BeforeComparison, Self::BeforeSearch, Self::Searched];

    pub(super) fn hook(self, hooks: &mut TestHooks) -> &mut Option<TestHook> {
        match self {
            Self::Synced => &mut hooks.after_sync,
            Self::BeforeComparison => &mut hooks.before_comparison,
            Self::BeforeSearch => &mut hooks.before_search,
            Self::Searched => &mut hooks.after_search,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Interruption {
    Change(Change),
    Rewrite(Pick),
    FailingSync { renamed: Pick, to: TreePath },
    OtherQuery(Command),
}

// <llm-prose>
/// Commands that fail only in their last part and must have no effect.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub(super) enum Batch {
    PauseUnknown,
    PauseWithoutBoolean,
    ResumeUnknown,
    FlushUnknown,
    ReplaceWithInvalid,
}

#[derive(Clone, Debug)]
pub(super) enum Step {
    Change(Change),
    Announce,
    Deliver(Pick),
    Ask(Pick, Command),
    PassState {
        client: Pick,
        state: StateLabel,
        changes: Vec<Change>,
        is_prompt: bool,
        flusher: Option<Pick>,
        is_forgotten: bool,
    },
    Interrupt(Pick, Command, Vec<(Handover, Interruption)>),
    FailHalfway(Pick, TreePath),
    FailBatch(Pick, Batch),
    FailSync(Pick, Command),
    Overlap {
        first: (Pick, Command),
        second: (Pick, Command),
        changes: Vec<Change>,
    },
    HandOver {
        state: StateLabel,
        from: Pick,
        to: Pick,
        changes: Vec<Change>,
    },
    LeaveEarly(Pick, Command, Change),
    Reconnect(Pick),
    Trigger(TriggerStep),
    ForgetDeleted,
    Recrawl,
    LoseEvents,
    WatchAgain(Vec<Change>),
    Check,
}

impl Step {
    pub(super) fn is_trigger(&self) -> bool {
        match self {
            Self::Trigger(_) => true,
            Self::Change(_)
            | Self::Announce
            | Self::Deliver(_)
            | Self::Ask(..)
            | Self::PassState { .. }
            | Self::Interrupt(..)
            | Self::FailHalfway(..)
            | Self::FailBatch(..)
            | Self::FailSync(..)
            | Self::Overlap { .. }
            | Self::HandOver { .. }
            | Self::LeaveEarly(..)
            | Self::Reconnect(_)
            | Self::ForgetDeleted
            | Self::Recrawl
            | Self::LoseEvents
            | Self::WatchAgain(_)
            | Self::Check => false,
        }
    }
}

// <llm-prose>
/// Failing syncs and triggers are kept separate because a trigger's command can't start
/// while a sync is made to fail. After a failed sync, unchanged files can be reported
/// again, so cases with `Neither` check that nothing is sent twice.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    FailingSyncs,
    Triggers,
    Neither,
}

#[hegel::composite]
pub(super) fn troubles(tc: &TestCase) -> Trouble {
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0 => Trouble::Neither,
        1..=3 => Trouble::Triggers,
        _ => Trouble::FailingSyncs,
    }
}

#[hegel::composite]
fn picks(tc: &TestCase) -> Pick {
    Pick(tc.draw(gs::integers::<usize>().max_value(11)))
}

#[hegel::composite]
fn state_labels(tc: &TestCase) -> StateLabel {
    tc.draw(gs::sampled_from(StateLabel::ALL.to_vec()))
}

#[hegel::composite]
fn syncs(tc: &TestCase) -> Sync {
    let syncs = [Sync::Normal, Sync::Normal, Sync::Normal, Sync::Skip];
    let syncs = syncs.into_iter().chain([Sync::Skip, Sync::AfterSettling]);
    tc.draw(gs::sampled_from(syncs.collect::<Vec<_>>()))
}

#[hegel::composite]
fn sources(tc: &TestCase) -> Source {
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0..=2 => Source::New(tc.draw(interests())),
        3..=4 => Source::ChangedSince(tc.draw(interests()), tc.draw(picks())),
        _ => Source::Resume(tc.draw(picks())),
    }
}

#[hegel::composite]
fn subscriptions(tc: &TestCase) -> NewSubscription {
    let on_state = [OnState::SendAnyway, OnState::Defer, OnState::Drop];
    let on_state = || gs::sampled_from(on_state.to_vec());
    NewSubscription {
        name: tc.draw(gs::sampled_from(vec!["s", "t"])),
        source: tc.draw(sources()),
        on_state: [tc.draw(on_state()), tc.draw(on_state())],
        defers_vcs: tc.draw(gs::booleans()),
        wants_directory: tc.draw(gs::weighted_booleans(0.3)),
        looks_itself: tc.draw(gs::weighted_booleans(0.2)),
    }
}

#[hegel::composite]
fn commands(tc: &TestCase) -> Command {
    let names = || gs::sampled_from(vec!["s", "t"]);
    match tc.draw(gs::integers::<u8>().max_value(31)) {
        0..=5 => Command::Query {
            source: tc.draw(sources()),
            sync: tc.draw(syncs()),
            looks_itself: tc.draw(gs::weighted_booleans(0.2)),
        },
        6..=8 => Command::QueryCursor {
            cursor: tc.draw(gs::sampled_from(vec!["n:one", "n:two"])),
            interest: tc.draw(interests()),
            sync: tc.draw(syncs()),
        },
        9 => Command::QuerySinceTime(tc.draw(picks())),
        10 => Command::QueryChosen {
            generator: tc.draw(gs::sampled_from(vec![
                Generator::Path { depth: -1 },
                Generator::Path { depth: 0 },
                Generator::Path { depth: 1 },
                Generator::Glob,
                Generator::Suffix,
            ])),
            interest: tc.draw(interests()),
            since: tc.draw(gs::optional(picks())),
        },
        11 => Command::Clock { interest: tc.draw(interests()), sync: tc.draw(syncs()) },
        12..=17 => Command::Subscribe(tc.draw(subscriptions())),
        18 => Command::Unsubscribe { name: tc.draw(names()) },
        19..=20 => Command::Flush { only: tc.draw(gs::optional(names())) },
        21..=22 => Command::SetPaused {
            name: tc.draw(names()),
            is_paused: tc.draw(gs::booleans()),
        },
        23..=27 => Command::EnterState(tc.draw(state_labels())),
        _ => Command::LeaveState(tc.draw(state_labels())),
    }
}

#[hegel::composite]
fn trigger_steps(tc: &TestCase) -> TriggerStep {
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0..=3 => TriggerStep::Set {
            name: tc.draw(gs::sampled_from(vec!["make", "lint"])),
            interest: tc.draw(interests()),
            fails: tc.draw(gs::weighted_booleans(0.3)),
            is_held: tc.draw(gs::booleans()),
        },
        4 => TriggerStep::SetAgain(tc.draw(picks())),
        5 => TriggerStep::Delete(tc.draw(picks())),
        6 => TriggerStep::Hold(tc.draw(picks())),
        7 => TriggerStep::Release(tc.draw(picks())),
        _ => TriggerStep::LetWrite(tc.draw(picks())),
    }
}

#[hegel::composite]
fn queries(tc: &TestCase) -> Command {
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0..=2 => Command::Query {
            source: tc.draw(sources()),
            sync: tc.draw(syncs()),
            looks_itself: false,
        },
        3..=5 => Command::QueryCursor {
            cursor: tc.draw(gs::sampled_from(vec!["n:one", "n:two"])),
            interest: tc.draw(interests()),
            sync: Sync::Normal,
        },
        _ => Command::QueryCompared {
            interest: tc.draw(interests()),
            looks_itself: tc.draw(gs::booleans()),
        },
    }
}

#[hegel::composite]
fn searches(tc: &TestCase) -> Command {
    match tc.draw(gs::integers::<u8>().max_value(15)) {
        0..=10 => tc.draw(queries()),
        11..=14 => Command::Flush { only: None },
        _ => tc.draw(commands()),
    }
}

#[hegel::composite]
fn handovers(tc: &TestCase) -> Handover {
    let handovers = [Handover::Synced; 3].into_iter();
    tc.draw(gs::sampled_from(handovers.chain(Handover::ALL).collect::<Vec<_>>()))
}

#[hegel::composite]
fn failing_syncs(tc: &TestCase) -> Interruption {
    Interruption::FailingSync { renamed: tc.draw(picks()), to: tc.draw(paths()) }
}

#[hegel::composite]
fn interrupts(tc: &TestCase) -> Step {
    let mut command = tc.draw(searches());
    let interruptions = match tc.draw(gs::integers::<u8>().max_value(11)) {
        0..=4 => vec![(tc.draw(handovers()), tc.draw(failing_syncs()))],
        5..=6 => {
            vec![(tc.draw(handovers()), Interruption::Change(tc.draw(changes())))]
        }
        7..=9 => {
            let other = if let Command::QueryCursor { .. } = &command {
                command.clone()
            } else {
                tc.draw(queries())
            };
            // <llm-prose>
            // Only one comparison runs at a time, so another client asking for one during
            // `BeforeComparison` would wait forever.
            // </llm-prose>
            let handovers = [Handover::Synced, Handover::Synced].into_iter();
            let handovers = handovers.chain([Handover::BeforeSearch, Handover::Searched]);
            let handover = tc.draw(gs::sampled_from(handovers.collect::<Vec<_>>()));
            vec![(handover, Interruption::OtherQuery(other))]
        }
        // <llm-prose>
        // The `Rewrite` forces a file-reading query to sync and search again.
        // </llm-prose>
        _ => {
            let source = Source::New(Interest::everything());
            command = Command::Query { source, sync: Sync::Normal, looks_itself: false };
            vec![
                (Handover::Searched, Interruption::Rewrite(tc.draw(picks()))),
                (tc.draw(handovers()), tc.draw(failing_syncs())),
            ]
        }
    };
    Step::Interrupt(tc.draw(picks()), command, interruptions)
}

#[hegel::composite]
fn batches(tc: &TestCase) -> Batch {
    tc.draw(gs::sampled_from(vec![
        Batch::PauseUnknown,
        Batch::PauseWithoutBoolean,
        Batch::ResumeUnknown,
        Batch::FlushUnknown,
        Batch::ReplaceWithInvalid,
    ]))
}

#[hegel::composite]
pub(super) fn first_steps(tc: &TestCase) -> Step {
    let source = Source::New(tc.draw(interests()));
    let new = NewSubscription { source, ..tc.draw(subscriptions()) };
    Step::Ask(tc.draw(picks()), Command::Subscribe(new))
}

#[hegel::composite]
pub(super) fn steps(tc: &TestCase) -> Step {
    let few_changes = || gs::vecs(changes()).max_size(3);
    match tc.draw(gs::integers::<u8>().max_value(99)) {
        0..=19 => Step::Change(tc.draw(changes())),
        20..=24 => tc.draw(interrupts()),
        25..=26 => Step::FailHalfway(tc.draw(picks()), tc.draw(paths())),
        27 => Step::FailBatch(tc.draw(picks()), tc.draw(batches())),
        28..=35 => Step::Announce,
        36..=43 => Step::Deliver(tc.draw(picks())),
        44..=67 => Step::Ask(tc.draw(picks()), tc.draw(commands())),
        68..=72 => Step::PassState {
            client: tc.draw(picks()),
            state: tc.draw(state_labels()),
            changes: tc.draw(few_changes()),
            is_prompt: tc.draw(gs::booleans()),
            flusher: tc.draw(gs::optional(picks())),
            is_forgotten: tc.draw(gs::weighted_booleans(0.2)),
        },
        73..=77 | 97 => tc.draw(interrupts()),
        78 => Step::FailSync(tc.draw(picks()), tc.draw(commands())),
        79 => Step::HandOver {
            state: tc.draw(state_labels()),
            from: tc.draw(picks()),
            to: tc.draw(picks()),
            changes: tc.draw(few_changes()),
        },
        80..=81 => Step::Overlap {
            first: (tc.draw(picks()), tc.draw(commands())),
            second: (tc.draw(picks()), tc.draw(commands())),
            changes: tc.draw(few_changes()),
        },
        82..=83 => {
            Step::LeaveEarly(tc.draw(picks()), tc.draw(commands()), tc.draw(changes()))
        }
        84 => Step::Reconnect(tc.draw(picks())),
        85..=89 => Step::Trigger(tc.draw(trigger_steps())),
        90..=93 => Step::ForgetDeleted,
        94 => Step::Recrawl,
        95 => Step::WatchAgain(tc.draw(few_changes())),
        // <llm-prose>
        // Filling the kernel's queue is slow, so this step is rarer.
        // </llm-prose>
        96 if tc.draw(gs::weighted_booleans(0.2)) => Step::LoseEvents,
        _ => Step::Check,
    }
}
