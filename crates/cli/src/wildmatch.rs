// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Glob matching with Watchman's rules.
//!
//! # Dotfiles
//!
//! Unless `include_dotfiles` is set, wildcards are restricted around a hidden name's
//! leading dot. A pattern element that matches one specific byte (such as `e` or `\*`) is
//! an _ordinary character_.
//!
//! - If the text starts with `.`, `*` and `**` can't match until an ordinary character
//!   has matched, except for a `*` directly before `/`.
//! - After `**/` or a `/` that doesn't follow `*`, matching a leading dot requires a
//!   literal `.`.
//! - After `**` or the `/` of `*/`, there is no restriction.
//!
//! Some results look wrong, such as `*[.]*` not matching `b.`, but Watchman gives them
//! too. See `dotfiles_are_hidden_like_in_watchman`.
// </llm-prose>

mod automaton;

use crate::error::CommandError;
pub use automaton::{Automaton, SearchLimits};
use thiserror::Error;
use watchy_sys::CaseSensitivity;

// <llm-prose>
/// Matching client-supplied patterns takes time proportional to pattern length times path
/// length, so this cap prevents a huge pattern from tying up the daemon.
// </llm-prose>
const MAX_PATTERN_LEN: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidPattern {
    #[error("a pattern can have at most {MAX_PATTERN_LEN} bytes, but this one has {len}")]
    TooLong { len: usize },
    // <llm-prose>
    /// Patterns within `MAX_PATTERN_LEN` can't overflow `Token::Class`'s `u16` indices.
    /// We return an error rather than panicking so raising the limit can't make the
    /// daemon panic.
    // </llm-prose>
    #[error("the character classes of the pattern have too many items")]
    TooManyClassItems,
}

impl InvalidPattern {
    pub fn check_len(pattern: &[u8]) -> Result<(), Self> {
        let len = pattern.len();
        if len > MAX_PATTERN_LEN { Err(Self::TooLong { len }) } else { Ok(()) }
    }
}

// <llm-prose>
/// A compiled Watchman-style glob. We implement this ourselves because existing glob
/// crates handle dotfiles, repeated slashes, and `**` differently.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Pattern {
    tokens: Vec<Token>,
    class_items: Vec<ClassItem>,
    // <llm-prose>
    /// Leading and trailing literal token counts. Without wildcards, all literals go into
    /// `prefix_len`.
    // </llm-prose>
    prefix_len: usize,
    suffix_len: usize,
    min_len: usize,
    scope: Scope,
    options: Options,
}

impl Pattern {
    pub fn new(
        pattern: &[u8],
        scope: Scope,
        options: Options,
    ) -> Result<Self, InvalidPattern> {
        InvalidPattern::check_len(pattern)?;
        let mut parser = Parser::new(pattern);
        let mut tokens = Vec::new();
        while let Some(token) = parser.token(scope, options)? {
            tokens.push(token);
            // <llm-prose>
            // An invalid pattern matches nothing, and breaking here is also what keeps
            // parsing linear (see `Parser`).
            // </llm-prose>
            if token == Token::Never {
                break;
            }
        }
        let mut class_items = parser.class_items;
        tokens.shrink_to_fit();
        class_items.shrink_to_fit();
        let prefix_len = tokens.iter().map_while(Token::literal).count();
        let suffix = tokens[prefix_len..].iter().rev();
        let suffix_len = suffix.map_while(Token::literal).count();
        let min_len = tokens.iter().filter(|token| token.takes_one_byte()).count();
        Ok(Self { tokens, class_items, prefix_len, suffix_len, min_len, scope, options })
    }

