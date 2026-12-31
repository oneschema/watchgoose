// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! These guards hold the root's mailbox sender instead of the `Root` itself, so a client
//! that keeps an asserted state long after the watch ends doesn't keep the view in
//! memory.
// </llm-prose>

use super::{Root, actor::Message, subscriber::SubscriberId};
use crate::{clock::Era, names::StateName, states::StateId};
use std::path::{Path, PathBuf};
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

#[derive(Debug)]
pub struct AssertedState {
    name: StateName,
    root: PathBuf,
    era: Era,
    id: Option<StateId>,
    messages: mpsc::UnboundedSender<Message>,
}

impl AssertedState {
    pub(super) fn new(name: StateName, id: StateId, root: &Root) -> Self {
        Self {
            name,
            root: root.path().to_owned(),
            era: root.era,
            id: Some(id),
            messages: root.messages.clone(),
        }
    }

    pub fn name(&self) -> &StateName {
        &self.name
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_in(&self, root: &Root) -> bool {
        self.era == root.era
    }

    pub fn is_over(&self) -> bool {
        self.messages.is_closed()
    }

    pub(super) fn into_id(mut self) -> StateId {
        self.id.take().expect("only this function takes the ID")
    }
}

impl Drop for AssertedState {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        let _ = self.messages.send(Message::AbandonState { id });
    }
}
