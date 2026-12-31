// SPDX-License-Identifier: MPL-2.0

use rustix::io::Errno as RawErrno;
use watchy::Errno;

pub fn is_permanent(error: Errno) -> bool {
    [RawErrno::LOOP, RawErrno::STALE].map(RawErrno::raw_os_error).contains(&error.raw())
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
