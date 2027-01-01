// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Compiled patterns for the `pcre` and `ipcre` query terms.
//!
//! Because PCRE2 matches by backtracking, we cap the steps and memory a match can use.
//! The `pcre2` crate doesn't expose those limits, so `PcrePattern::new` injects them into
//! the pattern string.
// </llm-prose>

use pcre2::{
    Error as PcreError,
    bytes::{Regex, RegexBuilder},
};
use std::{
    fmt::Write,
    ops::{Range, RangeInclusive},
};
use thiserror::Error;
use watchgoose_sys::CaseSensitivity;

// <llm-prose>
/// PCRE2 fails a match after this many steps, counting again from each position in a name
/// where a match can start. With PCRE2's default of 10 million, `(a+)+$` takes about 30
/// milliseconds on each heavily backtracking name.
// </llm-prose>
const MAX_STEPS: u32 = 100_000;
// <llm-prose>
/// Without a heap limit, a pattern with thousands of groups can use hundreds of MiB even
/// within `MAX_STEPS`. This limit applies only to PCRE2's interpreter, not its JIT.
// </llm-prose>
const MAX_HEAP_KIB: u32 = 8192;
// <llm-prose>
/// PCRE2's error codes `PCRE2_ERROR_UTF8_ERR21` through `PCRE2_ERROR_UTF8_ERR1`.
// </llm-prose>
const NOT_UTF8: RangeInclusive<i32> = -23..=-3;

#[derive(Clone, Debug)]
pub struct PcrePattern {
    regex: Regex,
    limits: Range<usize>,
}

impl PcrePattern {
    pub fn new(pattern: &str, case: CaseSensitivity) -> Result<Self, InvalidPcre> {
        let client_limits = ClientLimits::of(pattern);
        let steps = client_limits.steps.map_or(MAX_STEPS, |steps| steps.min(MAX_STEPS));
        let heap = client_limits.heap_kib.map_or(MAX_HEAP_KIB, |k| k.min(MAX_HEAP_KIB));
        let limits = format!("(*LIMIT_MATCH={steps})(*LIMIT_HEAP={heap})");
        let (before, after) = pattern.split_at(client_limits.end);
        let range = before.len()..before.len() + limits.len();
        let regex = RegexBuilder::new()
            .caseless(case == CaseSensitivity::Insensitive)
            .jit_if_available(true)
            .build(&[before, &limits, after].concat())
            .map_err(|error| InvalidPcre::new(&error, pattern, &range))?;
        Ok(Self { regex, limits: range })
    }

    pub fn is_match(&self, name: &[u8]) -> Result<bool, PcreError> {
        match self.regex.is_match(name) {
            // <llm-prose>
            // With `(*UTF)`, PCRE2 validates each name first, and one non-UTF-8 name
            // mustn't fail the query.
            // </llm-prose>
            Err(error) if NOT_UTF8.contains(&error.code()) => Ok(false),
            result => result,
        }
    }

    pub fn text(&self) -> String {
        let mut text = self.regex.as_str().to_owned();
        text.replace_range(self.limits.clone(), "");
        text
    }
}

// <llm-prose>
/// PCRE2's documentation says repeated limits take the lower value, but `pcre2_compile`
/// actually uses the last one. `PcrePattern::new` therefore inserts our limits after the
/// client's, writing the client's value when it is lower so we don't raise it.
// </llm-prose>
#[derive(Debug, Default, PartialEq, Eq)]
struct ClientLimits {
    steps: Option<u32>,
    heap_kib: Option<u32>,
    end: usize,
}

impl ClientLimits {
    fn of(pattern: &str) -> Self {
        let mut limits = Self::default();
        let mut rest = pattern;
        while let Some((option, after)) =
            rest.strip_prefix("(*").and_then(|rest| rest.split_once(')'))
        {
            rest = after;
            let Some((name, value)) = option.split_once('=') else { continue };
            // <llm-prose>
            // `pcre2_compile` rejects non-`u32` values itself, so we don't need to report
            // an error here.
            // </llm-prose>
            let value = value.parse().ok();
            match name {
                "LIMIT_MATCH" => limits.steps = value,
                "LIMIT_HEAP" => limits.heap_kib = value,
                _ => continue,
            }
            limits.end = pattern.len() - rest.len();
        }
        limits
    }
}

