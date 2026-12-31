// SPDX-License-Identifier: MPL-2.0

pub mod daemon;

use crate::display::{
    command_line::Shell,
    page::{Columns, Options},
    theme::{Styles, Symbols},
};
use watchy_types::paths::PathBytes;

pub const HOME: &str = "/home/user";

pub fn bytes(path: &str) -> PathBytes {
    PathBytes(path.as_bytes().to_vec())
}

pub fn options(width: Columns, home: Option<&PathBytes>) -> Options<'_> {
    Options {
        styles: Styles::default(),
        symbols: Symbols::ASCII,
        width,
        shell: Shell { socket: None, home },
    }
}
