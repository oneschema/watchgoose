// SPDX-License-Identifier: MPL-2.0

use gander::view::View;
use std::{ops::Deref, sync::Arc};

// <llm-prose>
/// A request gets this view from its own sync and must pass it through every step of
/// answering.
///
/// `Root::view` returns a plain `View` so it can't be used here by mistake. That view can
/// come from a later sync that failed partway through and lacks files that exist.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Snapshot(Arc<View>);

impl Snapshot {
    pub(super) fn new(view: Arc<View>) -> Self {
        Self(view)
    }

    pub(super) fn into_view(self) -> Arc<View> {
        self.0
    }
}

impl Deref for Snapshot {
    type Target = View;

    fn deref(&self) -> &View {
        &self.0
    }
}
