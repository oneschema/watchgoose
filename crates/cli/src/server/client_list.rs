// SPDX-License-Identifier: MPL-2.0

use crate::value::Value;
use gander::mailbox::{Inbox, ask, mailbox};
use tokio::sync::{mpsc, oneshot};

pub type StatusReply = oneshot::Sender<Vec<Value>>;

#[derive(Clone, Debug)]
pub struct ClientList(mpsc::UnboundedSender<StatusReply>);

impl ClientList {
    pub fn new() -> (Self, Inbox<StatusReply>) {
        let (requests, received) = mailbox();
        (Self(requests), received)
    }

    pub async fn get(&self) -> Vec<Value> {
        ask(&self.0, |reply| reply).await.unwrap_or_default()
    }
}
