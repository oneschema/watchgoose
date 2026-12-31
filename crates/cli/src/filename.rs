// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    system::{HAS_BACKSLASH_SEPARATORS, bytes_of},
};
use std::{borrow::Cow, fmt, path::Path};
use watchy::{InvalidPath, RelPath};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientPath<'a>(Cow<'a, [u8]>);

impl<'a> ClientPath<'a> {
    pub fn new(path: &'a [u8]) -> Self {
        if HAS_BACKSLASH_SEPARATORS {
            Self::with_forward_slashes(path)
        } else {
            Self(Cow::Borrowed(path))
        }
    }

    pub fn with_forward_slashes(path: &'a [u8]) -> Self {
        if !path.contains(&b'\\') {
            return Self(Cow::Borrowed(path));
        }
        let slashes = path.iter().map(|b| if *b == b'\\' { b'/' } else { *b });
        Self(Cow::Owned(slashes.collect()))
    }

    pub fn normalize(&self) -> Result<RelPath, InvalidPath> {
        RelPath::normalize(&self.0)
    }
}

impl fmt::Display for ClientPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        String::from_utf8_lossy(&self.0).fmt(f)
    }
}

pub fn relative_path(root: &Path, path: &Path) -> Result<RelPath, CommandError> {
    let relative = path.strip_prefix(root).expect("the root is above this path");
    let relative = ClientPath::new(&bytes_of(relative.as_os_str())).normalize();
    relative.map_err(|error| {
        CommandError::validation(format!("{} can't be a path: {error}", path.display()))
    })
}
