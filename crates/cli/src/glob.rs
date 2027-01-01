// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    wildmatch::{Automaton, InvalidPattern, Options, Pattern, Scope, SearchLimits},
};
use gander::RelPath;
use watchgoose_sys::CaseSensitivity;

// <llm-prose>
/// An uncompiled query glob. Clients can send many globs, and a compiled [`Glob`] can use
/// far more memory than its raw text.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct GlobText {
    text: Box<[u8]>,
    options: Options,
    start: Option<RelPath>,
}

impl GlobText {
    // <llm-prose>
    /// Fails if the glob is too long. A glob with a syntax mistake, such as an unclosed
    /// `[`, isn't an error and matches nothing.
    // </llm-prose>
    pub fn new(text: &[u8], options: Options) -> Result<Self, InvalidPattern> {
        // <llm-prose>
        // `Glob::new` splits the glob on `/` before calling `Pattern::new`, so `a/`
        // repeated 100,000 times would slip past `Pattern::new`'s length check.
        // </llm-prose>
        InvalidPattern::check_len(text)?;
        let start = Glob::new(text, options)?.search_start();
        Ok(Self { text: text.into(), options, start })
    }

    pub fn compile(&self) -> Result<Glob, InvalidPattern> {
        Glob::new(&self.text, self.options)
    }

    // <llm-prose>
    /// Returns a path that every match lies at or below, or `None` if nothing can match.
    /// For case-insensitive globs this is the root, because `src/*.c` also matches files
    /// in `SRC`.
    // </llm-prose>
    pub fn search_start(&self) -> Option<&RelPath> {
        self.start.as_ref()
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }
}

// <llm-prose>
/// A compiled glob for the `glob` generator.
///
/// To match Watchman, each slash-separated part matches one path component, and
/// everything from the first part starting with `**` onward matches the remaining path.
/// As a result, a glob and a `wholename` term can disagree on dotfiles: the glob `src/?a`
/// matches `src/.a`, while the term doesn't.
// </llm-prose>
#[derive(Debug)]
pub struct Glob {
    parts: Vec<Part>,
    // <llm-prose>
    /// For `src/**/*.c`, this holds `**/*.c`. Matching it requires at least one remaining
    /// path component, so `src/**` doesn't match `src`.
    // </llm-prose>
    rest: Option<Matcher>,
}

impl Glob {
    fn new(glob: &[u8], options: Options) -> Result<Self, InvalidPattern> {
        let mut parts = Vec::new();
        let mut position = 0;
        for part in glob.split(|byte| *byte == b'/') {
            if part.starts_with(b"**") {
                let rest = Pattern::new(&glob[position..], Scope::Path, options)?;
                return Ok(Self { parts, rest: Some(Matcher::new(rest)) });
            }
            position += part.len() + 1;
            parts.push(Part::new(part, options)?);
        }
        Ok(Self { parts, rest: None })
    }

    fn search_start(&self) -> Option<RelPath> {
        let names = self.parts.iter().map_while(|part| match part {
            Part::Name(name) => Some(name.as_slice()),
            Part::Pattern(_) => None,
        });
        let names: Vec<_> = names.collect();
        if names.contains(&b"".as_slice()) {
            return None;
        }
        RelPath::new(&names.join(&b'/')).ok()
    }

    pub fn max_names(&self) -> Option<usize> {
        self.rest.is_none().then_some(self.parts.len())
    }

    pub fn matches(
        &mut self,
        path: &[u8],
        limits: &SearchLimits<'_>,
    ) -> Result<bool, CommandError> {
        let mut rest_of_path = Some(path);
        for part in &mut self.parts {
            let Some(path) = rest_of_path else { return Ok(false) };
            let slash = path.iter().position(|byte| *byte == b'/');
            let name = &path[..slash.unwrap_or(path.len())];
            if !part.matches(name, limits)? {
                return Ok(false);
            }
            rest_of_path = slash.map(|slash| &path[slash + 1..]);
        }
        match (&mut self.rest, rest_of_path) {
            (Some(rest), Some(path)) => rest.matches(path, limits),
            (None, None) => Ok(true),
            (Some(_), None) | (None, Some(_)) => Ok(false),
        }
    }
}

#[derive(Debug)]
enum Part {
    Name(Vec<u8>),
    Pattern(Matcher),
}

impl Part {
    fn new(part: &[u8], options: Options) -> Result<Self, InvalidPattern> {
        let is_special = part.iter().any(|byte| b"*?[\\".contains(byte));
        if is_special || options.case == CaseSensitivity::Insensitive {
            let pattern = Pattern::new(part, Scope::Basename, options)?;
            Ok(Self::Pattern(Matcher::new(pattern)))
        } else {
            Ok(Self::Name(part.to_vec()))
        }
    }

    fn matches(
        &mut self,
        name: &[u8],
        limits: &SearchLimits<'_>,
    ) -> Result<bool, CommandError> {
        match self {
            Self::Name(expected) => Ok(name == expected),
            Self::Pattern(pattern) => pattern.matches(name, limits),
        }
    }
}

#[derive(Debug)]
struct Matcher {
    pattern: Pattern,
    automaton: Option<Box<Automaton>>,
}

