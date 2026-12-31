// SPDX-License-Identifier: MPL-2.0

use crate::display::metadata::OwnerNames;
use rustix::{
    fs::{Dev, major, minor},
    termios::tcgetwinsize,
};
use std::{fs, io};

pub fn terminal_width() -> Option<usize> {
    let size = tcgetwinsize(io::stdout()).ok()?;
    (size.ws_col > 0).then_some(size.ws_col.into())
}

pub fn owner_names() -> OwnerNames {
    let read = |path: &str| {
        let bytes = fs::read(path).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    OwnerNames::new(&read("/etc/passwd"), &read("/etc/group"))
}

pub fn device_name(device: u64) -> String {
    #[allow(clippy::unnecessary_cast)]
    let device = device as Dev;
    format!("{}:{}", major(device), minor(device))
}
