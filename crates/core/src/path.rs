// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! File names and paths relative to a root. Both hold bytes because Unix file names don't
//! have to be UTF-8.
// </llm-prose>

#[cfg(windows)]
use crate::wtf8;
use std::{cmp::Ordering, fmt, iter, path::PathBuf, sync::Arc};
#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
#[cfg(windows)]
use std::{ffi::OsString, os::windows::ffi::OsStringExt};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

// <llm-prose>
/// A single file or directory name, such as `main.rs`. It isn't empty, `.`, or `..`, and
/// contains no `/` or NUL bytes.
// </llm-prose>
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(Arc<[u8]>);

impl Name {
    pub fn new(bytes: &[u8]) -> Result<Self, InvalidPath> {
        Self::validate(bytes)?;
        Ok(Self(bytes.into()))
    }

    fn validate(bytes: &[u8]) -> Result<(), InvalidPath> {
        match bytes {
            b"" => Err(InvalidPath::EmptyComponent),
            b"." | b".." => Err(InvalidPath::DotComponent),
            _ if bytes.contains(&b'/') => Err(InvalidPath::SlashInName),
            _ if bytes.contains(&0) => Err(InvalidPath::Nul),
            // <llm-prose>
            // A caller can pass these bytes, and the kernel interprets `a\b` as two names
            // and `a:b` as a stream on `a`.
            // </llm-prose>
            #[cfg(windows)]
            _ if bytes.contains(&b'\\') || bytes.contains(&b':') => {
                Err(InvalidPath::BackslashOrColon)
            }
            #[cfg(windows)]
            _ if !wtf8::is_valid(bytes) => Err(InvalidPath::NotWtf8),
            _ => Ok(()),
        }
    }

    // <llm-prose>
    /// The bytes must come from an existing `Name`. Only debug builds validate them.
    // </llm-prose>
    pub(crate) fn from_valid(bytes: &[u8]) -> Self {
        debug_assert_eq!(Self::validate(bytes), Ok(()), "the bytes were a name before");
        Self(bytes.into())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    // <llm-prose>
    /// Returns a key shared by different _spellings_ of a name.
    ///
    /// Two names share a key if they differ only in:
    ///
    /// - letter case, such as `Readme` and `README`
    /// - Unicode normalization, such as `①` and `1`
    /// - some invisible characters
    ///
    /// Non-UTF-8 bytes are left as they are. A volume may still distinguish names with
    /// equal keys, so use the key to choose which names to look at, never to decide that
    /// they refer to the same file.
    // </llm-prose>
    pub fn spelling_key(&self) -> SpellingKey {
        SpellingKey::new(&self.0)
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.0.escape_ascii())
    }
}

// <llm-prose>
/// The key returned by [`Name::spelling_key`].
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpellingKey(Vec<u8>);

impl SpellingKey {
    fn new(name: &[u8]) -> Self {
        let mut key = Vec::with_capacity(name.len());
        for chunk in name.utf8_chunks() {
            key.extend_from_slice(fold_spelling(chunk.valid()).as_bytes());
            key.extend_from_slice(chunk.invalid());
        }
        Self(key)
    }
}

fn fold_spelling(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    // <llm-prose>
    // These steps must run in this order:
    //
    // 1. `nfkd` must run before case conversion because the uppercase form of the
    //    combining mark `\u{345}` is a letter, so an accent after it has to move in front
    //    of it first.
    // 2. The first lowercasing turns `ẞ` into `ß`, since uppercasing leaves `ẞ`
    //    unchanged.
    // 3. `nfkd` must run again after filtering, because it can't reorder two accents with
    //    an invisible character between them.
    // </llm-prose>
    fold_case(name.nfkd().filter(|c| !is_default_ignorable(*c))).nfkd().collect()
}

fn fold_case<I: Iterator<Item = char>>(chars: I) -> impl Iterator<Item = char> {
    chars
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
}

// <llm-prose>
/// Linux ignores all characters with Unicode's `Default_Ignorable_Code_Point` property
/// when comparing names in a case-insensitive directory.
// </llm-prose>
fn is_default_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
        | '\u{34f}'
        | '\u{61c}'
        | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff0}'..='\u{fff8}'
        | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}'
    )
}

