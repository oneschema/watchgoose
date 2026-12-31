// SPDX-License-Identifier: MPL-2.0

use crate::{
    heap,
    names::SubscriptionName,
    root::{RootEvent, SubscriberId},
    value::{Object, Value},
};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use watchy::mailbox::{Inbox, mailbox};

const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;
// <llm-prose>
/// Maximum byte charge for a single event.
///
/// An asserted state's metadata can exceed `MAX_QUEUED_BYTES`, and a client reading its
/// messages must still receive it. Capping one event at half the limit also leaves room
/// for other events.
// </llm-prose>
const MAX_EVENT_BYTES: usize = MAX_QUEUED_BYTES / 2;

// <llm-prose>
/// Disconnects the client if an event doesn't fit. Dropping the event instead would let
/// the client miss changes silently.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct EventSender {
    events: mpsc::UnboundedSender<QueuedEvent>,
    // <llm-prose>
    /// Closed once an event doesn't fit, so no later event is queued after the missing
    /// one.
    // </llm-prose>
    room: Arc<Semaphore>,
    disconnect: CancellationToken,
}

impl EventSender {
    pub fn new() -> (Self, EventReceiver) {
        let (events, received) = mailbox();
        let room = Arc::new(Semaphore::new(MAX_QUEUED_BYTES));
        let sender =
            Self { events, room: room.clone(), disconnect: CancellationToken::new() };
        (sender, EventReceiver { events: received, room, has_been_large: false })
    }

    // <llm-prose>
    /// Never log inside `send`. The logging task calls it to send log lines to clients,
    /// so logging here could produce log lines forever.
    // </llm-prose>
    pub fn send(&self, event: SessionEvent) -> Result<(), SessionClosing> {
        let size = size_of::<SessionEvent>() + event.memory_size();
        let size = size.min(MAX_EVENT_BYTES);
        let size = u32::try_from(size).expect("the size of an event is limited");
        let Ok(room) = self.room.clone().try_acquire_many_owned(size) else {
            self.room.close();
            self.disconnect.cancel();
            return Err(SessionClosing);
        };
        self.events.send(QueuedEvent { event, room }).map_err(|_| SessionClosing)
    }

    pub fn disconnect_token(&self) -> CancellationToken {
        self.disconnect.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionClosing;

#[derive(Debug)]
pub struct EventReceiver {
    events: Inbox<QueuedEvent>,
    room: Arc<Semaphore>,
    has_been_large: bool,
}

impl EventReceiver {
    // <llm-prose>
    /// Cancel-safe: dropping the future doesn't lose an event.
    // </llm-prose>
    pub async fn receive(&mut self) -> Option<SessionEvent> {
        let queued = self.events.recv().await?;
        Some(self.take(queued))
    }

    pub fn len(&self) -> usize {
        self.events.waiting()
    }

    #[cfg(test)]
    pub(crate) fn try_receive(&mut self) -> Option<SessionEvent> {
        let queued = self.events.try_recv()?;
        Some(self.take(queued))
    }

    fn take(&mut self, queued: QueuedEvent) -> SessionEvent {
        self.has_been_large = self.has_been_large();
        let QueuedEvent { event, room } = queued;
        drop(room);
        event
    }

    pub fn has_been_large(&self) -> bool {
        let queued = MAX_QUEUED_BYTES - self.room.available_permits();
        self.has_been_large || queued >= heap::LARGE_LEN
    }

    pub fn has_overflowed(&self) -> bool {
        self.room.is_closed()
    }
}

#[derive(Debug)]
struct QueuedEvent {
    event: SessionEvent,
    room: OwnedSemaphorePermit,
}

#[derive(Debug)]
pub enum SessionEvent {
    Subscription(SubscriptionEvent),
    Log(Object),
}

impl SessionEvent {
    pub fn memory_size(&self) -> usize {
        match self {
            Self::Subscription(event) => event.memory_size(),
            Self::Log(line) => line.values().map(Value::memory_size).sum(),
        }
    }
}

#[derive(Debug)]
pub struct SubscriptionEvent {
    pub name: SubscriptionName,
    pub id: SubscriberId,
    pub event: RootEvent,
}

impl SubscriptionEvent {
    fn memory_size(&self) -> usize {
        match &self.event {
            RootEvent::Settled(_) => 0,
            RootEvent::Cancelled { reason } | RootEvent::Failed { reason } => {
                reason.len()
            }
            RootEvent::State(change) => {
                change.payload.values().map(Value::memory_size).sum()
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        names::StateName,
        states::{StateChange, Transition},
        value::object,
    };
    use watchy::view::Tick;

    fn line(len: usize) -> SessionEvent {
        let text = Value::Text("x".repeat(len));
        SessionEvent::Log(object([("log", text)]))
    }

    #[test]
    fn the_metadata_of_a_state_counts_towards_the_limit() {
        let (sender, _receiver) = EventSender::new();
        let metadata = Value::Text("x".repeat(MAX_EVENT_BYTES));
        let change = Arc::new(StateChange {
            transition: Transition::Enter,
            name: StateName::new("busy").expect("the name is short"),
            tick: Tick(1),
            payload: object([("metadata", metadata)]),
        });
        let send = || {
            sender.send(SessionEvent::Subscription(SubscriptionEvent {
                name: SubscriptionName::new("sub"),
                id: SubscriberId::unique(),
                event: RootEvent::State(change.clone()),
            }))
        };
        assert_eq!([send(), send(), send()], [Ok(()), Ok(()), Err(SessionClosing)]);
    }

    #[test]
    fn a_huge_event_leaves_room_for_others() {
        let (sender, mut receiver) = EventSender::new();
        for len in [0, 2 * MAX_QUEUED_BYTES, 0] {
            assert_eq!(sender.send(line(len)), Ok(()));
        }
        assert!(receiver.has_been_large());
        for _ in 0..3 {
            receiver.try_receive().expect("every event is in the queue");
        }
        assert_eq!(receiver.room.available_permits(), MAX_QUEUED_BYTES);
        assert!(receiver.has_been_large(), "it stays true");
        assert!(!receiver.has_overflowed());
        assert!(!sender.disconnect.is_cancelled());
    }

    #[test]
    fn nothing_is_added_after_an_event_that_didnt_fit() {
        let (sender, mut receiver) = EventSender::new();
        assert_eq!(sender.send(line(MAX_EVENT_BYTES)), Ok(()));
        assert_eq!(sender.send(line(MAX_EVENT_BYTES)), Ok(()));
        assert_eq!(sender.send(line(0)), Err(SessionClosing));
        assert!(receiver.has_overflowed());
        assert!(sender.disconnect.is_cancelled());
        receiver.try_receive().expect("the first event is in the queue");
        assert_eq!(sender.send(line(0)), Err(SessionClosing));
        receiver.try_receive().expect("the second event is in the queue");
        assert!(receiver.try_receive().is_none());
    }
}
