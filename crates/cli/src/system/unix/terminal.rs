// SPDX-License-Identifier: MPL-2.0

use rustix::termios::tcgetwinsize;
use std::io;

pub fn terminal_width() -> Option<usize> {
    let size = tcgetwinsize(io::stdout()).ok()?;
    (size.ws_col > 0).then_some(size.ws_col.into())
}
