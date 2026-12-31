// SPDX-License-Identifier: MPL-2.0

use owo_colors::Style;

// <llm-prose>
/// Variants are ordered by how much attention something needs, from least to most.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Fine,
    Note,
    Working,
    Warning,
    Problem,
}

// <llm-prose>
/// `Default` uses no colors, and `colored` uses the terminal's own palette so text stays
/// readable on light and dark backgrounds.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct Styles {
    pub fine: Style,
    pub note: Style,
    pub working: Style,
    pub warning: Style,
    pub problem: Style,
    pub path: Style,
    pub heading: Style,
    pub count: Style,
    pub label: Style,
    pub secondary: Style,
    pub command: Style,
    pub action: Style,
}

impl Styles {
    pub fn colored() -> Self {
        Self {
            fine: Style::new().green().bold(),
            note: Style::new().blue().bold(),
            working: Style::new().cyan().bold(),
            warning: Style::new().yellow().bold(),
            problem: Style::new().red().bold(),
            path: Style::new().bold(),
            heading: Style::new().bold(),
            count: Style::new().bold(),
            label: Style::new().dimmed(),
            secondary: Style::new().dimmed(),
            command: Style::new().cyan(),
            action: Style::new().cyan().bold(),
        }
    }

    pub(super) fn level(&self, level: Level) -> Style {
        match level {
            Level::Fine => self.fine,
            Level::Note => self.note,
            Level::Working => self.working,
            Level::Warning => self.warning,
            Level::Problem => self.problem,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Symbols {
    fine: &'static str,
    note: &'static str,
    working: &'static str,
    warning: &'static str,
    problem: &'static str,
    pub(super) action: &'static str,
    pub(super) separator: &'static str,
}

impl Symbols {
    pub const ASCII: Self = Self {
        fine: "+",
        note: "-",
        working: "o",
        warning: "!",
        problem: "x",
        action: "->",
        separator: ", ",
    };

    pub const UNICODE: Self = Self {
        fine: "✓",
        note: "•",
        working: "○",
        warning: "▲",
        problem: "✗",
        action: "→",
        separator: " · ",
    };

    pub(super) fn level(&self, level: Level) -> &'static str {
        match level {
            Level::Fine => self.fine,
            Level::Note => self.note,
            Level::Working => self.working,
            Level::Warning => self.warning,
            Level::Problem => self.problem,
        }
    }
}
