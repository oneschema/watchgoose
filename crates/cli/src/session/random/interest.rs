// SPDX-License-Identifier: MPL-2.0

use super::disk::{Disk, Entry, Moment, TreePath};
use crate::value::{Object, Value, object};
use hegel::{TestCase, generators as gs};
use std::{collections::BTreeMap, iter};

#[derive(Clone, Debug)]
pub(super) struct Interest {
    pub(super) term: Term,
    pub(super) relative_root: Option<TreePath>,
    pub(super) ignores_case: bool,
    pub(super) has_hashes: bool,
}

#[derive(Clone, Debug)]
pub(super) enum Term {
    True,
    IsFile,
    IsDir,
    LargerThanTen,
    HasSuffix,
    IsNamed,
    IsInD,
    MatchesGlob,
    ChangedSince(OldClock),
    Not(Box<Term>),
    AnyOf(Box<Term>, Box<Term>),
    AllOf(Box<Term>, Box<Term>),
}

#[derive(Clone, Debug)]
pub(super) struct OldClock {
    pub(super) clock: Value,
    pub(super) moment: Moment,
}

#[hegel::composite]
pub(super) fn terms(tc: &TestCase) -> Term {
    let term = |tc: &TestCase| match tc.draw(gs::integers::<u8>().max_value(9)) {
        0..=2 => Term::True,
        3 => Term::IsFile,
        4 => Term::IsDir,
        5 => Term::LargerThanTen,
        6 => Term::HasSuffix,
        7 => Term::IsNamed,
        8 => Term::IsInD,
        _ => Term::MatchesGlob,
    };
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0..=6 => term(tc),
        7 => Term::Not(Box::new(term(tc))),
        8 => Term::AnyOf(Box::new(term(tc)), Box::new(term(tc))),
        _ => Term::AllOf(Box::new(term(tc)), Box::new(term(tc))),
    }
}

#[hegel::composite]
pub(super) fn interests(tc: &TestCase) -> Interest {
    let relative_root = tc.draw(gs::sampled_from(vec![None, None, None, Some("d")]));
    Interest {
        term: tc.draw(terms()),
        relative_root: relative_root.map(TreePath::new),
        ignores_case: tc.draw(gs::weighted_booleans(0.2)),
        has_hashes: tc.draw(gs::weighted_booleans(0.4)),
    }
}

impl Term {
    fn expression(&self) -> Value {
        let texts = |texts: &[&str]| {
            Value::Array(texts.iter().copied().map(Value::text).collect())
        };
        let of_terms = |name: &str, terms: &[&Self]| {
            let terms = terms.iter().map(|term| term.expression());
            Value::Array(iter::once(Value::text(name)).chain(terms).collect())
        };
        match self {
            Self::True => Value::text("true"),
            Self::IsFile => texts(&["type", "f"]),
            Self::IsDir => texts(&["type", "d"]),
            Self::LargerThanTen => {
                let size = [Value::text("size"), Value::text("gt"), Value::Int(10)];
                let size = Value::Array(size.to_vec());
                Value::Array(vec![Value::text("allof"), texts(&["type", "f"]), size])
            }
            Self::HasSuffix => texts(&["suffix", "c"]),
            Self::IsNamed => texts(&["name", "a"]),
            Self::IsInD => texts(&["dirname", "d"]),
            Self::MatchesGlob => texts(&["match", "**/a", "wholename"]),
            Self::ChangedSince(since) => {
                Value::Array(vec![Value::text("since"), since.clock.clone()])
            }
            Self::Not(term) => of_terms("not", &[term]),
            Self::AnyOf(one, other) => of_terms("anyof", &[one, other]),
            Self::AllOf(one, other) => of_terms("allof", &[one, other]),
        }
    }

    // <llm-prose>
    /// Returns `None` if the documentation doesn't say whether an existing file matches.
    // </llm-prose>
    fn matches(&self, file: &File<'_>) -> Option<bool> {
        let File { path, name, entry, disk, ignores_case } = file;
        let is_file = match entry {
            Entry::File { .. } => true,
            Entry::Dir | Entry::Symlink => false,
        };
        let is_a = |name: &str| name == "a" || (*ignores_case && name == "A");
        Some(match self {
            Self::True => true,
            Self::IsFile => is_file,
            Self::IsDir => **entry == Entry::Dir,
            Self::LargerThanTen => match entry {
                Entry::File { contents } => contents.len() > 10,
                Entry::Dir | Entry::Symlink => false,
            },
            Self::HasSuffix => name.basename().ends_with(".c"),
            Self::IsNamed | Self::MatchesGlob => is_a(name.basename()),
            Self::IsInD => name.below(&TreePath::new("d")).is_some(),
            Self::ChangedSince(since) => {
                return disk.has_changed_since(path, since.moment).then_some(true);
            }
            Self::Not(term) => !term.matches(file)?,
            Self::AnyOf(one, other) => {
                let one = one.matches(file);
                let other = other.matches(file);
                if one == Some(true) || other == Some(true) {
                    true
                } else {
                    one? || other?
                }
            }
            Self::AllOf(one, other) => {
                let one = one.matches(file);
                let other = other.matches(file);
                if one == Some(false) || other == Some(false) {
                    false
                } else {
                    one? && other?
                }
            }
        })
    }

