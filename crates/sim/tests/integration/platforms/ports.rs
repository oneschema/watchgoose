// SPDX-License-Identifier: MPL-2.0

use watchy_core::ports::Ports;
use watchy_sim::{
    dirs::SimDirs,
    fs::InodeReuse,
    ports::SimPorts,
    world::{SharedWorld, System},
};

pub fn ports(world: SharedWorld) -> Ports<SimDirs, SimPorts> {
    // <llm-prose>
    // On illumos, watchy sometimes detects a new file only by its inode number or ctime,
    // so the simulator normally avoids reusing both from a deleted file (see
    // `InodeReuse::WithNewTimestamp`).
    // </llm-prose>
    world.borrow_mut().fs.inode_reuse = InodeReuse::WithNewTimestamp;
    world.borrow_mut().system = System::Illumos;
    Ports::new(SimDirs::new(world.clone()), SimPorts::new(world))
}
