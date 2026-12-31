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
    // </llm-prose>
    pub const fn raw(self) -> i32 {
        self.raw
    }
}

impl fmt::Display for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        io::Error::from_raw_os_error(self.raw).fmt(f)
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
    /// Permission was denied. On Windows, this also applies to a directory watchy won't
    /// list because of its reparse point.
    // </llm-prose>
    Denied,
    // <llm-prose>
    /// Any other failure, such as running out of file descriptors.
    // </llm-prose>
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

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
