// SPDX-License-Identifier: MPL-2.0

use owo_colors::Style;

// <llm-prose>
/// Variants are ordered by how much attention something needs, from least to most.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Fine,
    Note,
}

// <llm-prose>
/// `Default` uses no colors, and `colored` uses the terminal's own palette so text stays
/// readable on light and dark backgrounds.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct Styles {
    pub fine: Style,
    pub note: Style,
    pub warning: Style,
    pub problem: Style,
    pub heading: Style,
    pub command: Style,
}

impl Styles {
    pub fn colored() -> Self {
        Self {
            fine: Style::new().green().bold(),
            note: Style::new().blue().bold(),
            warning: Style::new().yellow().bold(),
            problem: Style::new().red().bold(),
            heading: Style::new().bold(),
            command: Style::new().cyan(),
        }
    }

    pub(super) fn level(&self, level: Level) -> Style {
        match level {
            Level::Fine => self.fine,
            Level::Note => self.note,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Symbols {
    fine: &'static str,
    note: &'static str,
    pub(super) separator: &'static str,
}

impl Symbols {
    pub const ASCII: Self = Self { fine: "+", note: "-", separator: ", " };

    pub const UNICODE: Self = Self { fine: "✓", note: "•", separator: " · " };

    pub(super) fn level(&self, level: Level) -> &'static str {
        match level {
            Level::Fine => self.fine,
            Level::Note => self.note,
        }
    }
}
