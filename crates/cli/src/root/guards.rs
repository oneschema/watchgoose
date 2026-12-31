// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! These guards hold the root's mailbox sender instead of the `Root` itself, so they
//! don't keep the view in memory.
// </llm-prose>

use super::{Root, actor::Message, subscriber::SubscriberId};
use tokio::sync::mpsc;

#[derive(Debug)]
pub struct Registration {
    id: SubscriberId,
    messages: mpsc::UnboundedSender<Message>,
}

impl Registration {
    pub(super) fn new(root: &Root) -> Self {
        Self { id: SubscriberId::unique(), messages: root.messages.clone() }
    }

    pub fn id(&self) -> SubscriberId {
        self.id
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Unsubscribe { id: self.id });
    }
}
