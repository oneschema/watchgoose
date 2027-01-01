// SPDX-License-Identifier: MPL-2.0

use crate::{
    check::Checker,
    fs::ino_of,
    path::SimPath,
    platform::SimPlatform,
    world::{System, World},
};
use watchgoose_core::{engine::Difference, path::RelPath, stat::Ino};

impl<P: SimPlatform> Checker<P> {
    pub(super) fn check_watches(&self) -> Result<(), String> {
        let world = self.world.borrow();
        match world.system {
            System::Linux => {}
            System::MacOs | System::Illumos | System::Windows => return Ok(()),
        }
        for (path, state) in self.store.dirs() {
            let Some(known) = self.known_ino(&path) else { continue };
            let is_there = !self.is_replaced(&world, &path)
                && !path.ancestors().any(|dir| self.is_replaced(&world, &dir));
            if is_there
                && state.error().is_none()
                && !self.is_unopened(&path)
                && !self.engine.will_find(&path, Difference::Names)
                && !world.inotify.is_watched_as(known, &path)
            {
                return Err(format!("{path:?} isn't watched, and gander can't know"));
            }
        }
        Ok(())
    }

    pub(super) fn is_replaced(&self, world: &World, path: &RelPath) -> bool {
        world.fs.resolve(&SimPath::in_root(path)).ok() != self.known_ino(path)
    }

    fn known_ino(&self, path: &RelPath) -> Option<Ino> {
        Some(ino_of(self.store.get(path)?.stat()?.id))
    }
}
