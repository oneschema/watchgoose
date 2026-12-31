// SPDX-License-Identifier: MPL-2.0

use rustix::io::Errno as RawErrno;
use std::io;
use watchy::Errno;

pub fn is_permanent(error: Errno) -> bool {
    [RawErrno::LOOP, RawErrno::STALE].map(RawErrno::raw_os_error).contains(&error.raw())
}

// <llm-prose>
/// `TXTBSY` can clear on its own: it means the executable is still open for writing,
/// perhaps because it is being replaced.
// </llm-prose>
pub fn is_start_retryable(error: &io::Error) -> bool {
    let retryable = [
        RawErrno::AGAIN,
        RawErrno::MFILE,
        RawErrno::NFILE,
        RawErrno::NOMEM,
        RawErrno::TXTBSY,
    ];
    RawErrno::from_io_error(error).is_some_and(|error| retryable.contains(&error))
}

pub fn describe_watch_limit(error: Errno) -> Option<&'static str> {
    if cfg!(target_os = "linux") && error.raw() == RawErrno::NOSPC.raw_os_error() {
        // <llm-prose>
        // Watchman uses these exact words.
        // </llm-prose>
        return Some(
            "The user limit on the total number of inotify watches was reached; increase the \
             fs.inotify.max_user_watches sysctl",
        );
    }
    let is_full =
        cfg!(target_os = "illumos") && error.raw() == RawErrno::AGAIN.raw_os_error();
    is_full.then_some(
        "There are more files than an event port has room for; increase the \
         process.max-port-events resource control",
    )
}
