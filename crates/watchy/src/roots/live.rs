// SPDX-License-Identifier: MPL-2.0

use super::actor::Root;
use iddqd::IdOrdMap;

// <llm-prose>
/// `RootsActor` isn't notified when a root crashes, so this wrapper exposes the map only
/// through `live`, which drops ended roots first.
// </llm-prose>
#[derive(Default)]
pub(super) struct LiveRoots(IdOrdMap<Root>);

impl LiveRoots {
    pub(super) fn live(&mut self) -> &mut IdOrdMap<Root> {
        self.0.retain(|root| root.is_live());
        &mut self.0
    }
}
