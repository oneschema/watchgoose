// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    system::{HAS_BACKSLASH_SEPARATORS, bytes_of},
};
use gander::{InvalidPath, PathRef, RelPath};
use std::{borrow::Cow, collections::HashSet, fmt, path::Path};
use watchgoose_sys::CaseSensitivity;

// <llm-prose>
/// A file or directory path relative to a query's `relative_root`, as shown in answers to
/// clients.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileName<'a>(&'a [u8]);

impl<'a> FileName<'a> {
    pub fn new(path: PathRef<'a>, relative_root: &RelPath) -> Option<Self> {
        path.strip_prefix(relative_root).filter(|name| !name.is_empty()).map(Self)
    }

    pub fn as_bytes(self) -> &'a [u8] {
        self.0
    }

    pub fn basename(self) -> &'a [u8] {
        let slash = self.0.iter().rposition(|b| *b == b'/');
        slash.map_or(self.0, |slash| &self.0[slash + 1..])
    }

    // <llm-prose>
    /// Counts directories between `dir` and this path (0 for a direct child), returning
    /// `None` if this path isn't below `dir`.
    // </llm-prose>
    pub fn depth_below(self, dir: &DirName, case: CaseSensitivity) -> Option<usize> {
        let rest = if dir.0.is_empty() {
            self.0
        } else {
            let (start, rest) = self.0.split_at_checked(dir.0.len())?;
            rest.strip_prefix(b"/")
                .filter(|_| NamePart(start).is_same(NamePart(&dir.0), case))?
        };
        Some(rest.iter().filter(|b| **b == b'/').count())
    }
}

impl fmt::Display for FileName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        String::from_utf8_lossy(self.0).fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirName(Vec<u8>);

impl DirName {
    pub fn new(name: &[u8]) -> Self {
        let ClientPath(name) = ClientPath::new(name);
        let len = name.iter().rposition(|b| *b != b'/').map_or(0, |last| last + 1);
        Self(name[..len].to_vec())
    }
}

// <llm-prose>
/// A path or any slice of one, even a single byte. Use `is_same` to compare values,
/// because `==` is always case-sensitive.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamePart<'a>(pub &'a [u8]);

impl NamePart<'_> {
    // <llm-prose>
    /// `Insensitive` ignores case only for ASCII letters, even on volumes that treat `é`
    /// and `É` as equal. Watchman does the same, so don't use the volume's case rules
    /// here.
    // </llm-prose>
    pub fn is_same(self, other: NamePart<'_>, case: CaseSensitivity) -> bool {
        match case {
            CaseSensitivity::Sensitive => self.0 == other.0,
            CaseSensitivity::Insensitive => self.0.eq_ignore_ascii_case(other.0),
        }
    }
}

// <llm-prose>
/// Suffixes from a query's `suffix` term or `suffix` field.
///
/// A suffix is everything in the basename after any dot, so `src/x.tar.gz` matches `gz`
/// and `tar.gz` but not `tar`. As in Watchman, matching ignores case even in
/// case-sensitive queries.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuffixSet {
    sorted: Vec<Vec<u8>>,
}

impl SuffixSet {
    pub fn new(suffixes: &[&[u8]]) -> Self {
        let mut sorted: Vec<_> =
            suffixes.iter().map(|suffix| suffix.to_ascii_lowercase()).collect();
        sorted.sort_unstable();
        Self { sorted }
    }