// <llm-prose>
/// A path relative to the root, such as `src/main.rs`. The root itself is empty.
///
/// Paths sort component by component rather than in byte order, so everything inside a
/// directory comes right after it (for example, `a/b` comes before `a.txt`).
// </llm-prose>
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RelPath(Arc<[u8]>);

impl RelPath {
    pub fn root() -> Self {
        // <llm-prose>
        // Exhaustive test threads contend on the single reference count shared by
        // `Arc::default()`, so `testing` builds give each root its own allocation.
        // </llm-prose>
        if cfg!(feature = "testing") {
            Self(Arc::from(&[][..]))
        } else {
            Self(Arc::default())
        }
    }

    pub fn new(bytes: &[u8]) -> Result<Self, InvalidPath> {
        if !bytes.is_empty() {
            for component in bytes.split(|b| *b == b'/') {
                Name::validate(component)?;
            }
        }
        Ok(Self(bytes.into()))
    }

    // <llm-prose>
    /// Normalizes a user-written path relative to the root:
    ///
    /// - `./web//out/` becomes `web/out`.
    /// - `/target` becomes `target`.
    /// - Paths containing `..` fail.
    ///
    /// On Windows, `\` is also a separator.
    // </llm-prose>
    pub fn normalize(path: &[u8]) -> Result<Self, InvalidPath> {
        let is_separator = |b: &u8| *b == b'/' || cfg!(windows) && *b == b'\\';
        let mut normal = Vec::with_capacity(path.len());
        for name in path.split(is_separator) {
            if name.is_empty() || name == b"." {
                continue;
            }
            if !normal.is_empty() {
                normal.push(b'/');
            }
            normal.extend_from_slice(name);
        }
        Self::new(&normal)
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[cfg(unix)]
    pub fn as_path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.0))
    }

    // <llm-prose>
    /// Returns a `PathBuf` ready to join onto a root's path, using `\` as the separator
    /// on Windows.
    // </llm-prose>
    pub fn to_path_buf(&self) -> PathBuf {
        #[cfg(unix)]
        {
            self.as_path().to_owned()
        }
        #[cfg(windows)]
        {
            OsString::from_wide(&self.to_wide()).into()
        }
    }

    // <llm-prose>
    /// Returns the path in 16-bit units with `\` separators for the Windows kernel.
    // </llm-prose>
    #[cfg(windows)]
    pub fn to_wide(&self) -> Vec<u16> {
        let mut wide = wtf8::to_wide(&self.0).expect("a path on Windows is WTF-8");
        for unit in &mut wide {
            if *unit == u16::from(b'/') {
                *unit = u16::from(b'\\');
            }
        }
        wide
    }

    pub fn join(&self, name: &Name) -> Self {
        if self.is_root() {
            return Self(name.0.clone());
        }
        let mut bytes = Vec::with_capacity(self.0.len() + 1 + name.0.len());
        bytes.extend_from_slice(&self.0);
        bytes.push(b'/');
        bytes.extend_from_slice(&name.0);
        Self(bytes.into())
    }

    // <llm-prose>
    /// Returns the parent path and final name, or `None` for the root.
    // </llm-prose>
    pub fn split_last(&self) -> Option<(RelPath, Name)> {
        let parent = self.parent()?;
        let name = if parent.is_root() {
            self.0.clone()
        } else {
            self.0[parent.0.len() + 1..].into()
        };
        Some((parent, Name(name)))
    }

    pub fn parent(&self) -> Option<RelPath> {
        if self.is_root() {
            return None;
        }
        let slash = self.0.iter().rposition(|b| *b == b'/');
        Some(slash.map_or_else(Self::root, |slash| Self(self.0[..slash].into())))
    }

    // <llm-prose>
    /// Yields each ancestor directory from this path's parent up to the root.
    // </llm-prose>
    pub fn ancestors(&self) -> impl Iterator<Item = RelPath> + use<> {
        iter::successors(self.parent(), RelPath::parent)
    }

    // <llm-prose>
    /// Returns `true` if this path equals or lies beneath `ancestor`, matching whole
    /// components (`a/b` is below `a`, but `ab` isn't).
    // </llm-prose>
    pub fn is_at_or_below(&self, ancestor: &RelPath) -> bool {
        PathRef::from(self).is_at_or_below(ancestor)
    }

    // <llm-prose>
    /// Joins two paths: `a` and `b/c` give `a/b/c`.
    // </llm-prose>
    pub fn join_path(&self, path: &RelPath) -> RelPath {
        match (self.is_root(), path.is_root()) {
            (true, _) => path.clone(),
            (_, true) => self.clone(),
            (false, false) => Self([&*self.0, b"/", &*path.0].concat().into()),
        }
    }

    // <llm-prose>
    /// Undoes `join_path`. With `ancestor` as `a`:
    ///
    /// - `a/b/c` gives `b/c`.
    /// - `a` gives the root.
    /// - `ab` gives `None`, because it isn't below `a`.
    // </llm-prose>
    pub fn strip_prefix(&self, ancestor: &RelPath) -> Option<RelPath> {
        if ancestor.is_root() {
            return Some(self.clone());
        }
        PathRef::from(self).strip_prefix(ancestor).map(|rest| Self(rest.into()))
    }

    pub fn spelling_key(&self) -> Vec<SpellingKey> {
        self.components().map(SpellingKey::new).collect()
    }

    pub fn names(&self) -> impl Iterator<Item = Name> {
        self.components().map(|component| Name(component.into()))
    }

    pub fn components(&self) -> impl Iterator<Item = &[u8]> {
        PathRef::from(self).components()
    }
}

