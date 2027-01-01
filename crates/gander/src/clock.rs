// SPDX-License-Identifier: MPL-2.0

use std::{
    cmp::Ordering,
    fmt,
    hash::{BuildHasher, RandomState},
    str::FromStr,
    time::Instant,
};
use thiserror::Error;
use watchgoose_core::store::Tick;

// <llm-prose>
/// A point in one watched root's history.
///
/// When gander starts watching a directory that it isn't watching yet, it begins a new
/// _watch_ with its own history. If the directory is already watched, `Gander::watch`
/// returns another handle to the same watch, so saved clocks stay valid. Querying with a
/// clock from another watch returns [`Changes::Fresh`], or [`FreshWithoutFiles`] if the
/// query asks for that.
///
/// A clock stays valid for as long as its watch exists. Because a daemon watch can
/// outlive your program, you can save a clock between runs using `to_string` and `parse`.
///
/// Save the directory and filter alongside the clock. If either changes on a later run,
/// query without the clock, or you will miss older files that match only the new
/// directory or filter.
///
/// [`Changes::Fresh`]: crate::Changes::Fresh
/// [`FreshWithoutFiles`]: crate::Changes::FreshWithoutFiles
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Clock {
    pub(crate) watch: WatchId,
    pub(crate) tick: Tick,
}

impl Clock {
    // <llm-prose>
    /// Returns the clock's _tick_, a number that increases as the watch progresses.
    ///
    /// Methods such as [`View::changed_after_tick`] take a tick. Because a tick doesn't
    /// identify its watch and nothing checks it, pass it only to a [`View`] from the same
    /// watch as the clock. [`View::changed_since`] takes the `Clock` itself and checks
    /// the watch for you.
    ///
    /// [`View::changed_after_tick`]: crate::view::View::changed_after_tick
    /// [`View::changed_since`]: crate::view::View::changed_since
    /// [`View`]: crate::view::View
    // </llm-prose>
    pub fn tick(self) -> Tick {
        self.tick
    }
}

// <llm-prose>
/// Orders clocks within one watch from earlier to later.
///
/// Clocks from different watches aren't comparable, so `<` and `>` are both `false` for
/// them.
// </llm-prose>
impl PartialOrd for Clock {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (self.watch == other.watch).then(|| self.tick.cmp(&other.tick))
    }
}

impl fmt::Display for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "c:{:016x}:{}", self.watch.0, self.tick.0)
    }
}

impl FromStr for Clock {
    type Err = InvalidClock;

    fn from_str(text: &str) -> Result<Self, InvalidClock> {
        let invalid = || InvalidClock { text: text.to_owned() };
        // <llm-prose>
        // Watchman has similar clocks such as `c:123:4` (where `123` is a process ID), so
        // we accept only the exact text `to_string` returns.
        // </llm-prose>
        let (watch, tick) = text
            .strip_prefix("c:")
            .and_then(|rest| rest.split_once(':'))
            .ok_or_else(invalid)?;
        let clock = Self {
            watch: WatchId(u64::from_str_radix(watch, 16).map_err(|_| invalid())?),
            tick: Tick(tick.parse().map_err(|_| invalid())?),
        };
        if clock.to_string() == text { Ok(clock) } else { Err(invalid()) }
    }
}

// <llm-prose>
/// Watch IDs are random so a clock from an earlier process can't match a current watch.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct WatchId(pub(crate) u64);

impl WatchId {
    pub(crate) fn random() -> Self {
        Self(RandomState::new().hash_one(Instant::now()))
    }
}

// <llm-prose>
/// Error returned when parsing a [`Clock`] fails.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("`{text}` isn't a clock; use the clock from an earlier result")]
pub struct InvalidClock {
    text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_has_one_text_and_keeps_every_bit() {
        let clock = |watch, tick| Clock { watch: WatchId(watch), tick: Tick(tick) };
        for (clock, text) in [
            (clock(0, 0), "c:0000000000000000:0"),
            (clock(0xab, 1 << 53), "c:00000000000000ab:9007199254740992"),
            (clock(u64::MAX, u64::MAX), "c:ffffffffffffffff:18446744073709551615"),
        ] {
            assert_eq!(clock.to_string(), text);
            assert_eq!(text.parse(), Ok(clock));
        }
        for text in [
            "",
            "c:123:4",
            "c:1798592400:123:1:4",
            "c:00000000000000AB:1",
            "c:+0000000000000ab:1",
            "c:00000000000000ab:+1",
            "c:00000000000000ab:01",
            "c:00000000000000ab:1 ",
            "c:00000000000000ab:18446744073709551616",
        ] {
            let invalid = InvalidClock { text: text.to_owned() };
            assert_eq!(text.parse::<Clock>(), Err(invalid));
        }
    }
}
