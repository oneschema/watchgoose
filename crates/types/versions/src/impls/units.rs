// SPDX-License-Identifier: MPL-2.0

use crate::latest::units::{ProcessId, Unsigned};
use std::{fmt, process};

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
