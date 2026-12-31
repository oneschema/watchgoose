// SPDX-License-Identifier: MPL-2.0

use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};
use watchy::view::{Tick, UnixTime};
use watchy_types::{request::WatchId, units::ProcessId};

// <llm-prose>
/// Identifies which watch a clock belongs to. Ticks from different watches aren't
/// comparable, so a clock from another watch treats every file as changed.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Era {
    daemon_started: UnixTime,
    pid: ProcessId,
    watch: WatchId,
}

impl Era {
    pub fn new(daemon_started: SystemTime, watch: WatchId) -> Self {
        let since_epoch = daemon_started.duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = i64::try_from(since_epoch.as_secs());
        Self {
            daemon_started: UnixTime(secs.expect("the time fits in 64 bits")),
            pid: ProcessId::current(),
            watch,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub era: Era,
    pub tick: Tick,
}

// <llm-prose>
/// The PID has to stay in this position because Sapling reads it from here to tell if
/// Watchman restarted.
// </llm-prose>
impl fmt::Display for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Era { daemon_started, pid, watch: WatchId(watch) } = self.era;
        write!(f, "c:{}:{pid}:{}:{}", daemon_started.0, u64::from(watch), self.tick.0)
    }
}
