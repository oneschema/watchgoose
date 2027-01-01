// SPDX-License-Identifier: MPL-2.0

use watchgoose_core::inotify::Inotify;
use watchgoose_sim::{dirs::SimDirs, inotify::SimInotify, world::SharedWorld};

pub fn inotify(world: SharedWorld) -> Inotify<SimDirs, SimInotify> {
    Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world))
}
