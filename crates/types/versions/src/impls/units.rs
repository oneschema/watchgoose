// SPDX-License-Identifier: MPL-2.0

use crate::latest::units::ProcessId;
use std::{fmt, process};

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
