// SPDX-License-Identifier: MPL-2.0

use crate::{
    names::{CursorName, NameTooLong},
    value::{Object, Value, object},
};
use gander::view::{Tick, UnixTime};
use std::{
    fmt,
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use watchgoose_scm::{InvalidRevision, Revision};
use watchgoose_types::{
    request::WatchId,
    units::{ProcessId, Unsigned},
};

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

    pub fn watch(self) -> WatchId {
        self.watch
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

impl FromStr for Clock {
    type Err = InvalidClock;

    fn from_str(text: &str) -> Result<Self, InvalidClock> {
        let numbers: Vec<u64> = text
            .strip_prefix("c:")
            .ok_or(InvalidClock::Malformed)?
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| InvalidClock::Malformed)?;
        let (start_time, pid, watch, tick) = match numbers.as_slice() {
            [start_time, pid, watch, tick] => (*start_time, *pid, *watch, *tick),
            // <llm-prose>
            // Older Watchman versions (before 2.8.2) used this two-part format, and
            // clients still construct clocks like `c:0:0`.
            // </llm-prose>
            [pid, tick] => (0, *pid, 0, *tick),
            _ => return Err(InvalidClock::Malformed),
        };
        let start_time =
            i64::try_from(start_time).map_err(|_| InvalidClock::Malformed)?;
        let pid = u32::try_from(pid).map_err(|_| InvalidClock::Malformed)?;
        let era = Era {
            daemon_started: UnixTime(start_time),
            pid: ProcessId(pid),
            watch: WatchId(Unsigned::from(watch)),
        };
        Ok(Self { era, tick: Tick(tick) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidClock {
    #[error("invalid clockspec")]
    Malformed,
    #[error(transparent)]
    Name(#[from] NameTooLong),
    #[error(transparent)]
    Revision(#[from] InvalidRevision),
    #[error("saved states aren't supported")]
    SavedState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClockSpec {
    Clock(Clock),
    Timestamp(UnixTime),
    Cursor(CursorName),
    SourceControl(ScmClock),
}

impl ClockSpec {
    pub fn parse(value: &Value) -> Result<Self, InvalidClock> {
        if let Some(entries) = value.as_object() {
            return Self::parse_object(entries);
        }
        if let Some(secs) = value.as_int() {
            return Ok(Self::Timestamp(UnixTime(secs)));
        }
        let text = value.as_str().ok_or(InvalidClock::Malformed)?;
        if text.starts_with("n:") {
            return Ok(Self::Cursor(CursorName::new(text)?));
        }
        text.parse().map(Self::Clock)
    }

    fn parse_object(entries: &Object) -> Result<Self, InvalidClock> {
        let clock = match entries.get("clock") {
            Some(clock) => clock.as_str().ok_or(InvalidClock::Malformed)?.parse()?,
            // <llm-prose>
            // Watchman accepts an object without `clock` even when `scm` isn't present.
            // </llm-prose>
            None => "c:0:0".parse()?,
        };
        Ok(match entries.get("scm") {
            Some(scm) => {
                let base = MergeBase::parse(scm)?;
                Self::SourceControl(ScmClock { clock, base })
            }
            None => Self::Clock(clock),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScmClock {
    pub clock: Clock,
    pub base: MergeBase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeBase {
    pub with: Revision,
    // <llm-prose>
    /// In `since`, this holds the client's merge base if it has one, and answers always
    /// set it. We never pass it to Git, so any text is allowed.
    // </llm-prose>
    pub commit: Option<String>,
}

impl MergeBase {
    fn parse(scm: &Value) -> Result<Self, InvalidClock> {
        let scm = scm.as_object().ok_or(InvalidClock::Malformed)?;
        if scm.contains_key("saved-state") {
            return Err(InvalidClock::SavedState);
        }
        let text = |name: &str| match scm.get(name) {
            None => Ok(None),
            Some(value) => value.as_str().map(Some).ok_or(InvalidClock::Malformed),
        };
        let with = text("mergebase-with")?.ok_or(InvalidClock::Malformed)?;
        let commit = text("mergebase")?.filter(|commit| !commit.is_empty());
        Ok(Self { with: Revision::new(with)?, commit: commit.map(str::to_owned) })
    }
}

impl From<&MergeBase> for Value {
    fn from(base: &MergeBase) -> Self {
        let mut scm = object([("mergebase-with", Self::text(base.with.as_str()))]);
        if let Some(commit) = &base.commit {
            scm.insert("mergebase".to_owned(), Self::text(commit.as_str()));
        }
        Self::Object(scm)
    }
}

pub fn clock_value(clock: Clock, base: Option<&MergeBase>) -> Value {
    let clock = Value::text(clock.to_string());
    match base {
        Some(base) => Value::object([("clock", clock), ("scm", base.into())]),
        None => clock,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn clocks_round_trip() {
        let watch = WatchId(Unsigned::from(u64::MAX));
        let clock = Clock { era: Era::new(SystemTime::now(), watch), tick: Tick(42) };
        assert_eq!(clock.to_string().parse(), Ok(clock));
    }

    #[test]
    fn specs_are_parsed_like_watchman_does() {
        let old_style = Clock {
            era: Era {
                daemon_started: UnixTime(0),
                pid: ProcessId(123),
                watch: WatchId(Unsigned(0)),
            },
            tick: Tick(45),
        };
        let parse = |value: Value| ClockSpec::parse(&value);
        assert_eq!(parse(Value::text("c:123:45")), Ok(ClockSpec::Clock(old_style)));
        assert_eq!(
            parse(Value::object([("clock", Value::text("c:123:45"))])),
            Ok(ClockSpec::Clock(old_style)),
        );
        assert_eq!(parse(Value::Int(9)), Ok(ClockSpec::Timestamp(UnixTime(9))));
        assert_eq!(
            parse(Value::text("n:name")),
            Ok(ClockSpec::Cursor(CursorName::new("n:name").expect("the name is short"))),
        );
        for invalid in ["", "c:", "c:1", "c:1:2:3", "c:1:2:3:4:5", "c:-1:2", "1:2"] {
            assert_eq!(
                parse(Value::text(invalid)),
                Err(InvalidClock::Malformed),
                "{invalid}"
            );
        }
        assert_eq!(parse(Value::Null), Err(InvalidClock::Malformed));
    }
}
