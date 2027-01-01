// SPDX-License-Identifier: MPL-2.0

use crate::error::Error;
use globset::{GlobBuilder, GlobMatcher};
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
use watchgoose_core::{
    path::{PathRef, RelPath},
    stat::FileKind,
};

// <llm-prose>
/// Selects which paths a query reports.
///
/// Paths and globs are relative to the root, so write `src/main.rs` rather than
/// `/home/me/project/src/main.rs`. Filters can be nested at most 50 levels deep, and
/// deeper filters fail with [`Error::InvalidFilter`].
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    Everything,
    // <llm-prose>
    /// Matches paths that satisfy all of these filters. An empty list matches everything.
    // </llm-prose>
    AllOf(Vec<Filter>),
    // <llm-prose>
    /// Matches paths that satisfy at least one of these filters. An empty list matches
    /// nothing.
    // </llm-prose>
    AnyOf(Vec<Filter>),
    Not(Box<Filter>),
    // <llm-prose>
    /// Matches paths of the given kind, such as directories.
    ///
    /// When gander couldn't read a path's metadata, it doesn't know the kind, so a query
    /// still reports the path with [`PathState::Unknown`](crate::PathState::Unknown)
    /// unless another part of the filter rules it out.
    // </llm-prose>
    Kind(FileKind),
    // <llm-prose>
    /// Matches the given path and everything below it. For example, `a` matches `a` and
    /// `a/b`, but not `ab`.
    ///
    /// A query fails with [`Error::Ignored`] if the watch leaves out the contents of this
    /// directory or of an ancestor directory, unless this filter is inside
    /// [`Not`](Self::Not). Left-out contents deeper down don't cause an error, so `Below`
    /// with `.git` still lists `.git/objects` without anything inside it. A
    /// [`Glob`](Self::Glob) never fails with this error. See
    /// [`WatchedRoot::ignore_rules`](crate::WatchedRoot::ignore_rules) for what is left
    /// out.
    // </llm-prose>
    Below(RelPath),
    // <llm-prose>
    /// Matches the whole path against a glob in [`globset`](globset#syntax) syntax.
    ///
    /// - `*.rs` matches `main.rs` but not `src/main.rs`, because `*`, `?`, and `[...]`
    ///   don't match `/`.
    /// - `**/*.rs` matches `main.rs`, `src/main.rs`, and `src/a/main.rs`, because `**/`
    ///   stands for any number of directories, including none.
    /// - `src/**.rs` doesn't match `src/a/main.rs`, because `**` matches `/` only when
    ///   each side is `/` or an end of the pattern, and otherwise acts like `*`.
    /// - `*.rs` matches `.hidden.rs`, unlike in a shell.
    // </llm-prose>
    Glob(String),
}

// <llm-prose>
/// `serde_bser` caps nesting at 128 levels. Each `AllOf` or `AnyOf` uses two levels, and
/// the surrounding daemon request uses some as well.
// </llm-prose>
const MAX_DEPTH: usize = 50;

impl Filter {
    pub(crate) fn check_depth(&self) -> Result<(), Error> {
        if self.is_deeper_than(MAX_DEPTH) {
            let reason = format!("filters can only be nested {MAX_DEPTH} levels deep");
            return Err(Error::InvalidFilter { reason });
        }
        Ok(())
    }

    fn is_deeper_than(&self, depth: usize) -> bool {
        let Some(below) = depth.checked_sub(1) else { return true };
        match self {
            Self::AllOf(filters) | Self::AnyOf(filters) => {
                filters.iter().any(|filter| filter.is_deeper_than(below))
            }
            Self::Not(filter) => filter.is_deeper_than(below),
            Self::Everything | Self::Kind(_) | Self::Below(_) | Self::Glob(_) => false,
        }
    }

    pub(crate) fn wanted_directories(&self) -> Vec<&RelPath> {
        match self {
            Self::AllOf(filters) | Self::AnyOf(filters) => {
                filters.iter().flat_map(Self::wanted_directories).collect()
            }
            Self::Below(path) => vec![path],
            Self::Everything | Self::Not(_) | Self::Kind(_) | Self::Glob(_) => Vec::new(),
        }
    }

