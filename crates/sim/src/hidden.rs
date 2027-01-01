// SPDX-License-Identifier: MPL-2.0

use watchgoose_core::{path::RelPath, store::Visibility};

#[derive(Clone, Debug)]
pub(crate) struct Hidden {
    pub(crate) path: RelPath,
    pub(crate) visibility: Visibility,
}

impl Hidden {
    pub(crate) fn is_reported(&self, path: &RelPath) -> bool {
        match self.visibility {
            Visibility::Reported => true,
            Visibility::ContentsHidden => {
                *path == self.path || !path.is_at_or_below(&self.path)
            }
            Visibility::Hidden | Visibility::HiddenWithContents => {
                !path.is_at_or_below(&self.path)
            }
        }
    }
}
