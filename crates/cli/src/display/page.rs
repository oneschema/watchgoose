// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::Shell,
    printable::Printable,
    theme::{Level, Styles, Symbols},
    time::Clock,
};
use owo_colors::{OwoColorize, Style};
use std::fmt;
use unicode_width::UnicodeWidthStr;
use watchy_types::paths::PathBytes;

const WIDEST: Columns = Columns(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Columns(pub usize);

#[derive(Clone, Debug)]
pub struct Options<'a> {
    pub styles: Styles,
    pub symbols: Symbols,
    pub width: Columns,
    pub shell: Shell<'a>,
    pub clock: Clock,
}

pub type WriteText<T> = fn(&mut dyn fmt::Write, &T, &Options<'_>) -> fmt::Result;

pub struct Page<'a> {
    out: &'a mut dyn fmt::Write,
    options: &'a Options<'a>,
}

impl<'a> Page<'a> {
    pub fn new(out: &'a mut dyn fmt::Write, options: &'a Options<'a>) -> Self {
        Self { out, options }
    }

    pub fn width(&self) -> Columns {
        self.options.width.min(WIDEST)
    }

    pub fn styles(&self) -> &'a Styles {
        &self.options.styles
    }

    pub fn path(&self, path: &PathBytes) -> Printable {
        Printable::path(path, self.options.shell.home)
    }

    // <llm-prose>
    /// Wraps `text` after `lead`, indenting continuation lines to where `text` starts.
    ///
    /// A word that doesn't fit at that indent shifts left, and a word wider than the
    /// terminal stays intact so users can copy it.
    // </llm-prose>
    pub fn line(&mut self, lead: Lead, text: &Text) -> fmt::Result {
        let Columns(max) = self.width();
        let separator = self.options.symbols.separator;
        let hang = lead.0.width();
        let start_line = |word_width: usize| {
            let mut line = Line::default();
            line.space(hang.min(max.saturating_sub(word_width)));
            line
        };
        let mut line = lead.0;
        let mut has_text = false;
        for (index, word) in text.words.iter().enumerate() {
            let width = word.width();
            let gap = match word.join {
                _ if !has_text => "",
                Join::Space => " ",
                Join::Separator => separator,
            };
            if !has_text && line.is_blank() {
                line = start_line(width);
            }
            let end = line.width() + gap.width() + width;
            let breaks = if has_text {
                let phrase = text.phrase_width(index);
                let phrase_fits_later = phrase <= max.saturating_sub(hang);
                let phrase_end = line.width() + gap.width() + phrase;
                end > max
                    || (word.join == Join::Separator
                        && phrase_fits_later
                        && phrase_end > max)
            } else {
                end > max && width <= max
            };
            if breaks {
                self.write(line)?;
                line = start_line(width);
            } else {
                let style = line.style_before(word);
                line.push(Part { style, text: Printable::new(gap) });
            }
            for part in &word.parts {
                line.push(part.clone());
            }
            has_text = true;
        }
        self.write(line)
    }

    pub fn marked(&self, indent: usize, level: Level) -> Lead {
        let symbol = self.options.symbols.level(level);
        Lead::indent(indent).then(self.styles().level(level), symbol).space(1)
    }

    fn write(&mut self, line: Line) -> fmt::Result {
        let mut spaces = 0;
        for Part { style, text } in line.0 {
            let trimmed = text.as_str().trim_end_matches(' ');
            if !trimmed.is_empty() {
                write!(self.out, "{:spaces$}{}", "", trimmed.style(style))?;
                spaces = 0;
            }
            spaces += text.as_str().len() - trimmed.len();
        }
        self.out.write_char('\n')
    }
}

#[derive(Clone, Debug)]
pub struct Lead(Line);

impl Lead {
    pub fn indent(columns: usize) -> Self {
        Self(Line::default()).space(columns)
    }

    pub fn then(mut self, style: Style, text: &str) -> Self {
        self.0.push(Part { style, text: Printable::new(text) });
        self
    }

    pub fn space(mut self, columns: usize) -> Self {
        self.0.space(columns);
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Text {
    words: Vec<Word>,
    after_separator: bool,
}

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn plain(self, text: &str) -> Self {
        self.words(Style::new(), text)
    }

    pub fn words(mut self, style: Style, text: &str) -> Self {
        for word in text.split_ascii_whitespace() {
            self = self.word(style, Printable::new(word));
        }
        self
    }

    // <llm-prose>
    /// Appends `text` without wrapping inside it, even if it has spaces.
    // </llm-prose>
    pub fn word(mut self, style: Style, text: Printable) -> Self {
        let join = if self.after_separator { Join::Separator } else { Join::Space };
        self.words.push(Word { join, parts: vec![Part { style, text }] });
        self.after_separator = false;
        self
    }

    fn phrase_width(&self, start: usize) -> usize {
        let rest = self.words[start + 1..].iter();
        let same_phrase = rest.take_while(|word| word.join == Join::Space);
        same_phrase.fold(self.words[start].width(), |sum, word| sum + 1 + word.width())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    Space,
    Separator,
}

#[derive(Clone, Debug)]
struct Word {
    join: Join,
    parts: Vec<Part>,
}

impl Word {
    fn width(&self) -> usize {
        self.parts.iter().map(|part| part.text.width()).sum()
    }
}

#[derive(Clone, Debug)]
struct Part {
    style: Style,
    text: Printable,
}

#[derive(Clone, Debug, Default)]
struct Line(Vec<Part>);

impl Line {
    fn push(&mut self, part: Part) {
        match self.0.last_mut() {
            Some(last) if last.style == part.style => last.text.append(&part.text),
            Some(_) | None => self.0.push(part),
        }
    }

    fn style_before(&self, word: &Word) -> Style {
        match (self.0.last(), word.parts.first()) {
            (Some(last), Some(next)) if last.style == next.style => last.style,
            (_, _) => Style::new(),
        }
    }

    fn space(&mut self, columns: usize) {
        let text = Printable::new(&" ".repeat(columns));
        self.push(Part { style: Style::new(), text });
    }

    fn is_blank(&self) -> bool {
        self.0.iter().all(|part| part.text.as_str().trim_end_matches(' ').is_empty())
    }

    fn width(&self) -> usize {
        self.0.iter().map(|part| part.text.width()).sum()
    }
}
