// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "illumos")]
use rustix::fd::{AsRawFd, OwnedFd};
#[cfg(target_os = "macos")]
use rustix::fs::StatFs;
#[cfg(target_os = "illumos")]
use std::{ffi::CString, io, mem::MaybeUninit, os::unix::ffi::OsStrExt, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FsType(String);

impl FsType {
    #[cfg(target_os = "macos")]
    pub(crate) fn from_statfs(raw: &StatFs) -> Self {
        Self::from_padded(&raw.f_fstypename.map(|c| c as u8))
    }

    #[cfg(target_os = "illumos")]
    pub(crate) fn of(path: &Path) -> io::Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut raw = MaybeUninit::<libc::statvfs>::uninit();
        // <llm-prose>
        // SAFETY: `path` stays alive as a NUL-terminated string for the call, and `raw`
        // is valid for writing one `libc::statvfs`.
        // </llm-prose>
        if unsafe { libc::statvfs(path.as_ptr(), raw.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `statvfs` succeeded (returned 0), so `raw` is fully initialized.
        // </llm-prose>
        Ok(Self::from_statvfs(&unsafe { raw.assume_init() }))
    }

    #[cfg(target_os = "illumos")]
    pub(crate) fn of_file(file: &OwnedFd) -> io::Result<Self> {
        let mut raw = MaybeUninit::<libc::statvfs>::uninit();
        // <llm-prose>
        // SAFETY: `file` remains borrowed for the call, keeping its file descriptor open,
        // and `raw` is valid for writing one `libc::statvfs`.
        // </llm-prose>
        if unsafe { libc::fstatvfs(file.as_raw_fd(), raw.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `fstatvfs` succeeded (returned 0), so `raw` is fully initialized.
        // </llm-prose>
        Ok(Self::from_statvfs(&unsafe { raw.assume_init() }))
    }

    #[cfg(target_os = "illumos")]
    fn from_statvfs(raw: &libc::statvfs) -> Self {
        Self::from_padded(&raw.f_basetype.map(|c| c as u8))
    }

    fn from_padded(name: &[u8]) -> Self {
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        Self(String::from_utf8_lossy(name).into_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fs_type(name: &str) -> FsType {
        FsType(name.to_owned())
    }

    #[test]
    fn a_name_ends_at_the_first_zero() {
        for (raw, name) in [
            (&b"zfs\0\0\0"[..], "zfs"),
            (b"zfs\0old", "zfs"),
            (b"lofs", "lofs"),
            (b"\0\0", ""),
            (b"", ""),
        ] {
            assert_eq!(FsType::from_padded(raw), fs_type(name));
        }
    }

    #[cfg(target_os = "illumos")]
    #[test]
    fn the_system_knows_the_type() {
        let root = FsType::of(Path::new("/")).expect("the root is mounted");
        assert_ne!(root, fs_type(""));
        FsType::of(Path::new("/does not exist")).expect_err("there is no such file");
    }
}
