// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use std::{ffi::CString, os::unix::ffi::OsStrExt};
use std::{io, path::Path};

// <llm-prose>
/// Whether names are case-sensitive on a volume or in a query.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseSensitivity {
    Sensitive,
    Insensitive,
}

impl CaseSensitivity {
    // <llm-prose>
    /// Queries macOS for the case sensitivity of the volume containing `path`.
    // </llm-prose>
    #[cfg(target_os = "macos")]
    pub fn of_volume(path: &Path) -> io::Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // <llm-prose>
        // SAFETY: `path` stays alive as a NUL-terminated string for the call, and
        // `pathconf` only reads it.
        // </llm-prose>
        match unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) } {
            0 => Ok(Self::Insensitive),
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(Self::Sensitive),
        }
    }

    // <llm-prose>
    /// Returns the operating system's usual case sensitivity without querying the volume:
    /// `Insensitive` on Windows and `Sensitive` elsewhere.
    ///
    /// Per-directory exceptions, such as case-insensitive directories on Linux or
    /// case-sensitive directories on NTFS, aren't detected.
    // </llm-prose>
    #[cfg(not(target_os = "macos"))]
    pub fn of_volume(_path: &Path) -> io::Result<Self> {
        Ok(if cfg!(windows) { Self::Insensitive } else { Self::Sensitive })
    }
}
