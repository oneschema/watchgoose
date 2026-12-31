// SPDX-License-Identifier: MPL-2.0

mod daemon;
mod generators;
mod path;
mod root;

use super::samples::{HOME, bytes, options};
use crate::display::{
    page::{Columns, Lead, Options, Page, Text, WriteText},
    printable::Printable,
    theme::{Styles, Symbols},
};
use hegel::{TestCase, generators as gs};
use unicode_width::UnicodeWidthStr;
use watchy_types::paths::PathBytes;

pub fn check_escapes<T>(tc: &TestCase, report: &T, write: WriteText<T>) {
    let symbols = [Symbols::ASCII, Symbols::UNICODE];
    let symbols = tc.draw(gs::sampled_from(symbols.to_vec()));
    let home = bytes(HOME);
    let width = Columns(tc.draw(gs::integers::<usize>().max_value(150)));
    let mut options = Options { symbols, ..options(width, Some(&home)) };
    let mut plain = String::new();
    write(&mut plain, report, &options).expect("a String accepts all writes");
    let control = plain.chars().find(|c| c.is_control() && *c != '\n');
    assert_eq!(control, None, "{plain:?}");
    let trailing = plain.lines().find(|line| line.ends_with(' '));
    assert_eq!(trailing, None, "{plain:?}");

    options.styles = Styles::colored();
    let mut colored = String::new();
    write(&mut colored, report, &options).expect("a String accepts all writes");
    // <llm-prose>
    // Colored output omits backticks, so its lines can wrap in different places.
    // </llm-prose>
    let words = |text: &str| -> Vec<String> {
        let text = text.replace('`', " ");
        text.split_whitespace().map(str::to_owned).collect()
    };
    assert_eq!(words(&without_styles(&colored)).concat(), words(&plain).concat());
}

fn without_styles(colored: &str) -> String {
    let mut parts = colored.split("\u{1b}[");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (codes, rest) = part.split_once('m').expect("a style ends with m");
        assert!(codes.chars().all(|c| c.is_ascii_digit() || c == ';'), "{colored:?}");
        text.push_str(rest);
    }
    text
}

pub fn check_claims<T>(report: &T, write: WriteText<T>) {
    let text = words_of(report, write);
    let claims = [
        "up to date",
        "the system reports changes to it",
        "changes that the system has reported",
        "after the system's report",
    ];
    for claim in claims {
        assert!(!text.contains(claim), "{claim:?} in {text}");
    }
}

pub fn words_of<T>(report: &T, write: WriteText<T>) -> String {
    let options = options(Columns(100), None);
    let mut text = String::new();
    write(&mut text, report, &options).expect("a String accepts all writes");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[hegel::test(test_cases = 1000)]
fn only_a_wide_word_makes_a_line_too_wide(tc: TestCase) {
    let word = gs::from_regex("[a-zé日]{1,30}").fullmatch(true);
    let words = tc.draw(gs::vecs(word).min_size(1).max_size(30));
    let width = tc.draw(gs::integers::<usize>().max_value(60));
    let indent = tc.draw(gs::integers::<usize>().max_value(20));
    let options = options(Columns(width), None);
    let mut out = String::new();
    let text = Text::new().plain(&words.join(" "));
    let written = Page::new(&mut out, &options).line(Lead::indent(indent), &text);
    written.expect("a String accepts all writes");

    let written: Vec<_> = out.split_ascii_whitespace().collect();
    assert_eq!(written, words);
    for line in out.lines() {
        let is_single_word = line == line.trim() && !line.contains(' ');
        assert!(line.width() <= width || is_single_word, "{line:?} in {out}");
        assert_ne!(line, "", "{out}");
    }
}

const NARROWEST: usize = 40;

pub fn check_width<T>(tc: &TestCase, report: &T, path: &PathBytes, write: WriteText<T>) {
    let width = tc.draw(gs::integers::<usize>().min_value(NARROWEST).max_value(100));
    let home = bytes(HOME);
    let options = options(Columns(width), Some(&home));
    let mut out = String::new();
    write(&mut out, report, &options).expect("a String accepts all writes");
    let path = Printable::path(path, Some(&home));
    let is_wide = path.width() + 1 > width;
    for line in out.lines() {
        let has_wide_path = is_wide && line.contains(path.as_str().trim_end());
        let is_command = ["watchy ", "sudo ", "echo "]
            .iter()
            .any(|program| line.trim_start().starts_with(program));
        assert!(
            line.width() <= width || has_wide_path || is_command,
            "{line:?} in {out}"
        );
    }
}