    // <llm-prose>
    /// Matches the entire `text`, failing if it notices the client disconnected.
    /// `automaton` must belong to this pattern and start as `None`.
    // </llm-prose>
    pub fn matches(
        &self,
        text: &[u8],
        automaton: &mut Option<Box<Automaton>>,
        limits: &SearchLimits<'_>,
    ) -> Result<bool, CommandError> {
        if self.tokens.last() == Some(&Token::Never) || text.len() < self.min_len {
            return Ok(false);
        }
        let (prefix, rest) = self.tokens.split_at(self.prefix_len);
        let (wildcards, suffix) = rest.split_at(rest.len() - self.suffix_len);
        let (text_prefix, text_rest) = text.split_at(prefix.len());
        let (middle, text_suffix) = text_rest.split_at(text_rest.len() - suffix.len());
        let case = self.options.case;
        let is_same = |(token, byte): (&Token, &u8)| {
            token.literal().is_some_and(|literal| match case {
                CaseSensitivity::Sensitive => literal == *byte,
                CaseSensitivity::Insensitive => literal.eq_ignore_ascii_case(byte),
            })
        };
        if !suffix.iter().zip(text_suffix).rev().all(is_same)
            || !prefix.iter().zip(text_prefix).rev().all(is_same)
        {
            return Ok(false);
        }
        match wildcards {
            [] => return Ok(middle.is_empty()),
            [Token::Globstar] => {
                // <llm-prose>
                // In `Scope::Path`, `Token::Globstar` always starts a name. With
                // `include_dotfiles`, it matches everything. Otherwise, only a `.` at the
                // very start of `text_rest` prevents a match, and only when a name starts
                // there. Later hidden names still match (for example, `**` matches
                // `a/.b`).
                // </llm-prose>
                let starts_name = prefix.is_empty() || !self.is_basename();
                let is_hidden =
                    !self.options.include_dotfiles && text_rest.first() == Some(&b'.');
                return Ok(!(starts_name && is_hidden));
            }
            _ => {}
        }
        limits.matches(self, text, automaton)
    }

    // <llm-prose>
    /// Matches any star right before `/`, not just one spanning a whole component (so
    /// both stars in `*/src*/a` qualify).
    // </llm-prose>
    fn is_whole_name(&self, star: usize) -> bool {
        !self.is_basename() && self.tokens.get(star + 1) == Some(&Token::Literal(b'/'))
    }

    fn is_basename(&self) -> bool {
        self.scope == Scope::Basename
    }

    fn is_separator(&self, byte: u8) -> bool {
        byte == b'/' && !self.is_basename()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub case: CaseSensitivity,
    pub include_dotfiles: bool,
    // <llm-prose>
    /// Treats `\` as a literal outside `[...]`. Inside character classes, `\` still
    /// escapes, matching Watchman.
    // </llm-prose>
    pub no_escape: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Basename,
    Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Literal(u8),
    AnyByte,
    Class { negated: bool, first_item: u16, end_item: u16 },
    Star,
    // <llm-prose>
    // Matches slashes too. In `Scope::Basename`, `*` also parses as `Globstar`.
    // </llm-prose>
    Globstar,
    GlobstarSlash,
    // <llm-prose>
    // A syntax error that matches nothing. Always the last token, since `Pattern::new`
    // stops here.
    // </llm-prose>
    Never,
}

impl Token {
    fn takes_one_byte(&self) -> bool {
        match self {
            Self::Literal(_) | Self::AnyByte | Self::Class { .. } => true,
            Self::Star | Self::Globstar | Self::GlobstarSlash | Self::Never => false,
        }
    }

    fn literal(&self) -> Option<u8> {
        match self {
            Self::Literal(byte) => Some(*byte),
            Self::AnyByte
            | Self::Class { .. }
            | Self::Star
            | Self::Globstar
            | Self::GlobstarSlash
            | Self::Never => None,
        }
    }
}

// <llm-prose>
/// Tokenizes untrusted client patterns, so no byte sequence may panic.
///
/// Callers must stop at the first `Token::Never` (as `Pattern::new` does). Continuing
/// past it can repeatedly scan for a missing `]` in quadratic time.
// </llm-prose>
struct Parser<'a> {
    pattern: &'a [u8],
    position: usize,
    at_component_start: bool,
    class_items: Vec<ClassItem>,
    // <llm-prose>
    /// Caches the last `]` index found by `find_close`, avoiding quadratic rescanning
    /// when many `[:` precede one `]`.
    // </llm-prose>
    next_close: Option<usize>,
    #[cfg(all(test, target_os = "linux"))]
    steps: usize,
}

