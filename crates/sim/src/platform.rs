// SPDX-License-Identifier: MPL-2.0

use watchy_core::{path::RelPath, platform::Platform, ports::AssociationId};

pub trait SimPlatform: Platform {
    // <llm-prose>
    /// Returns whether watchy has registered the directory at `path` on macOS, or `false`
    /// on other operating systems.
    ///
    /// For a registered directory, the kernel posts a note to the kqueue for a change in
    /// that directory before the system call that makes the change returns.
    // </llm-prose>
    fn reports_names(&self, _path: &RelPath) -> bool {
        false
    }

    fn association_id(&self, _path: &RelPath) -> Option<AssociationId> {
        None
    }

    fn is_settled(&self, _path: &RelPath) -> bool {
        false
    }

    // <llm-prose>
    /// Returns the path watchy would look at for an event with this ID, or `None` if
    /// watchy would ignore it.
    // </llm-prose>
    fn path_of(&self, _id: AssociationId) -> Option<&RelPath> {
        None
    }
}
