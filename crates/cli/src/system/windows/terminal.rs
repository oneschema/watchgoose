// SPDX-License-Identifier: MPL-2.0

use std::env;

pub fn terminal_width() -> Option<usize> {
    env::var("COLUMNS").ok()?.parse().ok()
}
