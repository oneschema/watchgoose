// SPDX-License-Identifier: MPL-2.0

use std::{collections::BTreeSet, io, path::Path};
use watchgoose_core::path::RelPath;

// <llm-prose>
/// Only Linux has mount namespaces, so there is nothing to compare on other systems.
// </llm-prose>
pub fn mount_points_below(_root: &Path) -> io::Result<BTreeSet<RelPath>> {
    Ok(BTreeSet::new())
}
