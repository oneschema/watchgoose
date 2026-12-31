// SPDX-License-Identifier: MPL-2.0

use std::{path::PathBuf, time::Duration};

#[derive(Debug)]
pub struct Environment {
    pub socket: PathBuf,
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    // <llm-prose>
    /// Maximum time an exiting daemon waits for clients to receive their answers.
    // </llm-prose>
    pub close: Duration,
    // <llm-prose>
    /// How often the daemon verifies that it still owns its socket and lock file.
    // </llm-prose>
    pub own_files: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { close: Duration::from_secs(3), own_files: Duration::from_secs(60) }
    }
}