    pub(super) fn is_about_names(&self) -> bool {
        match self {
            Self::True
            | Self::HasSuffix
            | Self::IsNamed
            | Self::IsInD
            | Self::MatchesGlob => true,
            Self::IsFile | Self::IsDir | Self::LargerThanTen | Self::ChangedSince(_) => {
                false
            }
            Self::Not(term) => term.is_about_names(),
            Self::AnyOf(one, other) | Self::AllOf(one, other) => {
                one.is_about_names() && other.is_about_names()
            }
        }
    }

    pub(super) fn is_true(&self) -> bool {
        match self {
            Self::True => true,
            Self::IsFile
            | Self::IsDir
            | Self::LargerThanTen
            | Self::HasSuffix
            | Self::IsNamed
            | Self::IsInD
            | Self::MatchesGlob
            | Self::ChangedSince(_)
            | Self::Not(_)
            | Self::AnyOf(..)
            | Self::AllOf(..) => false,
        }
    }

    pub(super) fn has_clock(&self) -> bool {
        match self {
            Self::ChangedSince(_) => true,
            Self::True
            | Self::IsFile
            | Self::IsDir
            | Self::LargerThanTen
            | Self::HasSuffix
            | Self::IsNamed
            | Self::IsInD
            | Self::MatchesGlob => false,
            Self::Not(term) => term.has_clock(),
            Self::AnyOf(one, other) | Self::AllOf(one, other) => {
                one.has_clock() || other.has_clock()
            }
        }
    }
}

struct File<'a> {
    path: &'a TreePath,
    name: &'a TreePath,
    entry: &'a Entry,
    disk: &'a Disk,
    ignores_case: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Expected {
    pub(super) path: TreePath,
    pub(super) entry: Entry,
    pub(super) is_certain: bool,
}

impl Interest {
    pub(super) fn everything() -> Self {
        Self {
            term: Term::True,
            relative_root: None,
            ignores_case: false,
            has_hashes: true,
        }
    }

    // <llm-prose>
    /// A client that looks at the disk itself has to ask for directories too.
    // </llm-prose>
    pub(super) fn of_names(self) -> Self {
        Self { term: Term::True, ..self }
    }

    pub(super) fn filter(&self) -> Object {
        let mut spec = object([
            ("expression", self.term.expression()),
            ("case_sensitive", Value::Bool(!self.ignores_case)),
        ]);
        if let Some(dir) = &self.relative_root {
            spec.insert("relative_root".to_owned(), Value::text(dir.as_str()));
        }
        spec
    }

    pub(super) fn spec(&self) -> Object {
        let mut fields = vec!["name", "exists", "new", "type", "size"];
        if self.has_hashes {
            fields.push("content.sha1hex");
        }
        let mut spec = self.filter();
        let fields = fields.into_iter().map(Value::text).collect();
        spec.insert("fields".to_owned(), Value::Array(fields));
        spec
    }

    pub(super) fn name_of(&self, path: &TreePath) -> Option<TreePath> {
        match &self.relative_root {
            None => Some(path.clone()),
            Some(dir) => path.below(dir),
        }
    }

    pub(super) fn path_of(&self, name: &TreePath) -> TreePath {
        match &self.relative_root {
            None => name.clone(),
            Some(dir) => TreePath::new(&format!("{dir}/{name}")),
        }
    }

    pub(super) fn files_on(&self, disk: &Disk) -> BTreeMap<TreePath, Expected> {
        let files = disk.tree().iter().filter_map(|(path, entry)| {
            let name = self.name_of(path)?;
            let ignores_case = self.ignores_case;
            let file = File { path, name: &name, entry, disk, ignores_case };
            let matches = self.term.matches(&file);
            (matches != Some(false)).then(|| {
                let path = path.clone();
                let entry = entry.clone();
                (name, Expected { path, entry, is_certain: matches.is_some() })
            })
        });
        files.collect()
    }
}
