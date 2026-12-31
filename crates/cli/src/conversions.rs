// SPDX-License-Identifier: MPL-2.0

use crate::system::shown_path;
use std::path::Path;
use watchy_types::paths::PathBytes;

pub fn path(path: &Path) -> PathBytes {
    PathBytes(shown_path(path).into_owned())
}
