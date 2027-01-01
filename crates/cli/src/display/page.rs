// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::{Arg, CommandLine, Shell},
    human,
    metadata::OwnerNames,
    printable::Printable,
    theme::{Level, Styles, Symbols},
    time::Clock,
};
use owo_colors::{OwoColorize, Style};
use std::fmt;
use unicode_width::UnicodeWidthStr;
use watchgoose_types::paths::PathBytes;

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
    pub owner_names: OwnerNames,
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

    pub fn clock(&self) -> &'a Clock {
        &self.options.clock
    }

    pub fn owner_names(&self) -> &'a OwnerNames {
        &self.options.owner_names
    }

    pub fn blank(&mut self) -> fmt::Result {
        self.out.write_char('\n')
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

    pub fn plain(&mut self, indent: usize, text: &str) -> fmt::Result {
        self.line(Lead::indent(indent), &Text::new().plain(text))
    }

    // <llm-prose>
    /// Leaves commands unwrapped, because copying a wrapped command wouldn't work.
    // </llm-prose>
    pub fn commands(&mut self, indent: usize, commands: &[CommandLine]) -> fmt::Result {
        for command in commands {
            let command = Printable::new(&command.to_string());
            let line = Lead::indent(indent).then(self.styles().command, command.as_str());
            self.write(line.0)?;
        }
        Ok(())
    }

    pub fn action(&mut self, indent: usize, action: &str) -> fmt::Result {
        let lead =
            Lead::indent(indent).then(self.styles().action, self.options.symbols.action);
        self.line(lead.space(1), &Text::new().prose(self.styles(), action))
    }

    pub fn action_with_commands(
        &mut self,
        indent: usize,
        action: &str,
        commands: &[CommandLine],
    ) -> fmt::Result {
        self.action(indent, action)?;
        self.commands(indent + 4, commands)
    }

    pub fn watchgoose(&self, args: &[Arg<'_>]) -> CommandLine {
        self.options.shell.watchgoose(args)
    }

    pub fn marked(&self, indent: usize, level: Level) -> Lead {
        let symbol = self.options.symbols.level(level);
        Lead::indent(indent).then(self.styles().level(level), symbol).space(1)
    }

    pub fn table(&mut self, indent: usize, rows: &[(&str, Text)]) -> fmt::Result {
        self.table_with_labels(indent, Self::label_width(rows), rows)
    }

    pub fn label_width(rows: &[(&str, Text)]) -> usize {
        rows.iter().map(|(label, _)| label.width()).max().unwrap_or(0)
    }

    pub fn table_with_labels(
        &mut self,
        indent: usize,
        widest: usize,
        rows: &[(&str, Text)],
    ) -> fmt::Result {
        for (label, text) in rows {
            let padding = widest - label.width() + 2;
            let lead = Lead::indent(indent).then(self.styles().label, label);
            self.line(lead.space(padding), text)?;
        }
        Ok(())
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

    pub fn right_aligned(self, style: Style, text: &str, columns: usize) -> Self {
        self.space(columns.saturating_sub(text.width())).then(style, text)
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

    pub fn prose(self, styles: &Styles, text: &str) -> Self {
        self.prose_in(Style::new(), styles, text)
    }

    pub fn heading(self, styles: &Styles, text: &str) -> Self {
        self.prose_in(styles.heading, styles, text)
    }

    fn prose_in(mut self, base: Style, styles: &Styles, text: &str) -> Self {
        let mut rest = text;
        while let Some((before, (code, after))) = rest
            .split_once('`')
            .and_then(|(before, after)| Some((before, after.split_once('`')?)))
        {
            self = self.words(base, before);
            let shown = if styles.command == Style::new() {
                format!("`{code}`")
            } else {
                code.to_owned()
            };
            self = self.word(styles.command, Printable::new(&shown));
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            self = self.attached(base, &after[..end]);
            rest = &after[end..];
        }
        self.words(base, rest)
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

    pub fn attached(mut self, style: Style, text: &str) -> Self {
        let word = self.words.last_mut().expect("there is a word before attached text");
        if !text.is_empty() {
            word.parts.push(Part { style, text: Printable::new(text) });
        }
        self
    }

    pub fn number(self, styles: &Styles, n: u64) -> Self {
        self.words(styles.count, &human::number(n))
    }

    // <llm-prose>
    /// Inserts a separator before the next word, except at the start of a line.
    // </llm-prose>
    pub fn separator(mut self) -> Self {
        self.after_separator = !self.words.is_empty();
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
