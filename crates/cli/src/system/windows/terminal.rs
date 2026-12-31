// SPDX-License-Identifier: MPL-2.0

use crate::display::metadata::OwnerNames;
use std::env;

pub fn terminal_width() -> Option<usize> {
    env::var("COLUMNS").ok()?.parse().ok()
}

pub fn owner_names() -> OwnerNames {
    OwnerNames::new("", "")
}

pub fn device_name(device: u64) -> String {
    format!("{device:x}")
}
