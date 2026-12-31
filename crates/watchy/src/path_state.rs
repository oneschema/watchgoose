// SPDX-License-Identifier: MPL-2.0

mod on_disk;

use watchy_core::{errno::Errno, stat::Stat, store::State};

// <llm-prose>
/// The state of a path that exists.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathState {
    // <llm-prose>
    /// Watchy read the path's metadata and, for a directory, listed it.
    // </llm-prose>
    Known { stat: Stat },
    // <llm-prose>
    /// Watchy read the directory's metadata, but couldn't list it.
    // </llm-prose>
    UnreadableDir { stat: Stat, error: Errno },
    // <llm-prose>
    /// The path exists, but reading its metadata failed.
    // </llm-prose>
    Unknown { error: Errno },
}

impl PathState {
    pub(crate) fn new(state: State) -> Self {
        match state {
            State::Leaf { stat, .. } | State::Dir { stat, .. } => Self::Known { stat },
            State::UnreadableDir { stat, error, .. } => {
                Self::UnreadableDir { stat, error }
            }
            State::StatFailed(error) => Self::Unknown { error },
        }
    }

    pub fn stat(&self) -> Option<&Stat> {
        match self {
            Self::Known { stat } | Self::UnreadableDir { stat, .. } => Some(stat),
            Self::Unknown { .. } => None,
        }
    }
}
