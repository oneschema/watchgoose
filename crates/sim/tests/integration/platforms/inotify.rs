// SPDX-License-Identifier: MPL-2.0

use watchy_core::inotify::Inotify;
use watchy_sim::{dirs::SimDirs, inotify::SimInotify, world::SharedWorld};

pub fn inotify(world: SharedWorld) -> Inotify<SimDirs, SimInotify> {
    Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world))
}