impl Ord for RelPath {
    fn cmp(&self, other: &Self) -> Ordering {
        PathRef::from(self).cmp(&other.into())
    }
}

impl PartialOrd for RelPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.0.escape_ascii())
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_root() {
            f.write_str(".")
        } else {
            fmt::Display::fmt(&String::from_utf8_lossy(&self.0), f)
        }
    }
}

// <llm-prose>
/// A borrowed [`RelPath`], so a tree walk can yield paths without allocating.
// </llm-prose>
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PathRef<'a>(&'a [u8]);

impl<'a> PathRef<'a> {
    pub fn as_bytes(self) -> &'a [u8] {
        self.0
    }

    pub fn to_path(self) -> RelPath {
        RelPath(self.0.into())
    }

    // <llm-prose>
    /// See [`RelPath::is_at_or_below`].
    // </llm-prose>
    pub fn is_at_or_below(self, ancestor: &RelPath) -> bool {
        self.strip_prefix(ancestor).is_some()
    }

    // <llm-prose>
    /// See [`RelPath::strip_prefix`]. Returns an empty slice when this path equals
    /// `ancestor`.
    // </llm-prose>
    pub fn strip_prefix(self, ancestor: &RelPath) -> Option<&'a [u8]> {
        if ancestor.is_root() {
            return Some(self.0);
        }
        match self.0.strip_prefix(&*ancestor.0)? {
            [] => Some(&[]),
            [b'/', rest @ ..] => Some(rest),
            _ => None,
        }
    }

    pub fn components(self) -> impl Iterator<Item = &'a [u8]> {
        self.0.split(|b| *b == b'/').filter(|c| !c.is_empty())
    }
}

// <llm-prose>
// Slashes sort before every other byte so range scans over a sorted map can stop at the
// first path outside a directory.
// </llm-prose>
impl Ord for PathRef<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // <llm-prose>
        // Sorted maps compare paths frequently, so we skip equal 8-byte chunks before
        // mapping `/` to `0`.
        // </llm-prose>
        const CHUNK: usize = 8;
        let same_chunks = self
            .0
            .as_chunks::<CHUNK>()
            .0
            .iter()
            .zip(other.0.as_chunks::<CHUNK>().0)
            .take_while(|(a, b)| a == b)
            .count();
        let key = |b: &u8| if *b == b'/' { 0 } else { *b };
        let ours = self.0[same_chunks * CHUNK..].iter().map(key);
        let theirs = other.0[same_chunks * CHUNK..].iter().map(key);
        ours.cmp(theirs)
    }
}

impl PartialOrd for PathRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<'a> From<&'a RelPath> for PathRef<'a> {
    fn from(path: &'a RelPath) -> Self {
        Self(&path.0)
    }
}

impl fmt::Debug for PathRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.0.escape_ascii())
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PathBuilder(Vec<u8>);

