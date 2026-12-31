// SPDX-License-Identifier: MPL-2.0

use watchy_core::store::{HiddenPaths, HiddenPathsId};

// <llm-prose>
/// Controls which paths a watch leaves out.
///
/// The default is [`Ignore::Nothing`].
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub enum Ignore {
    // <llm-prose>
    /// Uses a custom function. The function must not wait for a sync of its own root or
    /// hold a handle to this watch (see [`HiddenPaths::new`]).
    // </llm-prose>
    Function(HiddenPaths),
    // <llm-prose>
    /// Reports every path. This is slow in a large repository because `.git/objects` can
    /// hold more files than the rest of the tree.
    // </llm-prose>
    #[default]
    Nothing,
}

// <llm-prose>
/// Records the `Ignore` setting chosen for a root so the roots' task can check whether a
/// later caller asks for the same one.
///
/// For a function, we store only its ID. A function can hold a `Watchy`, so keeping the
/// function itself would prevent the task from ever ending.
// </llm-prose>
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IgnoreChoice {
    Function(HiddenPathsId),
    Nothing,
}

impl IgnoreChoice {
    pub(crate) fn new(ignore: &Ignore) -> Self {
        match ignore {
            Ignore::Function(function) => Self::Function(function.id()),
            Ignore::Nothing => Self::Nothing,
        }
    }
}
