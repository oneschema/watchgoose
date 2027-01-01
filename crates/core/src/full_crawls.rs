// SPDX-License-Identifier: MPL-2.0

use crate::path::RelPath;

// <llm-prose>
/// Which directories a watch accepts when their file system doesn't report every change,
/// such as NFS, FUSE, or vfat. Every query has to read the whole directory.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FullCrawls {
    // <llm-prose>
    /// Accepts none. The watch is refused, or ends if watchy finds such a directory
    /// later. Ignored directories don't count, because watchy doesn't open them.
    // </llm-prose>
    #[default]
    Refuse,
    // <llm-prose>
    /// Accepts only directories below the root, which is usually where something is
    /// mounted.
    // </llm-prose>
    AllowNested,
    // <llm-prose>
    /// Accepts both the root and directories below it.
    // </llm-prose>
    Allow,
}

impl FullCrawls {
    pub fn refuses(self, path: &RelPath) -> bool {
        match self {
            Self::Refuse => true,
            Self::AllowNested => path.is_root(),
            Self::Allow => false,
        }
    }
}