// <llm-prose>
/// Formats pattern compilation errors the same way Watchman does.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct InvalidPcre(String);

impl InvalidPcre {
    fn new(error: &PcreError, pattern: &str, limits: &Range<usize>) -> Self {
        let mut message = format!("code {} ", error.code());
        match error.offset() {
            Some(offset) => {
                // <llm-prose>
                // `PcreError` doesn't expose PCRE2's description on its own, so we
                // extract it from `to_string()`, which formats as `PCRE2: error compiling
                // pattern at offset N: <description>`.
                // </llm-prose>
                let text = error.to_string();
                let reason = text.rsplit(&format!("offset {offset}: ")).next();
                message.push_str(reason.unwrap_or(&text));
                let offset = if offset >= limits.end {
                    offset - limits.len()
                } else {
                    offset.min(limits.start)
                };
                write!(message, " at offset {offset} in {pattern}")
            }
            None => write!(message, "{error} in {pattern}"),
        }
        .expect("writing to a string can't fail");
        Self(message)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn pattern(text: &str) -> PcrePattern {
        PcrePattern::new(text, CaseSensitivity::Sensitive).expect("the pattern is valid")
    }

    #[test]
    fn clients_cant_raise_the_limits() {
        let groups = "(a*)*".repeat(5000);
        let slow = "(a+)+$";
        let name = "a".repeat(20) + "b";
        for prefix in [
            "",
            "(*LIMIT_HEAP=4000000000)(*LIMIT_MATCH=4000000000)",
            "(*LIMIT_MATCH=4000000000)(*UTF)(*LIMIT_HEAP=4000000000)",
            "(*LIMIT_MATCH=1)(*LIMIT_MATCH=4000000000)(*LIMIT_HEAP=4000000000)(*UCP)",
        ] {
            for (text, reason) in
                [(groups.as_str(), "heap limit exceeded"), (slow, "match limit exceeded")]
            {
                // <llm-prose>
                // PCRE2's JIT ignores the heap limit, and whether it can JIT-compile
                // 5,000 groups depends on the system.
                // </llm-prose>
                let text = format!("(*NO_JIT){prefix}{text}");
                let pattern = pattern(&text);
                assert_eq!(pattern.text(), text);
                let error = pattern.is_match(name.as_bytes());
                let error = error.expect_err("the limit is reached").to_string();
                assert!(error.contains(reason), "{prefix}: {error}");
            }
        }
    }

    #[test]
    fn clients_can_lower_the_limits() {
        for (text, steps, heap_kib, end) in [
            ("a(*LIMIT_MATCH=5)", None, None, 0),
            ("(*UTF)(*LIMIT_MATCH=5)(*UCP)a", Some(5), None, 22),
            ("(*LIMIT_HEAP=7)(*LIMIT_MATCH=5)", Some(5), Some(7), 31),
        ] {
            assert_eq!(ClientLimits::of(text), ClientLimits { steps, heap_kib, end });
        }
        pattern("(*LIMIT_MATCH=1)(a+)+$").is_match(b"aab").expect_err("one step only");
        let matches = pattern("(a+)+$").is_match(b"aab");
        assert!(!matches.expect("our own limit is high enough"));
    }

    #[test]
    fn a_utf_pattern_doesnt_match_names_that_arent_utf8() {
        let pattern = pattern("(*UTF)a");
        let is_match = |name| pattern.is_match(name).expect("the match has a result");
        assert!(is_match(b"a"));
        for name in [&b"\xffa"[..], b"a\x80", b"a\xc3", b"a\xed\xa0\x80"] {
            assert!(!is_match(name), "{name:?}");
        }
    }

    #[test]
    fn errors_are_about_the_clients_pattern() {
        for (text, offset) in [("a(", 2), ("(*LIMIT_MATCH=5)a(", 18), ("(*UTF)a(", 8)] {
            let error = PcrePattern::new(text, CaseSensitivity::Sensitive);
            let error = error.expect_err("a parenthesis is missing").to_string();
            let expected = format!(" at offset {offset} in {text}");
            assert!(error.ends_with(&expected), "{error}");
        }
    }
}