impl PathBuilder {
    // <llm-prose>
    /// `name` isn't validated, so it must come from an existing `Name`.
    // </llm-prose>
    pub(crate) fn push(&mut self, name: &[u8]) {
        if !self.0.is_empty() {
            self.0.push(b'/');
        }
        self.0.extend_from_slice(name);
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    // <llm-prose>
    /// `len` must come from an earlier `self.len()` call so no name is cut in half.
    // </llm-prose>
    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    pub(crate) fn as_ref(&self) -> PathRef<'_> {
        PathRef(&self.0)
    }

    pub(crate) fn to_path(&self) -> RelPath {
        self.as_ref().to_path()
    }
}

// <llm-prose>
/// Error when bytes aren't a valid [`Name`] or [`RelPath`].
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidPath {
    #[error("path has an empty component (a leading, trailing or doubled slash)")]
    EmptyComponent,
    #[error("path has a `.` or `..` component; paths must be relative to the root")]
    DotComponent,
    #[error("file name contains a slash")]
    SlashInName,
    #[error("path contains a NUL byte")]
    Nul,
    #[cfg(windows)]
    #[error("file name contains a backslash or a colon")]
    BackslashOrColon,
    #[cfg(windows)]
    #[error("file name isn't WTF-8, so no file on Windows can have it")]
    NotWtf8,
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[hegel::composite]
    fn paths(tc: &TestCase) -> RelPath {
        let bytes = gs::sampled_from(vec![b'a', b'b', b'.', b'-', b'!', 1, 0xff]);
        let names =
            tc.draw(gs::vecs(gs::vecs(bytes).min_size(1).max_size(3)).max_size(4));
        names
            .iter()
            .filter_map(|bytes| Name::new(bytes).ok())
            .fold(RelPath::root(), |path, name| path.join(&name))
    }

    #[hegel::test(test_cases = 5000)]
    fn order_matches_component_order(tc: TestCase) {
        let a = tc.draw(paths());
        let b = tc.draw(paths());
        assert_eq!(a.cmp(&b), a.components().cmp(b.components()));
        // <llm-prose>
        // A long shared prefix exercises chunk skipping in `PathRef::cmp`.
        // </llm-prose>
        let prefix = tc.draw(paths()).join_path(&tc.draw(paths()));
        let long_a = prefix.join_path(&a);
        let long_b = prefix.join_path(&b);
        assert_eq!(long_a.cmp(&long_b), a.cmp(&b));
    }

    #[hegel::test(test_cases = 5000)]
    fn strip_prefix_undoes_join_path(tc: TestCase) {
        let ancestor = tc.draw(paths());
        let below = tc.draw(paths());
        let joined = ancestor.join_path(&below);
        assert!(joined.components().eq(ancestor.components().chain(below.components())));
        assert_eq!(joined.strip_prefix(&ancestor), Some(below.clone()));
        let stripped = below.strip_prefix(&ancestor);
        assert_eq!(stripped.is_some(), below.is_at_or_below(&ancestor));
    }

    #[hegel::test(test_cases = 5000)]
    fn arbitrary_bytes_are_accepted_only_if_they_stay_below_the_root(tc: TestCase) {
        let alphabet = gs::sampled_from(vec![b'a', b'.', b'/', 0, 0xff]);
        let bytes = tc.draw(gs::vecs(alphabet).max_size(8));
        let is_name = |name: &[u8]| {
            !name.is_empty()
                && name != b"."
                && name != b".."
                && !name.contains(&0)
                && (cfg!(unix) || !name.contains(&0xff))
        };
        let valid = bytes.is_empty() || bytes.split(|b| *b == b'/').all(is_name);
        assert_eq!(RelPath::new(&bytes).is_ok(), valid);
    }

    #[hegel::test(test_cases = 5000)]
    fn split_last_undoes_join(tc: TestCase) {
        let path = tc.draw(paths());
        match path.split_last() {
            Some((parent, name)) => {
                assert!(path.is_at_or_below(&parent));
                assert!(!parent.is_at_or_below(&path));
                assert_eq!(parent.join(&name), path);
            }
            None => assert!(path.is_root()),
        }
    }

    #[hegel::test(test_cases = 5000)]
    fn containment_matches_components(tc: TestCase) {
        let a = tc.draw(paths());
        let b = tc.draw(paths());
        let ancestor: Vec<_> = b.components().collect();
        let path: Vec<_> = a.components().collect();
        assert_eq!(a.is_at_or_below(&b), path.starts_with(&ancestor));
    }

    #[test]
    fn spellings_ignore_case_and_normalization() {
        let name = |text: &str| Name::new(text.as_bytes()).expect("name is valid");
        for (a, b, same) in [
            ("Read", "rEAD", true),
            ("read", "reed", false),
            ("\u{e9}t\u{e9}", "E\u{301}TE\u{301}", true),
            ("\u{e9}t\u{e9}", "ete", false),
            ("\u{212a}", "k", true),
            ("\u{3042}", "\u{3044}", false),
            ("\u{df}", "\u{1e9e}", true),
            ("stra\u{df}e", "STRASSE", true),
            ("a\u{200d}b", "ab", true),
            ("\u{ff21}\u{2460}", "a1", true),
            ("\u{3b1}\u{345}\u{301}", "\u{3b1}\u{301}\u{345}", true),
            ("a\u{301}\u{34f}\u{323}", "a\u{301}\u{323}", true),
        ] {
            assert_eq!(
                name(a).spelling_key() == name(b).spelling_key(),
                same,
                "{a} and {b}"
            );
        }
    }

    fn have_the_same_spelling(a: &[u8], b: &[u8]) -> bool {
        let key = |bytes| Name::new(bytes).expect("name is valid").spelling_key();
        key(a) == key(b)
    }

    #[cfg(unix)]
    #[test]
    fn spellings_ignore_case_around_bytes_that_arent_utf8() {
        for (a, b, same) in [
            (&b"A\xff"[..], &b"a\xff"[..], true),
            (b"A\xffB", b"a\xfeb", false),
            (b"\xffREADME", b"\xffreadme", true),
        ] {
            assert_eq!(
                have_the_same_spelling(a, b),
                same,
                "{} and {}",
                a.escape_ascii(),
                b.escape_ascii()
            );
        }
    }

    // <llm-prose>
    // `\xed\xa0\x80` is the WTF-8 encoding of an unpaired surrogate from a Windows name.
    // </llm-prose>
    #[test]
    fn spellings_ignore_case_around_half_a_surrogate_pair() {
        for (a, b, same) in [
            (&b"A\xed\xa0\x80"[..], &b"a\xed\xa0\x80"[..], true),
            (b"A\xed\xa0\x80B", b"a\xed\xa0\x81b", false),
            (b"\xed\xa0\x80README", b"\xed\xa0\x80readme", true),
            (b"\xc3\x89\xed\xa0\x80", b"e\xcc\x81\xed\xa0\x80", true),
        ] {
            assert_eq!(
                have_the_same_spelling(a, b),
                same,
                "{} and {}",
                a.escape_ascii(),
                b.escape_ascii()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejects_names_that_windows_reads_as_paths() {
        for bytes in [&b"c:x"[..], b"a\\b", b"dir/a:b"] {
            assert_eq!(RelPath::new(bytes), Err(InvalidPath::BackslashOrColon));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_are_wtf8() {
        for bytes in [&b"\xff"[..], b"dir/a\xff", b"a\xed\xa0"] {
            assert_eq!(RelPath::new(bytes), Err(InvalidPath::NotWtf8));
        }
        let path = RelPath::new(b"dir/a\xed\xa0\x80/b").expect("the path is valid");
        let expected = [0x64, 0x69, 0x72, 0x5C, 0x61, 0xD800, 0x5C, 0x62];
        assert_eq!(path.to_wide(), expected);
        assert_eq!(RelPath::root().to_wide(), Vec::<u16>::new());
    }

    #[test]
    fn rejects_paths_that_could_leave_the_root() {
        for (bytes, expected) in [
            (&b"/a"[..], InvalidPath::EmptyComponent),
            (b"a/", InvalidPath::EmptyComponent),
            (b"a//b", InvalidPath::EmptyComponent),
            (b"../a", InvalidPath::DotComponent),
            (b"a/./b", InvalidPath::DotComponent),
            (b"a\0b", InvalidPath::Nul),
        ] {
            assert_eq!(RelPath::new(bytes), Err(expected));
        }
    }
}
