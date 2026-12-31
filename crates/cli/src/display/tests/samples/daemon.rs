// SPDX-License-Identifier: MPL-2.0

use super::bytes;
use watchy_types::paths::PathBytes;

pub fn socket() -> PathBytes {
    bytes("/run/user/1000/watchy/sock")
}