    pub fn matches(&self, name: FileName<'_>) -> bool {
        let name = name.basename();
        let mut dots = name.iter().enumerate().filter(|(_, b)| **b == b'.');
        dots.any(|(dot, _)| {
            let end = || name[dot + 1..].iter().map(u8::to_ascii_lowercase);
            self.sorted.binary_search_by(|known| known.iter().copied().cmp(end())).is_ok()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameSet {
    names: HashSet<Vec<u8>>,
    case: CaseSensitivity,
}

impl NameSet {
    pub fn new(names: &[&[u8]], case: CaseSensitivity) -> Self {
        let mut set = Self { names: HashSet::new(), case };
        for name in names {
            set.insert(name);
            // <llm-prose>
            // Watchman converts backslashes to forward slashes for Windows paths, but
            // Unix file names can contain backslashes, so we insert both forms.
            // </llm-prose>
            set.insert(&ClientPath::with_forward_slashes(name).0);
        }
        set
    }

    fn insert(&mut self, name: &[u8]) {
        self.names.insert(match self.case {
            CaseSensitivity::Sensitive => name.to_vec(),
            CaseSensitivity::Insensitive => name.to_ascii_lowercase(),
        });
    }

    pub fn contains(&self, name: &[u8]) -> bool {
        match self.case {
            CaseSensitivity::Sensitive => self.names.contains(name),
            CaseSensitivity::Insensitive => {
                self.names.contains(&name.to_ascii_lowercase())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientPath<'a>(Cow<'a, [u8]>);

impl<'a> ClientPath<'a> {
    pub fn new(path: &'a [u8]) -> Self {
        if HAS_BACKSLASH_SEPARATORS {
            Self::with_forward_slashes(path)
        } else {
            Self(Cow::Borrowed(path))
        }
    }

    pub fn with_forward_slashes(path: &'a [u8]) -> Self {
        if !path.contains(&b'\\') {
            return Self(Cow::Borrowed(path));
        }
        let slashes = path.iter().map(|b| if *b == b'\\' { b'/' } else { *b });
        Self(Cow::Owned(slashes.collect()))
    }

    pub fn normalize(&self) -> Result<RelPath, InvalidPath> {
        RelPath::normalize(&self.0)
    }
}

impl fmt::Display for ClientPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        String::from_utf8_lossy(&self.0).fmt(f)
    }
}

pub fn relative_path(root: &Path, path: &Path) -> Result<RelPath, CommandError> {
    let relative = path.strip_prefix(root).expect("the root is above this path");
    let relative = ClientPath::new(&bytes_of(relative.as_os_str())).normalize();
    relative.map_err(|error| {
        CommandError::validation(format!("{} can't be a path: {error}", path.display()))
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn path(text: &str) -> RelPath {
        RelPath::new(text.as_bytes()).expect("path is valid")
    }

    #[test]
    fn names_are_relative_to_the_relative_root() {
        for (text, root, expected) in [
            ("a/b", "", Some("a/b")),
            ("a/b", "a", Some("b")),
            ("a", "a", None),
            ("", "", None),
            ("ab/c", "a", None),
            ("b", "a", None),
        ] {
            let path = path(text);
            let name = FileName::new((&path).into(), &self::path(root));
            let name = name.map(FileName::as_bytes);
            assert_eq!(name, expected.map(str::as_bytes), "{text} below {root}");
        }
    }

    #[test]
    fn depth_counts_the_directories_in_between() {
        let path = path("src/lib/a.c");
        let name =
            FileName::new((&path).into(), &RelPath::root()).expect("it isn't the root");
        for (dir, case, expected) in [
            ("", CaseSensitivity::Sensitive, Some(2)),
            ("src//", CaseSensitivity::Sensitive, Some(1)),
            ("src/lib", CaseSensitivity::Sensitive, Some(0)),
            ("SRC/lib", CaseSensitivity::Sensitive, None),
            ("SRC/lib", CaseSensitivity::Insensitive, Some(0)),
            ("src/li", CaseSensitivity::Sensitive, None),
            ("src/lib/a.c", CaseSensitivity::Sensitive, None),
        ] {
            let dir = DirName::new(dir.as_bytes());
            assert_eq!(name.depth_below(&dir, case), expected, "{dir:?}");
        }
    }

    #[test]
    fn suffixes_follow_a_dot() {
        let path = path("a.b/x.tar.GZ");
        let name =
            FileName::new((&path).into(), &RelPath::root()).expect("it isn't the root");
        for (suffix, expected) in
            [("gz", true), ("tar.gz", true), ("z", false), ("x.tar.gz", false)]
        {
            let suffixes = SuffixSet::new(&[b"RS", suffix.as_bytes(), b"c"]);
            assert_eq!(suffixes.matches(name), expected, "{suffix:?}");
        }
    }
}
