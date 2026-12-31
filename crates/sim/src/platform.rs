// SPDX-License-Identifier: MPL-2.0

use watchy_core::{path::RelPath, platform::Platform, ports::AssociationId};

pub trait SimPlatform: Platform {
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
