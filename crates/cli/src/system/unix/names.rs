// SPDX-License-Identifier: MPL-2.0

use std::{borrow::Cow, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

pub fn bytes_of(name: &OsStr) -> Cow<'_, [u8]> {
    name.as_bytes().into()
}

pub fn name_from(bytes: &[u8]) -> Option<Cow<'_, OsStr>> {
    Some(OsStr::from_bytes(bytes).into())
}

pub fn shown_path(path: &Path) -> Cow<'_, [u8]> {
    bytes_of(path.as_os_str())
}

pub const HAS_BACKSLASH_SEPARATORS: bool = false;
