// SPDX-License-Identifier: MPL-2.0

use crate::user_config::UserConfig;
use gander::DirectoryFds;
use std::{path::PathBuf, sync::Arc, time::Duration};
use watchgoose_sys::open_file_limits;

#[derive(Debug)]
pub struct Environment {
    pub config: Arc<UserConfig>,
    // <llm-prose>
    /// Used only on macOS. Because the limit applies to all roots together, each root
    /// gets a clone sharing one count.
    // </llm-prose>
    pub directory_fds: DirectoryFds,
    pub socket: PathBuf,
    pub limits: Limits,
}

impl Environment {
    pub fn new(config: Arc<UserConfig>, socket: PathBuf, limits: Limits) -> Self {
        let directory_fds = config
            .max_open_directories
            .map_or_else(DirectoryFds::automatic, DirectoryFds::at_most);
        // <llm-prose>
        // The library computes the default limit only when watching a root, so we call
        // `fit` here for the daemon to log it at startup.
        // </llm-prose>
        directory_fds.fit(open_file_limits());
        Self { config, directory_fds, socket, limits }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    // <llm-prose>
    /// Maximum time a command keeps looking for its root after the client disconnects. On
    /// a dead network file system, that lookup might never finish.
    // </llm-prose>
    pub abandoned: Duration,
    // <llm-prose>
    /// Maximum concurrent lookups, so lookups blocked on a dead network file system can't
    /// take every thread that syncs need.
    // </llm-prose>
    pub lookups: usize,
    // <llm-prose>
    /// Maximum time an exiting daemon waits for clients to receive their answers.
    // </llm-prose>
    pub close: Duration,
    // <llm-prose>
    /// Ends a root's subscriptions if its syncs fail for this long, so clients don't
    /// assume nothing has changed.
    // </llm-prose>
    pub failing_sync: Duration,
    pub save_retry: Duration,
    // <llm-prose>
    /// How often the daemon verifies that it still owns its socket and lock file.
    // </llm-prose>
    pub own_files: Duration,
    // <llm-prose>
    /// Timeout on daemon exit for the final save and ending watches. If the final save
    /// uses up the limit, the watches still get a fifth of it to end, so the two together
    /// can take up to 1.2 times this long. Deleting a watch also waits this long for the
    /// library.
    // </llm-prose>
    pub unwatch: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            abandoned: Duration::from_secs(1),
            lookups: 128,
            close: Duration::from_secs(3),
            failing_sync: Duration::from_secs(60),
            save_retry: Duration::from_secs(60),
            own_files: Duration::from_secs(60),
            unwatch: Duration::from_secs(5),
        }
    }
}