    // <llm-prose>
    /// Every matching path lies at or below this path, so queries can search only there.
    // </llm-prose>
    pub(crate) fn top(&self) -> RelPath {
        match self {
            Self::Below(path) => path.clone(),
            Self::AllOf(filters) => {
                let tops = filters.iter().map(Self::top);
                let deepest = tops.max_by_key(|top| top.components().count());
                deepest.unwrap_or_else(RelPath::root)
            }
            Self::Everything
            | Self::AnyOf(_)
            | Self::Not(_)
            | Self::Kind(_)
            | Self::Glob(_) => RelPath::root(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum CompiledFilter {
    AllOf(Vec<CompiledFilter>),
    AnyOf(Vec<CompiledFilter>),
    Not(Box<CompiledFilter>),
    Kind(FileKind),
    Below(RelPath),
    Glob(Box<GlobMatcher>),
}

impl CompiledFilter {
    pub(crate) fn new(filter: &Filter) -> Result<Self, globset::Error> {
        let compile_each =
            |filters: &[Filter]| filters.iter().map(Self::new).collect::<Result<_, _>>();
        Ok(match filter {
            Filter::Everything => Self::AllOf(Vec::new()),
            Filter::AllOf(filters) => Self::AllOf(compile_each(filters)?),
            Filter::AnyOf(filters) => Self::AnyOf(compile_each(filters)?),
            Filter::Not(filter) => Self::Not(Box::new(Self::new(filter)?)),
            Filter::Kind(kind) => Self::Kind(*kind),
            Filter::Below(path) => Self::Below(path.clone()),
            Filter::Glob(glob) => {
                let glob = GlobBuilder::new(glob).literal_separator(true).build()?;
                Self::Glob(Box::new(glob.compile_matcher()))
            }
        })
    }

    // <llm-prose>
    /// An unknown kind alone must not rule a path out, because `kind` is `None` both when
    /// metadata couldn't be read and when `answer` in `root/answer.rs` asks whether an
    /// earlier result could have listed a path. Otherwise a `Kind(File)` query would
    /// never be told to remove a deleted file.
    // </llm-prose>
    pub(crate) fn includes(&self, path: PathRef<'_>, kind: Option<FileKind>) -> bool {
        self.evaluate(path, kind) != Match::No
    }

    fn evaluate(&self, path: PathRef<'_>, kind: Option<FileKind>) -> Match {
        let known = |matches| if matches { Match::Yes } else { Match::No };
        match self {
            Self::AllOf(filters) => {
                filters.iter().map(|f| f.evaluate(path, kind)).min().unwrap_or(Match::Yes)
            }
            Self::AnyOf(filters) => {
                filters.iter().map(|f| f.evaluate(path, kind)).max().unwrap_or(Match::No)
            }
            Self::Not(filter) => match filter.evaluate(path, kind) {
                Match::No => Match::Yes,
                Match::Unknown => Match::Unknown,
                Match::Yes => Match::No,
            },
            Self::Kind(wanted) => {
                kind.map_or(Match::Unknown, |kind| known(kind == *wanted))
            }
            Self::Below(ancestor) => known(path.is_at_or_below(ancestor)),
            Self::Glob(glob) => known(glob.is_match(os_path(path))),
        }
    }
}

// <llm-prose>
/// Keep these variants in this order because `evaluate` uses `min` for `AllOf` and `max`
/// for `AnyOf`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    No,
    Unknown,
    Yes,
}

#[cfg(unix)]
fn os_path(path: PathRef<'_>) -> &Path {
    OsStr::from_bytes(path.as_bytes()).as_ref()
}

#[cfg(windows)]
fn os_path(path: PathRef<'_>) -> PathBuf {
    path.to_path().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    fn includes(filter: Filter, path: &str, kind: Option<FileKind>) -> bool {
        let path = RelPath::new(path.as_bytes()).expect("path is valid");
        CompiledFilter::new(&filter)
            .expect("filter is valid")
            .includes((&path).into(), kind)
    }

    fn below(path: &str) -> Filter {
        Filter::Below(RelPath::new(path.as_bytes()).expect("path is valid"))
    }

    #[test]
    fn globs_match_as_documented() {
        for (glob, matching, others) in [
            ("*.rs", &["main.rs", ".hidden.rs", ".rs"][..], &["src/main.rs"][..]),
            ("a?b", &["a-b", "a.b"], &["a/b", "ab"]),
            ("a[!x]b", &["a-b", "a.b"], &["a/b", "axb"]),
            (
                "**/*.rs",
                &["main.rs", "src/main.rs", "src/a/main.rs", ".git/.hidden.rs"],
                &["main.rs/a"],
            ),
            ("src/**.rs", &["src/main.rs", "src/.rs"], &["src/a/main.rs"]),
            ("**", &["", "a", ".a", "a/.b/c"], &[]),
            ("src/**", &["src/a", "src/.a", "src/a/b"], &["src", "a/src/b", "srcs/a"]),
            ("**/src", &["src", "a/src", ".a/b/src"], &["src/a", "asrc"]),
            ("**/src/**", &["src/a", "a/src/b/c"], &["src", "a/src"]),
            ("a/**/b", &["a/b", "a/x/b", "a/x/.y/b"], &["ab", "a/xb"]),
        ] {
            let filter = Filter::Glob(glob.to_owned());
            for path in matching {
                assert!(includes(filter.clone(), path, None), "{glob}: {path}");
            }
            for path in others {
                assert!(!includes(filter.clone(), path, None), "{glob}: {path}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_wildcard_matches_a_name_that_isnt_utf_8() {
        for (glob, path, expected) in [
            ("*.rs", &b"\xff.rs"[..], true),
            ("*.rs", b"\xff/a.rs", false),
            ("**/*.rs", b"\xff/\xfe.rs", true),
            ("a?b", b"a\xffb", true),
            ("a[!x]b", b"a\xffb", true),
        ] {
            let filter = CompiledFilter::new(&Filter::Glob(glob.to_owned()));
            let filter = filter.expect("filter is valid");
            let path = RelPath::new(path).expect("path is valid");
            assert_eq!(filter.includes((&path).into(), None), expected, "{glob}: {path}");
        }
    }

    #[test]
    fn a_path_of_unknown_kind_is_included_unless_something_else_rules_it_out() {
        let file = Filter::Kind(FileKind::File);
        let below_a = below("a");
        assert!(includes(file.clone(), "b", None));
        assert!(includes(Filter::Not(Box::new(file.clone())), "b", None));
        assert!(!includes(Filter::AllOf(vec![file.clone(), below_a.clone()]), "b", None));
        assert!(includes(Filter::AllOf(vec![file, below_a]), "a/b", None));
    }

    const PATHS: [&str; 7] = ["", "a", "a/b", "a/b/c", "ab", "ab/c", "b"];

    fn filter(tc: &TestCase, depth: usize) -> Filter {
        let filters = |tc: &TestCase| {
            let count = tc.draw(gs::integers::<usize>().max_value(3));
            (0..count).map(|_| filter(tc, depth - 1)).collect()
        };
        match tc.draw(gs::integers::<u8>().max_value(if depth == 0 { 3 } else { 6 })) {
            0 => Filter::Everything,
            1 => Filter::Kind(FileKind::File),
            2 => Filter::Glob("**/c".to_owned()),
            3 => below(tc.draw(gs::sampled_from(PATHS.to_vec()))),
            4 => Filter::AllOf(filters(tc)),
            5 => Filter::AnyOf(filters(tc)),
            _ => Filter::Not(Box::new(filter(tc, depth - 1))),
        }
    }

    #[test]
    fn a_query_only_searches_below_the_deepest_directory_that_has_to_match() {
        let file = || Filter::Kind(FileKind::File);
        for (filter, top) in [
            (Filter::Everything, "."),
            (file(), "."),
            (Filter::Glob("a/b/*".to_owned()), "."),
            (below("a/b"), "a/b"),
            (Filter::AllOf(Vec::new()), "."),
            (Filter::AllOf(vec![file(), below("a"), below("a/b")]), "a/b"),
            (Filter::AllOf(vec![below("a/b"), below("a"), file()]), "a/b"),
            (Filter::AllOf(vec![Filter::AllOf(vec![below("a")]), file()]), "a"),
            (Filter::AnyOf(vec![below("a"), below("a/b")]), "."),
            (Filter::Not(Box::new(below("a"))), "."),
        ] {
            assert_eq!(filter.top().to_string(), top, "{filter:?}");
        }
    }

    #[hegel::test]
    fn every_match_is_at_or_below_the_top(tc: TestCase) {
        let filter = filter(&tc, 3);
        let top = filter.top();
        for path in PATHS {
            for kind in [None, Some(FileKind::File), Some(FileKind::Dir)] {
                if includes(filter.clone(), path, kind) {
                    let path = RelPath::new(path.as_bytes()).expect("path is valid");
                    assert!(path.is_at_or_below(&top), "{filter:?}: {path}, not {top}");
                }
            }
        }
    }
}
