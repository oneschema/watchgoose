// SPDX-License-Identifier: MPL-2.0

use std::{error::Error, fmt, io};

// <llm-prose>
/// The reason a system call failed.
///
/// Match on `kind()` rather than `raw()`, because error numbers differ across operating
/// systems.
// </llm-prose>
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Errno {
    raw: i32,
    kind: ErrnoKind,
}

impl Errno {
    // <llm-prose>
    /// Creates an `Errno` from a kind and raw error number.
    // </llm-prose>
    pub const fn new(kind: ErrnoKind, raw: i32) -> Self {
        Self { raw, kind }
    }

    // <llm-prose>
    /// Creates an `Errno` from a Unix error number.
    ///
    /// Linux, macOS, and illumos share the same numbers for the errors with their own
    /// `ErrnoKind`.
    // </llm-prose>
    pub const fn from_unix(raw: i32) -> Self {
        const EPERM: i32 = 1;
        const ENOENT: i32 = 2;
        const EACCES: i32 = 13;
        const ENOTDIR: i32 = 20;
        let kind = match raw {
            ENOENT | ENOTDIR => ErrnoKind::Gone,
            EPERM | EACCES => ErrnoKind::Denied,
            _ => ErrnoKind::Other,
        };
        Self { raw, kind }
    }

    pub const fn kind(self) -> ErrnoKind {
        self.kind
    }

    // <llm-prose>
    /// Returns the raw error number.
    ///
    /// On Windows, this is usually a Win32 error number. An NT status without one has
    /// `0x1000_0000` set, and gander's own errors have `0x2000_0000` set.
    // </llm-prose>
    pub const fn raw(self) -> i32 {
        self.raw
    }
}

impl fmt::Display for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match own_error_text(self.raw) {
            Some(text) => f.write_str(text),
            None => io::Error::from_raw_os_error(self.raw).fmt(f),
        }
    }
}

impl fmt::Debug for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Errno({:?}: {self})", self.kind)
    }
}

impl Error for Errno {}

// <llm-prose>
/// Why a path couldn't be read.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrnoKind {
    // <llm-prose>
    /// Nothing is at the path, or a parent component isn't a directory.
    // </llm-prose>
    Gone,
    // <llm-prose>
    /// Permission was denied. On Windows, this also applies to a directory gander won't
    /// list because of its reparse point.
    // </llm-prose>
    Denied,
    // <llm-prose>
    /// The file is being deleted while a program still has it open, which only Windows
    /// reports.
    // </llm-prose>
    Busy,
    // <llm-prose>
    /// Any other failure, such as running out of file descriptors.
    // </llm-prose>
    Other,
}

// --- Errors of gander's own ---
//
// <llm-prose>
// These errors don't come from the operating system, so they set bit 29 (`0x2000_0000`),
// which Win32 reserves for applications.
// </llm-prose>

// <llm-prose>
/// Too many event requests never completed (see "Request buffer lifetime" in
/// `docs/design.md`).
// </llm-prose>
pub const TOO_MANY_LOST_REQUESTS: i32 = 0x2000_0001;
// <llm-prose>
/// A root's completion port received a packet that isn't from the root's own request.
// </llm-prose>
pub const UNKNOWN_PACKET: i32 = 0x2000_0002;
// <llm-prose>
/// A root's watch has ended, and the root must be opened again.
// </llm-prose>
pub const WATCH_ENDED: i32 = 0x2000_0003;
// <llm-prose>
/// The root is on a remote file system.
// </llm-prose>
pub const REMOTE_DIRECTORY: i32 = 0x2000_0004;
// <llm-prose>
/// Reading the volume's change journal didn't advance the position.
// </llm-prose>
pub const JOURNAL_STUCK: i32 = 0x2000_0005;
// <llm-prose>
/// The volume's change journal contains a record gander can't interpret.
// </llm-prose>
pub const UNKNOWN_JOURNAL_RECORD: i32 = 0x2000_0006;
// <llm-prose>
/// An answer from the volume's change journal was shorter than its fields or longer than
/// the buffer.
// </llm-prose>
pub const MALFORMED_JOURNAL_ANSWER: i32 = 0x2000_0007;

fn own_error_text(raw: i32) -> Option<&'static str> {
    match raw {
        TOO_MANY_LOST_REQUESTS => Some(
            "too many requests for file system events never ended, and Windows may \
             still write to their memory, so watchgoose opens no more directories until \
             some of them end or the process restarts",
        ),
        UNKNOWN_PACKET => Some(
            "the directory's completion port had a packet of an unknown request, so \
             its events can't be trusted",
        ),
        WATCH_ENDED => Some("the watch of this directory has ended"),
        REMOTE_DIRECTORY => Some(
            "the directory is on a remote file system, which watchgoose can't watch on \
             Windows",
        ),
        JOURNAL_STUCK => Some(
            "a read of the volume's change journal didn't move ahead, so watchgoose \
             doesn't read it for a while",
        ),
        UNKNOWN_JOURNAL_RECORD => Some(
            "the volume's change journal has a record in a form that watchgoose doesn't \
             know, so watchgoose doesn't read it for a while",
        ),
        MALFORMED_JOURNAL_ANSWER => Some(
            "a response of the volume's change journal had a length that can't be right, \
             so watchgoose doesn't read the journal for a while",
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backends_own_errors_have_their_own_text() {
        let text = |raw| Errno::new(ErrnoKind::Other, raw).to_string();
        assert!(text(TOO_MANY_LOST_REQUESTS).contains("never ended"));
        assert!(text(TOO_MANY_LOST_REQUESTS).contains("restarts"));
        assert!(text(UNKNOWN_PACKET).contains("unknown request"));
        assert!(text(WATCH_ENDED).contains("has ended"));
        assert!(text(REMOTE_DIRECTORY).contains("remote file system"));
        assert!(text(JOURNAL_STUCK).contains("didn't move ahead"));
        assert!(text(UNKNOWN_JOURNAL_RECORD).contains("record in a form"));
        assert!(text(MALFORMED_JOURNAL_ANSWER).contains("can't be right"));
        assert!(!text(2).contains("never ended"));
    }

    #[test]
    fn unix_error_numbers_have_the_kinds_that_the_engine_acts_on() {
        for (number, kind) in [
            (1, ErrnoKind::Denied),
            (2, ErrnoKind::Gone),
            (5, ErrnoKind::Other),
            (13, ErrnoKind::Denied),
            (16, ErrnoKind::Other),
            (20, ErrnoKind::Gone),
            (24, ErrnoKind::Other),
        ] {
            assert_eq!(Errno::from_unix(number), Errno::new(kind, number));
        }
    }
}
