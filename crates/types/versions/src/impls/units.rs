// SPDX-License-Identifier: MPL-2.0

use crate::latest::units::{Micros, Millis, Nanos, ProcessId, Unsigned};
use std::{fmt, process, time::Duration};

// <llm-prose>
// BSER integers are signed, so `i64::MAX` is the largest value a message can hold.
// </llm-prose>
const MAX: u64 = i64::MAX as u64;

macro_rules! durations {
    ($($unit:ident: $to:ident, $from:ident;)*) => {$(
        impl From<Duration> for $unit {
            fn from(duration: Duration) -> Self {
                Self(u64::try_from(duration.$to()).unwrap_or(MAX).min(MAX))
            }
        }

        impl From<$unit> for Duration {
            fn from($unit(number): $unit) -> Self {
                Self::$from(number)
            }
        }
    )*};
}

durations! {
    Millis: as_millis, from_millis;
    Micros: as_micros, from_micros;
    Nanos: as_nanos, from_nanos;
}

impl From<u64> for Unsigned {
    fn from(number: u64) -> Self {
        Self(number.cast_signed())
    }
}

impl From<Unsigned> for u64 {
    fn from(Unsigned(number): Unsigned) -> Self {
        number.cast_unsigned()
    }
}

impl From<usize> for Unsigned {
    fn from(number: usize) -> Self {
        (number as u64).into()
    }
}

impl ProcessId {
    pub fn current() -> Self {
        Self(process::id())
    }
}

impl fmt::Display for ProcessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
