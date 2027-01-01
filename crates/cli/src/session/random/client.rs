// SPDX-License-Identifier: MPL-2.0

use super::{
    disk::{Difference, Disk, Moment, TreePath},
    listing::Listing,
    steps::{NewSubscription, OnState, StateLabel},
    world::PATIENCE,
};
use crate::{
    caller::Caller,
    events::{EventReceiver, EventSender},
    registry::testing::{TestRoot, block},
    session::{Session, testing},
    utf8::AcceptedStrings,
    value::{Object, Value, object},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

pub(super) struct Client {
    pub(super) session: Session,
    pub(super) events: EventReceiver,
    pub(super) gone: CancellationToken,
    pub(super) subscriptions: BTreeMap<&'static str, Followed>,
}

impl Client {
    pub(super) fn new(test_root: &TestRoot) -> Self {
        let (sender, events) = EventSender::new();
        let mut session = testing::session(test_root, sender);
        let gone = CancellationToken::new();
        session.caller = Caller::client(gone.clone(), AcceptedStrings::OnlyUtf8);
        Self { session, events, gone, subscriptions: BTreeMap::new() }
    }

    pub(super) fn answer(&mut self, request: &Value) -> Vec<Object> {
        let answer = self.session.answer(request);
        let answer = block(async { timeout(PATIENCE, answer).await });
        answer.expect("the answer comes in time").into_messages()
    }

    pub(super) fn subscription_in(&mut self, message: &Object) -> &mut Followed {
        let name = message["subscription"].as_str().expect("a name is text");
        let followed = self.subscriptions.get_mut(name);
        followed.unwrap_or_else(|| panic!("there is no {name} any more: {message:?}"))
    }
}

#[derive(Clone, Debug)]
pub(super) struct Followed {
    pub(super) listing: Listing,
    pub(super) started: Moment,
    pub(super) policies: BTreeMap<StateLabel, OnState>,
    pub(super) defers_vcs: bool,
    pub(super) is_paused: bool,
    wants_directory: bool,
    pub(super) asserted: BTreeSet<StateLabel>,
    pub(super) unheard: VecDeque<Transition>,
    pub(super) is_owed_a_message: bool,
    // <llm-prose>
    /// Whether the daemon must not send any change made during the current `drop` state.
    // </llm-prose>
    pub(super) drops_exactly: bool,
    pub(super) has_late_changes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edge {
    Enter,
    Leave,
    Abandon,
}

impl Edge {
    fn key(self) -> &'static str {
        match self {
            Self::Enter => "state-enter",
            Self::Leave | Self::Abandon => "state-leave",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Transition {
    pub(super) edge: Edge,
    pub(super) state: StateLabel,
    pub(super) metadata: Option<i64>,
    // <llm-prose>
    /// Transitions from the same moment can be announced in any order.
    // </llm-prose>
    pub(super) moment: Moment,
    // <llm-prose>
    /// False when the subscription started at the same moment without `defer` or `drop`
    /// for this state. In that case, the `subscribe` answer doesn't tell us whether the
    /// transition happened first or whether it will be announced.
    // </llm-prose>
    pub(super) is_certain: bool,
}

impl Transition {
    fn message(&self, root: &Path, name: &str) -> Object {
        let mut message = object([
            ("root", Value::path(root)),
            ("subscription", Value::text(name)),
            ("unilateral", Value::Bool(true)),
            (self.edge.key(), Value::text(self.state.name())),
        ]);
        if let Some(metadata) = self.metadata {
            message.insert("metadata".to_owned(), Value::Int(metadata));
        }
        match self.edge {
            Edge::Enter | Edge::Leave => {}
            Edge::Abandon => {
                message.insert("abandoned".to_owned(), Value::Bool(true));
            }
        }
        message
    }
}

impl Followed {
    pub(super) fn new(new: &NewSubscription, listing: Listing, started: Moment) -> Self {
        Self {
            listing,
            started,
            policies: StateLabel::ALL.into_iter().zip(new.on_state).collect(),
            defers_vcs: new.defers_vcs,
            is_paused: false,
            wants_directory: new.wants_directory,
            asserted: BTreeSet::new(),
            unheard: VecDeque::new(),
            is_owed_a_message: false,
            drops_exactly: true,
            has_late_changes: false,
        }
    }

    pub(super) fn does(&self, on_state: OnState, states: &BTreeSet<StateLabel>) -> bool {
        states.iter().any(|state| self.policies[state] == on_state)
    }

    // <llm-prose>
    /// This leaves out source control locks, because the test can't know when the daemon
    /// sees one.
    // </llm-prose>
    pub(super) fn is_holding(&self) -> bool {
        self.is_paused || self.does(OnState::Defer, &self.asserted)
    }

    pub(super) fn policies_in(
        &self,
        states: &BTreeSet<StateLabel>,
    ) -> BTreeSet<StateLabel> {
        let states = states.iter().copied();
        states.filter(|state| self.policies[state] != OnState::SendAnyway).collect()
    }

    pub(super) fn note_changed(
        &mut self,
        difference: &Difference,
        states: &BTreeSet<StateLabel>,
        disk: &Disk,
        now: Moment,
    ) {
        if self.does(OnState::Drop, states) {
            self.listing.note_dropped(difference, now);
            return;
        }
        self.listing.note_changed(difference, disk, now);
        let dir = self.listing.interest.relative_root.as_ref();
        let has_dir = dir.is_none_or(|dir| disk.tree().contains_key(dir));
        let is_in_dir =
            |path: &TreePath| path.parent().as_ref() == dir && !path.is_made();
        self.is_owed_a_message |= self.wants_directory
            && has_dir
            && difference.came_or_went.iter().any(is_in_dir);
    }

    pub(super) fn hear(&mut self, message: &Object, root: &Path) -> Transition {
        let name = message["subscription"].as_str().expect("a name is text");
        let mut received = message.clone();
        received.remove("version");
        assert!(received.remove("clock").is_some(), "it has a clock: {message:?}");
        let next = self.unheard.iter().find(|next| next.is_certain);
        let through = next.map(|next| next.moment);
        let found = self.unheard.iter().position(|next| {
            through.is_none_or(|through| next.moment <= through)
                && next.message(root, name) == received
        });
        let found = found.unwrap_or_else(|| {
            panic!("this is announced next: {:#?}, not {message:?}", self.unheard)
        });
        let transition = self.unheard.remove(found).expect("it was just found");
        let state = transition.state;
        if self.policies[&state] != OnState::SendAnyway {
            let is_news = match transition.edge {
                Edge::Enter => self.asserted.insert(state),
                Edge::Leave | Edge::Abandon => self.asserted.remove(&state),
            };
            assert!(is_news, "each state begins and then ends: {message:?}");
        }
        transition
    }
}
