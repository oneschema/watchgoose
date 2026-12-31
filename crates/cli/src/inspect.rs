// SPDX-License-Identifier: MPL-2.0

use std::fmt;

pub(crate) struct Inspect<A>(pub(crate) Box<dyn FnOnce(&mut A) + Send>);

impl<A> fmt::Debug for Inspect<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inspect").finish_non_exhaustive()
    }
}
