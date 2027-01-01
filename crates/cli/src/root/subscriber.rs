// SPDX-License-Identifier: MPL-2.0

use crate::{
    events::{EventSender, SessionEvent, SubscriptionEvent},
    names::SubscriptionName,
    states::StateChange,
    value::Value,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use watchgoose_types::{root_status, units::ProcessId};

// <llm-prose>
/// A client can replace a subscription under the same name while events from the old one
/// are still queued. The session uses this ID to ignore those stale events.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SubscriberId(u64);

impl SubscriberId {
    pub fn unique() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug)]
pub(super) struct Subscriber {
    name: SubscriptionName,
    id: SubscriberId,
    events: EventSender,
    has_unread_settle: Arc<AtomicBool>,
    process: Option<ProcessId>,
    pub(super) info: Value,
}

impl Subscriber {
    pub(super) fn new(
        name: SubscriptionName,
        id: SubscriberId,
        process: Option<ProcessId>,
        info: Value,
        events: EventSender,
    ) -> Self {
        Self { name, id, events, has_unread_settle: Arc::default(), process, info }
    }

    pub(super) fn status(&self) -> root_status::Subscription {
        root_status::Subscription {
            name: self.name.to_string(),
            process_id: self.process,
        }
    }

    fn send(&self, event: RootEvent) {
        let event = SubscriptionEvent { name: self.name.clone(), id: self.id, event };
        let _ = self.events.send(SessionEvent::Subscription(event));
    }

    pub(super) fn announce_settled(&self) {
        if !self.has_unread_settle.swap(true, Ordering::SeqCst) {
            let has_unread_settle = self.has_unread_settle.clone();
            self.send(RootEvent::Settled(Settled { has_unread_settle }));
        }
    }

    pub(super) fn announce_state(&mut self, change: Arc<StateChange>) {
        self.send(RootEvent::State(change));
        // <llm-prose>
        // We allocate a fresh flag so a queued `Settled` doesn't stop `announce_settled`
        // from queueing another one behind this change.
        //
        // For example, when an asserted state that defers changes ends, the session sends
        // no files for a `Settled` queued ahead of it. Only a new `Settled` behind it
        // makes the session send them.
        // </llm-prose>
        self.has_unread_settle = Arc::default();
    }

    pub(super) fn announce_cancelled(&self, reason: &str) {
        self.send(RootEvent::Cancelled { reason: reason.to_owned() });
    }

    pub(super) fn announce_failed(&self, reason: &str) {
        self.send(RootEvent::Failed { reason: reason.to_owned() });
    }
}

#[derive(Clone, Debug)]
pub enum RootEvent {
    // <llm-prose>
    /// Tells the session to check whether the subscription has anything new to send. The
    /// root also sends this without file changes, for example when an asserted state
    /// ends.
    // </llm-prose>
    Settled(Settled),
    State(Arc<StateChange>),
    Cancelled {
        reason: String,
    },
    // <llm-prose>
    /// The subscription is over, but the root is still watched.
    // </llm-prose>
    Failed {
        reason: String,
    },
}

// <llm-prose>
/// Call `acknowledge` _before_ looking for changes. Otherwise, a change could arrive
/// between your query and the call, and the root would send nothing for it.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Settled {
    has_unread_settle: Arc<AtomicBool>,
}

impl Settled {
    pub fn acknowledge(&self) {
        self.has_unread_settle.store(false, Ordering::SeqCst);
    }
}
