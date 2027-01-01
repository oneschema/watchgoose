// SPDX-License-Identifier: MPL-2.0

use std::fmt;
use watchgoose_types::units::ProcessId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub client: Client,
    pub pid: Option<ProcessId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Owner,
    OtherUser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(pub u64);

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