impl Matcher {
    fn new(pattern: Pattern) -> Self {
        Self { pattern, automaton: None }
    }

    fn matches(
        &mut self,
        text: &[u8],
        limits: &SearchLimits<'_>,
    ) -> Result<bool, CommandError> {
        self.pattern.matches(text, &mut self.automaton, limits)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::caller::Caller;
    use hegel::{TestCase, generators as gs};

    const OPTIONS: Options = Options {
        case: CaseSensitivity::Sensitive,
        include_dotfiles: false,
        no_escape: false,
    };

    fn compile(glob: &[u8], options: Options) -> Glob {
        Glob::new(glob, options).expect("the glob is short")
    }

    fn matches(glob: &str, path: &str, options: Options) -> bool {
        let caller = Caller::internal();
        compile(glob.as_bytes(), options)
            .matches(path.as_bytes(), &SearchLimits::new(&caller))
            .expect("nobody leaves")
    }

    #[test]
    fn each_part_matches_one_name() {
        for (glob, path, expected) in [
            ("src/a.c", "src/a.c", true),
            ("src/a.c", "src/a.c/b", false),
            ("src/*.c", "src/a.c", true),
            ("src/*.c", "src/lib/a.c", false),
            ("*", "src/a.c", false),
            ("*/*/a.c", "src/lib/a.c", true),
            ("src[/]a.c", "src/a.c", false),
            ("src/foo*", "src/foo1", true),
            ("src/foo**", "src/foo1", true),
            ("src/foo**", "src/foo1/a", false),
            ("src/**foo", "src/foo", false),
            ("src/**", "src/a.c", true),
            ("src/**", "src/lib/a.c", true),
            ("src/**", "src", false),
            ("src/**/*.c", "src/a.c", true),
            ("src/**/*.c", "src/lib/a.c", true),
            ("**/a.c", "a.c", true),
            ("*/**/a.c", "src/lib/a.c", true),
            ("", "a", false),
            ("src/", "src", false),
            ("src//a.c", "src/a.c", false),
            ("src/**/.eslintrc", "src/.eslintrc", true),
            ("src/**/.eslintrc", "src/lib/.eslintrc", true),
            ("src/.a", "src/.a", true),
            ("src/\\.a", "src/.a", true),
            ("src/?a", "src/.a", true),
            ("src/[.]a", "src/.a", true),
            ("src/*", "src/.a", false),
            ("src/*.env", "src/.env", false),
            ("src/**", "src/.a", false),
            ("src/**", "src/lib/.a", true),
            ("*/*", "pkg/.a", false),
            ("*/*.js", "pkg/.hidden.js", false),
            ("*/a", ".h/a", false),
            ("*/**", "pkg/.a", false),
            ("*/**", ".h/a", false),
            ("*/**/*.js", ".top/z.js", false),
            ("*/**/*.js", "pkg/.git/y.js", false),
            ("*/**/*.js", "src/.h/a.js", false),
        ] {
            assert_eq!(matches(glob, path, OPTIONS), expected, "{glob} on {path}");
        }
        let include = Options { include_dotfiles: true, ..OPTIONS };
        for glob in ["*/*", "src/*", "*/**", "src/**", "src/.a"] {
            assert!(matches(glob, "src/.a", include), "{glob}");
        }
        let insensitive = Options { case: CaseSensitivity::Insensitive, ..OPTIONS };
        assert!(matches("SRC/A.c", "src/a.C", insensitive));
        assert!(!matches("SRC/A.c", "src/a.C", OPTIONS));
    }

    #[test]
    fn a_search_starts_at_the_first_wildcard() {
        for (glob, expected) in [
            ("src/a.c", Some("src/a.c")),
            ("src/lib/*.c", Some("src/lib")),
            ("src/li?/a.c", Some("src")),
            ("src/**", Some("src")),
            ("*.c", Some("")),
            ("**/a.c", Some("")),
            ("../a.c", None),
            ("", None),
            ("src//a.c", None),
        ] {
            let start = compile(glob.as_bytes(), OPTIONS).search_start();
            let expected = expected
                .map(|path| RelPath::new(path.as_bytes()).expect("path is valid"));
            assert_eq!(start, expected, "{glob}");
        }
    }

    #[hegel::test(test_cases = 5000)]
    fn matches_are_below_the_start_of_the_search(tc: TestCase) {
        let pieces = gs::sampled_from(vec!["a", "b", ".", "/", "*", "**", "?", "\\"]);
        let glob = tc.draw(gs::vecs(pieces).max_size(8)).concat();
        let names = gs::sampled_from(vec!["a", "b", "ab", ".a"]);
        let path = tc.draw(gs::vecs(names).min_size(1).max_size(4)).join("/");
        let cases = vec![CaseSensitivity::Sensitive, CaseSensitivity::Insensitive];
        let options = Options {
            case: tc.draw(gs::sampled_from(cases)),
            include_dotfiles: tc.draw(gs::booleans()),
            no_escape: tc.draw(gs::booleans()),
        };
        if matches(&glob, &path, options) {
            let start = compile(glob.as_bytes(), options)
                .search_start()
                .expect("something matches");
            let path = RelPath::new(path.as_bytes()).expect("path is valid");
            assert!(path.is_at_or_below(&start), "{path} {start}");
        }
    }
}
