// SPDX-License-Identifier: MPL-2.0

use super::samples::{HOME, bytes, daemon::socket, options};
use crate::display::{
    answers::{StartAnswer, StopAnswer, write_start, write_stop},
    page::{Columns, Options, WriteText},
    theme::{Styles, Symbols},
};
use owo_colors::Style;
use std::path::Path;

pub const WIDTH: Columns = Columns(80);

pub fn check<T>(name: &str, width: Columns, write: WriteText<T>, reports: &[T]) {
    let home = bytes(HOME);
    for (extension, styles) in [("txt", Styles::default()), ("ansi", Styles::colored())] {
        let symbols = Symbols::UNICODE;
        let options = Options { styles, symbols, ..options(width, Some(&home)) };
        let has_colors = options.styles.command != Style::new();
        let text = compare(&format!("{name}.{extension}"), &options, write, reports);
        assert!(!has_colors || !text.contains('`'), "colors replace backticks: {text}");
    }
}

fn compare<T>(
    file: &str,
    options: &Options<'_>,
    write: WriteText<T>,
    reports: &[T],
) -> String {
    let mut text = String::new();
    for (index, report) in reports.iter().enumerate() {
        if index > 0 {
            text.push_str("\n\n");
        }
        write(&mut text, report, options).expect("a String accepts all writes");
    }
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/display/snapshots");
    expectorate::assert_contents(directory.join(file), &text);
    text
}

#[test]
fn start_and_stop() {
    let started =
        [Some(true), Some(false)].map(|is_new| StartAnswer { socket: socket(), is_new });
    check("start", WIDTH, write_start, &started);
    let stopped = [true, false].map(|was_running| StopAnswer { was_running });
    check("stop", WIDTH, write_stop, &stopped);
}
