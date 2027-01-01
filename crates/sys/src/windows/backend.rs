// SPDX-License-Identifier: MPL-2.0

use super::{NativeWindows, RequestMemory};
use crate::root::{EventReach, OpenError, ResolvedRoot};
use watchgoose_core::{directory_fds::DirectoryFds, windows::Windows};

pub type NativePlatform = Windows<NativeWindows>;

#[derive(Debug)]
pub struct Backend {
    pub root: ResolvedRoot,
    pub platform: NativePlatform,
    pub event_sources: Vec<EventSource>,
}

impl Backend {
    pub fn open(
        root: ResolvedRoot,
        reach: EventReach,
        _fds: DirectoryFds,
        memory: &RequestMemory,
    ) -> Result<Self, OpenError> {
        let sys = NativeWindows::new(root.as_path(), reach, memory)?;
        Ok(Self { root, platform: Windows::new(sys), event_sources: Vec::new() })
    }
}

// <llm-prose>
/// This enum is uninhabited because Windows has nothing Tokio can wait on.
// </llm-prose>
#[derive(Clone, Debug)]
pub enum EventSource {}
