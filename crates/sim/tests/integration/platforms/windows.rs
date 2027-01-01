// SPDX-License-Identifier: MPL-2.0

use watchgoose_core::windows::Windows;
use watchgoose_sim::{
    windows::SimWindows,
    world::{SharedWorld, System},
};

pub fn windows(world: SharedWorld) -> Windows<SimWindows> {
    Windows::new(sim_windows(world))
}

pub fn sim_windows(world: SharedWorld) -> SimWindows {
    world.borrow_mut().system = System::Windows;
    world.borrow_mut().fs.keeps_given_spelling = true;
    SimWindows::new(world)
}