impl<'a> Parser<'a> {
    fn new(pattern: &'a [u8]) -> Self {
        Self {
            pattern,
            position: 0,
            at_component_start: true,
            class_items: Vec::new(),
            next_close: None,
            #[cfg(all(test, target_os = "linux"))]
            steps: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.pattern.get(self.position).copied()
    }

    fn next(&mut self) -> Option<u8> {
        #[cfg(all(test, target_os = "linux"))]
        {
            self.steps += 1;
        }
        let byte = self.peek()?;
        self.position += 1;
        Some(byte)
    }

    fn skip(&mut self, byte: u8) -> usize {
        let start = self.position;
        while self.peek() == Some(byte) {
            self.next();
        }
        self.position - start
    }

    fn token(
        &mut self,
        scope: Scope,
        options: Options,
    ) -> Result<Option<Token>, InvalidPattern> {
        let Some(first) = self.next() else { return Ok(None) };
        let token = match first {
            b'\\' if !options.no_escape => {
                self.next().map_or(Token::Never, Token::Literal)
            }
            b'/' => {
                self.skip(b'/');
                Token::Literal(b'/')
            }
            b'?' => Token::AnyByte,
            b'*' => {
                let extra = self.skip(b'*');
                match (scope, self.peek()) {
                    (Scope::Basename, _) => Token::Globstar,
                    (Scope::Path, _) if extra == 0 => Token::Star,
                    (Scope::Path, _) if !self.at_component_start => Token::Never,
                    (Scope::Path, None) => Token::Globstar,
                    (Scope::Path, Some(b'/')) => {
                        self.skip(b'/');
                        Token::GlobstarSlash
                    }
                    (Scope::Path, Some(_)) => Token::Never,
                }
            }
            b'[' => self.class()?.unwrap_or(Token::Never),
            literal => Token::Literal(literal),
        };
        self.at_component_start = match token {
            Token::Literal(byte) => byte == b'/',
            Token::GlobstarSlash => true,
            Token::AnyByte
            | Token::Class { .. }
            | Token::Star
            | Token::Globstar
            | Token::Never => false,
        };
        Ok(Some(token))
    }

    fn class(&mut self) -> Result<Option<Token>, InvalidPattern> {
        let first_item = self.class_items.len();
        let Some(negated) = self.parse_class_items() else {
            self.class_items.truncate(first_item);
            return Ok(None);
        };
        let index = |len: usize| {
            u16::try_from(len).map_err(|_| InvalidPattern::TooManyClassItems)
        };
        let end_item = index(self.class_items.len())?;
        Ok(Some(Token::Class { negated, first_item: index(first_item)?, end_item }))
    }

    fn parse_class_items(&mut self) -> Option<bool> {
        let negated = self.peek().is_some_and(|byte| b"!^".contains(&byte));
        if negated {
            self.next();
        }
        let mut is_first = true;
        loop {
            let byte = self.next()?;
            if byte == b']' && !is_first {
                return Some(negated);
            }
            is_first = false;
            if byte == b'[' && self.peek() == Some(b':') {
                let name_start = self.position + 1;
                let close = self.find_close()?;
                // <llm-prose>
                // `[:` starts a named class only if the next `]` immediately follows `:`,
                // so `[[:a]` matches `[`, `:`, or `a`.
                // </llm-prose>
                let name = self.pattern.get(name_start..close);
                if let Some(name) = name.and_then(|name| name.strip_suffix(b":")) {
                    self.class_items.push(ClassItem::Named(NamedClass::new(name)?));
                    self.position = close + 1;
                    continue;
                }
            }
            let first = if byte == b'\\' { self.next()? } else { byte };
            let is_range = self.peek() == Some(b'-')
                && self.pattern.get(self.position + 1).is_some_and(|last| *last != b']');
            let item = if is_range {
                self.next();
                let last = self.next()?;
                let last = if last == b'\\' { self.next()? } else { last };
                ClassItem::Range(first, last)
            } else {
                ClassItem::Byte(first)
            };
            self.class_items.push(item);
        }
    }

    fn find_close(&mut self) -> Option<usize> {
        if self.next_close.is_none_or(|close| close < self.position) {
            let rest = self.pattern.get(self.position..)?;
            let distance = rest.iter().position(|byte| *byte == b']');
            #[cfg(all(test, target_os = "linux"))]
            {
                self.steps += distance.unwrap_or(rest.len());
            }
            self.next_close = Some(self.position + distance?);
        }
        self.next_close
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClassItem {
    Byte(u8),
    Range(u8, u8),
    Named(NamedClass),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NamedClass {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

impl NamedClass {
    fn new(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"alnum" => Self::Alnum,
            b"alpha" => Self::Alpha,
            b"blank" => Self::Blank,
            b"cntrl" => Self::Cntrl,
            b"digit" => Self::Digit,
            b"graph" => Self::Graph,
            b"lower" => Self::Lower,
            b"print" => Self::Print,
            b"punct" => Self::Punct,
            b"space" => Self::Space,
            b"upper" => Self::Upper,
            b"xdigit" => Self::Xdigit,
            _ => return None,
        })
    }

    fn contains(self, byte: u8) -> bool {
        match self {
            Self::Alnum => byte.is_ascii_alphanumeric(),
            Self::Alpha => byte.is_ascii_alphabetic(),
            Self::Blank => byte == b' ' || byte == b'\t',
            Self::Cntrl => byte.is_ascii_control(),
            Self::Digit => byte.is_ascii_digit(),
            Self::Graph => byte.is_ascii_graphic(),
            Self::Lower => byte.is_ascii_lowercase(),
            Self::Print => byte.is_ascii_graphic() || byte == b' ',
            Self::Punct => byte.is_ascii_punctuation(),
            Self::Space => byte.is_ascii_whitespace() || byte == 0x0b,
            Self::Upper => byte.is_ascii_uppercase(),
            Self::Xdigit => byte.is_ascii_hexdigit(),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{caller::Caller, glob::GlobText};
    use hegel::{TestCase, generators as gs};

    const OPTIONS: Options = Options {
        case: CaseSensitivity::Sensitive,
        include_dotfiles: false,
        no_escape: false,
    };

    fn matches_in(scope: Scope, pattern: &str, text: &str, options: Options) -> bool {
        let pattern = Pattern::new(pattern.as_bytes(), scope, options);
        let caller = Caller::internal();
        pattern
            .expect("the pattern is short")
            .matches(text.as_bytes(), &mut None, &SearchLimits::new(&caller))
            .expect("nobody leaves")
    }

    fn matches(pattern: &str, text: &str, options: Options) -> bool {
        matches_in(Scope::Path, pattern, text, options)
    }

    #[test]
    fn wildcards_stay_within_a_directory() {
        for (pattern, text, expected) in [
            ("*.c", "a.c", true),
            ("*.c", "src/a.c", false),
            ("src/*.c", "src/a.c", true),
            ("src//*.c", "src/a.c", true),
            ("src/?.c", "src/a.c", true),
            ("src?a.c", "src/a.c", false),
            ("src[/]a.c", "src/a.c", false),
            ("**/*.c", "a.c", true),
            ("**/*.c", "src/lib/a.c", true),
            ("src/**/*.c", "src/a.c", true),
            ("src/**/*.c", "srca.c", false),
            ("src/**", "src/lib/a.c", true),
            ("*/**", "a/b/c", true),
            ("**/**", "a/.a", true),
            ("*/x", "\u{e9}/x", true),
            ("a**b", "ab", false),
            ("", "", true),
            ("", "a", false),
        ] {
            assert_eq!(matches(pattern, text, OPTIONS), expected, "{pattern} on {text}");
        }
    }

    #[test]
    fn dotfiles_are_hidden_like_in_watchman() {
        for (pattern, text, expected) in [
            ("*.env", ".env", false),
            ("*rc", ".bashrc", false),
            ("*?*", ".a", false),
            ("?a", ".a", true),
            (".*", ".env", true),
        ] {
            let matches = matches_in(Scope::Basename, pattern, text, OPTIONS);
            assert_eq!(matches, expected, "{pattern} on {text}");
        }
        for (pattern, text, expected) in [
            ("*", ".a", false),
            ("**", ".a", false),
            ("?a", ".a", true),
            ("?*", ".a", false),
            (".*", ".a", true),
            ("*.env", ".env", false),
            ("**/*.env", ".env", false),
            ("**/.env", ".env", true),
            ("**/?a", ".a", true),
            ("**/?*", ".a", false),
            ("**/a", ".h/a", false),
            ("**/.a", ".h/.a", false),
            ("src/*", "src/.a", false),
            ("src/?a", "src/.a", false),
            ("src/[.]a", "src/.a", false),
            ("src/*.env", "src/.env", false),
            ("src/**", "src/.a", false),
            ("src/**", "src/.h/a.c", false),
            ("src/**/*.c", "src/.h/a.c", false),
            ("src/**/.a", "src/.a", false),
            ("a/*", "a/.b", false),
            ("src/**", "src/sub/.b", true),
            ("src/**", "src/sub/.h/b", true),
            ("**", "a/.b", true),
            ("*/*", "a/.b", true),
            ("*/**", "a/.b", true),
            ("*/a", ".h/a", true),
            ("src/*/a", "src/.h/a", false),
            ("*/*", ".git/a", false),
            ("*/**/*", ".git/a", true),
            ("*/**/*", "a/.b", false),
            ("[.]a", ".a", true),
            ("**/a", "src/.h/a", false),
            ("**/?a", "src/.a", false),
            ("**/*.env", "src/.env", false),
            ("**/.env", "src/.env", true),
            ("**/.h/a", "src/.h/a", true),
            ("**/.a", "b/.h/.a", true),
            ("**/**/a", "a", true),
            ("**/**/a", "b/c/d/a", true),
            ("**/**/**/a", "b/a", true),
            ("**/**/a", "b/.h/a", false),
            ("**/**/.a", ".a", true),
            ("**/**/.a", "b/.a", true),
            ("**/**/.a", "b/.h/.a", true),
            ("*/**/**/a", "b/c/a", true),
            ("a?*", "a.b", true),
            ("*.*", "a.b", true),
            ("src/a*", "src/a.b", true),
            ("*[.]a", "b.a", true),
            ("*[.]*", "b.", false),
        ] {
            assert_eq!(matches(pattern, text, OPTIONS), expected, "{pattern} on {text}");
        }
        let include = Options { include_dotfiles: true, ..OPTIONS };
        for (pattern, text) in
            [("**/a", "src/.git/a"), ("*", ".a"), ("*.env", ".env"), ("src/**", "src/.a")]
        {
            assert!(matches(pattern, text, include), "{pattern} on {text}");
        }
    }

    #[test]
    fn names_match_alone_and_in_paths() {
        for (pattern, text, expected) in [
            ("a*", "a", true),
            ("a*", "a.b", true),
            ("?*", "a.b", true),
            ("*.C", "a.c", false),
            ("README", "readme", false),
            ("README*", "readme", false),
            ("*", "\u{e9}", true),
            ("*x?", "\u{e9}xy", true),
        ] {
            for scope in [Scope::Basename, Scope::Path] {
                let matches = matches_in(scope, pattern, text, OPTIONS);
                assert_eq!(matches, expected, "{pattern} on {text} in {scope:?}");
            }
        }
        for (pattern, text, expected) in [
            ("*.C", "a.c", true),
            ("README", "readme", true),
            ("[!a]", "A", false),
            ("[!A]", "a", false),
            ("[a]?", "Ab", true),
        ] {
            let options = Options { case: CaseSensitivity::Insensitive, ..OPTIONS };
            for scope in [Scope::Basename, Scope::Path] {
                let matches = matches_in(scope, pattern, text, options);
                assert_eq!(matches, expected, "{pattern} on {text} in {scope:?}");
            }
        }
    }

    #[test]
    fn classes_and_escapes() {
        for (pattern, text, expected) in [
            ("[a-c]x", "bx", true),
            ("[!a-c]x", "bx", false),
            ("[^a-c]x", "dx", true),
            ("[]]", "]", true),
            ("[]-]", "-", true),
            ("[[:digit:]_]", "7", true),
            ("[[:digit:]_]", "_", true),
            ("[[:bogus:]]", "b", false),
            ("[a", "a", false),
            ("[a[b]", "a", true),
            ("[[:a]", ":", true),
            ("[[:]", "[", true),
            ("[[:]", "a", false),
            ("[a[b]", "[", true),
            ("[[:bogus:]][a]", "aa", false),
            ("[a][b]", "aa", false),
            ("[a][b]", "ab", true),
            ("[a][!a]", "ab", true),
            ("[a][!a]", "aa", false),
            ("a\\*", "a*", true),
            ("a\\*", "ab", false),
            ("a\\", "a", false),
        ] {
            assert_eq!(matches(pattern, text, OPTIONS), expected, "{pattern} on {text}");
        }
        let no_escape = Options { no_escape: true, ..OPTIONS };
        assert!(matches("a\\*", "a\\b", no_escape));
        let insensitive = Options { case: CaseSensitivity::Insensitive, ..OPTIONS };
        assert!(matches("*.[C]PP", "a.cpp", insensitive));
        assert!(!matches("*.CPP", "a.cpp", OPTIONS));
    }

    #[hegel::composite]
    fn paths(tc: &TestCase) -> String {
        let bytes = gs::sampled_from(vec!["a", "b", ".", "/", "*", "[", "\\", "é"]);
        tc.draw(gs::vecs(bytes).max_size(12)).concat()
    }

    #[hegel::test(test_cases = 5000)]
    fn an_escaped_path_matches_only_itself(tc: TestCase) {
        let path = tc.draw(paths()).replace("//", "/");
        let other = tc.draw(paths());
        let mut escaped = String::new();
        for c in path.chars() {
            // <llm-prose>
            // Wrapping some characters in a class forces the automaton path. Classes
            // match single bytes, never match `/`, and don't always match `.`.
            // </llm-prose>
            if c.is_ascii() && !"./".contains(c) && tc.draw(gs::booleans()) {
                escaped.push_str(&format!("[\\{c}]"));
                continue;
            }
            if c != '/' {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        tc.assume(!path.contains("//"));
        assert!(matches(&escaped, &path, OPTIONS));
        assert_eq!(matches(&escaped, &other, OPTIONS), path == other);
    }

    #[test]
    fn a_pattern_has_a_longest_length() {
        let longest = "[a]".repeat(MAX_PATTERN_LEN / 3) + "a";
        assert_eq!(longest.len(), MAX_PATTERN_LEN);
        assert!(matches(&longest, &"a".repeat(MAX_PATTERN_LEN / 3 + 1), OPTIONS));
        let error = Pattern::new((longest + "a").as_bytes(), Scope::Path, OPTIONS);
        let error = error.expect_err("the pattern is too long");
        assert_eq!(error, InvalidPattern::TooLong { len: MAX_PATTERN_LEN + 1 });
    }

    #[test]
    fn the_work_of_parsing_grows_linearly() {
        type Shape = fn(usize) -> String;
        let shapes: [(&str, Shape); 8] = [
            ("open brackets", |n| "[".repeat(n)),
            ("open names", |n| "[".to_owned() + &"[:".repeat(n / 2)),
            ("open names, escaped end", |n| "[".to_owned() + &"[:".repeat(n / 2) + "\\]"),
            ("a valid class", |n| "[".to_owned() + &"[:".repeat(n / 2) + "a]"),
            ("a wrong name", |n| "[".to_owned() + &"[:".repeat(n / 2) + ":]"),
            ("a wrong name later", |n| "[".repeat(n / 2) + &"a".repeat(n / 2) + "[[:x:]"),
            ("many classes", |n| "[[:]".repeat(n / 4)),
            ("stars and slashes", |n| "*/".repeat(n / 2) + "**"),
        ];
        for (name, shape) in shapes {
            for len in [1_000, 10_000, MAX_PATTERN_LEN - 10] {
                let pattern = shape(len);
                let mut parser = Parser::new(pattern.as_bytes());
                loop {
                    let token = parser
                        .token(Scope::Path, OPTIONS)
                        .expect("there aren't too many items");
                    if token.is_none() || token == Some(Token::Never) {
                        break;
                    }
                }
                assert!(parser.steps <= 3 * len, "{name}, {len}: {}", parser.steps);
                Pattern::new(pattern.as_bytes(), Scope::Path, OPTIONS)
                    .expect("the pattern is short");
            }
        }
    }

    #[test]
    fn nothing_is_kept_after_a_mistake() {
        for mistake in ["[", "[a", "a**", "[[:bogus:]]", "\\"] {
            let pattern = "a".to_owned() + mistake;
            let short = Pattern::new(pattern.as_bytes(), Scope::Path, OPTIONS);
            let short = short.expect("the pattern is short");
            assert_eq!(short.tokens.last(), Some(&Token::Never), "{pattern}");
            if mistake == "\\" {
                // <llm-prose>
                // Appending text after `\` turns it into a valid escape.
                // </llm-prose>
                continue;
            }
            let long = pattern + "x?*/";
            let long = Pattern::new(long.as_bytes(), Scope::Path, OPTIONS);
            let long = long.expect("the pattern is short");
            assert_eq!(long.tokens.last(), Some(&Token::Never), "{mistake}");
            assert_eq!(long.class_items, [], "{mistake}");
        }
    }

    #[test]
    fn a_class_with_a_mistake_leaves_nothing_behind() {
        for pattern in ["[".repeat(1000), "[a-b[:alpha:]".repeat(100) + "[:x:]"] {
            let mut parser = Parser::new(pattern.as_bytes());
            while let Some(token) =
                parser.token(Scope::Path, OPTIONS).expect("no class is complete")
            {
                if token == Token::Never {
                    assert_eq!(parser.class_items, [], "{pattern}");
                }
            }
            assert_eq!(parser.class_items, [], "{pattern}");
        }
    }

    #[hegel::composite]
    fn hostile_patterns(tc: &TestCase) -> Vec<u8> {
        let pieces = || {
            gs::sampled_from(vec![
                "[",
                "]",
                "[:",
                ":]",
                "[:alpha:]",
                "\\",
                "*",
                "**",
                "/",
                "!",
                "^",
                "-",
                ".",
                ":",
                "?",
                "a",
                "b",
            ])
        };
        let mut pattern = String::new();
        let blocks = gs::vecs(gs::vecs(pieces()).min_size(1).max_size(6));
        for block in tc.draw(blocks.max_size(4)) {
            let block = block.concat();
            let most = MAX_PATTERN_LEN / block.len();
            let count = tc.draw(gs::sampled_from(vec![1, 2, 363, most / 4, most]));
            pattern.push_str(&block.repeat(count));
        }
        pattern.truncate(MAX_PATTERN_LEN);
        pattern.into_bytes()
    }

    #[hegel::test(test_cases = 1000)]
    fn no_pattern_makes_the_matcher_panic(tc: TestCase) {
        let pattern = tc.draw(hostile_patterns());
        let options = Options {
            case: tc.draw(gs::sampled_from(vec![
                CaseSensitivity::Sensitive,
                CaseSensitivity::Insensitive,
            ])),
            include_dotfiles: tc.draw(gs::booleans()),
            no_escape: tc.draw(gs::booleans()),
        };
        let scope = tc.draw(gs::sampled_from(vec![Scope::Basename, Scope::Path]));
        let texts = gs::sampled_from(vec!["", "a", ".a", "a/.b", "[", "[:", "aab/ab"]);
        let text = tc.draw(texts);
        let compiled =
            Pattern::new(&pattern, scope, options).expect("the pattern isn't too long");
        let caller = Caller::internal();
        let limits = SearchLimits::new(&caller);
        let matches = compiled.matches(text.as_bytes(), &mut None, &limits);
        matches.expect("nobody leaves");

        let glob = GlobText::new(&pattern, options).expect("the pattern isn't too long");
        let mut glob = glob.compile().expect("it has been compiled before");
        glob.matches(text.as_bytes(), &limits).expect("nobody leaves");
    }

    #[test]
    fn a_token_is_small() {
        assert!(size_of::<Token>() <= 6, "{}", size_of::<Token>());
        assert!(size_of::<ClassItem>() <= 3, "{}", size_of::<ClassItem>());
    }

    // --- A simple matcher, to compare with ---

    // <llm-prose>
    /// Backtracking matcher that takes exponential time, so patterns and texts must stay
    /// short.
    // </llm-prose>
    struct SimpleMatcher<'a> {
        pattern: &'a Pattern,
        text: &'a [u8],
    }

    impl SimpleMatcher<'_> {
        fn matches(&self) -> bool {
            self.rest_matches(0, 0, !self.is_hidden(0))
        }

        // <llm-prose>
        /// When `is_free` is false, `*` and `**` can't match (except a `*` directly
        /// before `/`), and `**/` can match only zero bytes.
        // </llm-prose>
        fn rest_matches(&self, index: usize, position: usize, is_free: bool) -> bool {
            let pattern = self.pattern;
            let Some(token) = pattern.tokens.get(index) else {
                return position == self.text.len();
            };
            let byte = self.text.get(position).copied();
            let is_separator = byte.is_some_and(|byte| pattern.is_separator(byte));
            let nothing_matches =
                || self.rest_matches(index + 1, position, !self.is_hidden(position));
            match *token {
                Token::Literal(literal) => {
                    byte.is_some_and(|byte| self.is_same(literal, byte))
                        && (!is_separator || self.can_enter(index + 1, position + 1))
                        && self.rest_matches(index + 1, position + 1, true)
                }
                Token::AnyByte => {
                    byte.is_some()
                        && !is_separator
                        && self.rest_matches(index + 1, position + 1, is_free)
                }
                Token::Class { negated, first_item, end_item } => {
                    let items = &pattern.class_items[first_item.into()..end_item.into()];
                    byte.is_some_and(|byte| self.is_in_class(items, byte) != negated)
                        && !is_separator
                        && self.rest_matches(index + 1, position + 1, is_free)
                }
                Token::Star if pattern.is_whole_name(index) => match byte {
                    None => false,
                    Some(b'/') => self.rest_matches(index + 2, position + 1, is_free),
                    Some(_) => self.rest_matches(index, position + 1, is_free),
                },
                Token::Star => {
                    let can_go_on = byte.is_some_and(|byte| byte != b'/');
                    is_free
                        && (nothing_matches()
                            || can_go_on && self.rest_matches(index, position + 1, true))
                }
                Token::Globstar => {
                    is_free
                        && (nothing_matches()
                            || byte.is_some()
                                && self.rest_matches(index, position + 1, true))
                }
                Token::GlobstarSlash => {
                    let slashes = (position..self.text.len())
                        .filter(|position| self.text[*position] == b'/');
                    let mut dirs = slashes
                        .map(|slash| slash + 1)
                        .take_while(|name| self.can_enter(index + 1, *name));
                    nothing_matches()
                        || is_free
                            && dirs.any(|name| self.rest_matches(index + 1, name, true))
                }
                Token::Never => false,
            }
        }

        fn is_hidden(&self, position: usize) -> bool {
            !self.pattern.options.include_dotfiles
                && self.text.get(position) == Some(&b'.')
        }

        fn can_enter(&self, index: usize, position: usize) -> bool {
            !self.is_hidden(position)
                || self.pattern.tokens.get(index) == Some(&Token::Literal(b'.'))
        }

        fn is_same(&self, one: u8, other: u8) -> bool {
            match self.pattern.options.case {
                CaseSensitivity::Sensitive => one == other,
                CaseSensitivity::Insensitive => one.eq_ignore_ascii_case(&other),
            }
        }

        fn is_in_class(&self, items: &[ClassItem], byte: u8) -> bool {
            let bytes = (0..=u8::MAX).filter(|other| self.is_same(*other, byte));
            bytes.into_iter().any(|byte| {
                items.iter().any(|item| match *item {
                    ClassItem::Byte(member) => member == byte,
                    ClassItem::Range(first, last) => (first..=last).contains(&byte),
                    ClassItem::Named(class) => class.contains(byte),
                })
            })
        }
    }

    #[hegel::test(test_cases = 20_000)]
    fn a_simple_matcher_finds_the_same_matches(tc: TestCase) {
        let pieces = gs::sampled_from(vec![
            "a",
            "b",
            ".",
            "/",
            "*",
            "**",
            "**/",
            "*/",
            "?",
            "[a.]",
            "[!a]",
            "[/.]",
            "[^.]",
            "[[:alpha:]]",
            "[A-Z]",
            "\\",
            "\\.",
            "A",
            "[",
            "/.",
        ]);
        let pattern = tc.draw(gs::vecs(pieces).max_size(9)).concat();
        let options = Options {
            case: tc.draw(gs::sampled_from(vec![
                CaseSensitivity::Sensitive,
                CaseSensitivity::Insensitive,
            ])),
            include_dotfiles: tc.draw(gs::booleans()),
            no_escape: tc.draw(gs::booleans()),
        };
        let scope = tc.draw(gs::sampled_from(vec![Scope::Basename, Scope::Path]));
        let compiled = Pattern::new(pattern.as_bytes(), scope, options);
        let compiled = compiled.expect("the pattern is short");
        let caller = Caller::internal();
        let limits = SearchLimits::new(&caller);
        let mut automaton = None;
        let pieces = || {
            gs::sampled_from(vec![
                "a", "b", "A", ".", "/", ".a", "/.", "a.", "[", "*", "7", "\u{e9}",
            ])
        };
        let texts = gs::vecs(gs::vecs(pieces()).max_size(10)).min_size(1).max_size(8);
        for text in tc.draw(texts) {
            let text = text.concat();
            let matches = compiled.matches(text.as_bytes(), &mut automaton, &limits);
            let expected = SimpleMatcher { pattern: &compiled, text: text.as_bytes() };
            assert_eq!(matches, Ok(expected.matches()), "{pattern:?} on {text:?}");
        }
    }
}
