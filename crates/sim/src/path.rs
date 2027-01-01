// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Paths in the simulated file system.
//!
//! The root of the simulated file system is called the _top_. `World::new` creates two
//! directories in it: `root`, which is watched, and `out`, which isn't.
// </llm-prose>

use std::fmt;
use watchgoose_core::path::{Name, RelPath};

// <llm-prose>
/// A path relative to the top directory, such as `root/src/a`, which gander calls
/// `src/a`.
// </llm-prose>
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimPath(RelPath);

thread_local! {
    static ROOT: SimPath = SimPath::from("root");
}

impl SimPath {
    pub fn top() -> Self {
        Self(RelPath::root())
    }

    pub fn root() -> Self {
        ROOT.with(Self::clone)
    }

    pub fn in_root(path: &RelPath) -> Self {
        Self(ROOT.with(|root| root.0.join_path(path)))
    }

    pub fn relative_to_root(&self) -> Option<RelPath> {
        ROOT.with(|root| self.relative_to(root))
    }

    pub fn relative_to(&self, ancestor: &Self) -> Option<RelPath> {
        self.0.strip_prefix(&ancestor.0)
    }

    pub fn join(&self, name: &Name) -> Self {
        Self(self.0.join(name))
    }

    pub fn split_last(&self) -> Option<(Self, Name)> {
        self.0.split_last().map(|(parent, name)| (Self(parent), name))
    }

    pub fn is_at_or_below(&self, ancestor: &Self) -> bool {
        self.0.is_at_or_below(&ancestor.0)
    }

    // <llm-prose>
    /// Returns this path relative to the top directory. For a path to pass to gander, use
    /// `relative_to_root`.
    // </llm-prose>
    pub fn as_rel_path(&self) -> &RelPath {
        &self.0
    }
}

impl From<&str> for SimPath {
    fn from(path: &str) -> Self {
        Self(RelPath::new(path.as_bytes()).expect("simulated paths are valid"))
    }
}

impl From<String> for SimPath {
    fn from(path: String) -> Self {
        path.as_str().into()
    }
}

impl fmt::Debug for SimPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
