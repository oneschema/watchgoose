// SPDX-License-Identifier: MPL-2.0

use std::{cell::Cell, iter, rc::Rc};
use watchgoose_core::{
    directory_fds::DirectoryFds,
    errno::Errno,
    fsevents::{Cookie, Fsevents, StreamEvent, StreamSys, Wait},
    path::RelPath,
};
use watchgoose_sim::{
    dirs::SimDirs,
    fsevents::SimStream,
    kqueue::SimKqueue,
    world::{SharedWorld, System},
};

// <llm-prose>
/// Builds the macOS platform with no kqueue, so events come only from FSEvents and every
/// directory is uncovered.
// </llm-prose>
pub fn fsevents(world: SharedWorld) -> Fsevents<SimDirs, SimStream, SimKqueue> {
    macos(world, DirectoryFds::at_most(0))
}

pub fn macos(
    world: SharedWorld,
    fds: DirectoryFds,
) -> Fsevents<SimDirs, SimStream, SimKqueue> {
    world.borrow_mut().system = System::MacOs;
    let dirs = SimDirs::new(world.clone());
    let stream = SimStream::new(world.clone());
    let kqueue = (!fds.is_off()).then(|| SimKqueue::new(world));
    Fsevents::new(dirs, stream, kqueue, fds)
}

// <llm-prose>
/// Creates a second macOS watch of the same tree that shares the registered-directory
/// limit with [`macos`] when given the same `fds`.
///
/// We give it a [`SilentStream`] instead of a [`SimStream`] because the simulated kernel
/// has only one FSEvents queue, so a second [`SimStream`] would consume the first watch's
/// events.
// </llm-prose>
pub fn neighbor(
    world: SharedWorld,
    fds: DirectoryFds,
) -> Fsevents<SimDirs, SilentStream, SimKqueue> {
    let dirs = SimDirs::new(world.clone());
    let stream = SilentStream { world: world.clone(), last: Cookie(0) };
    Fsevents::new(dirs, stream, Some(SimKqueue::new(world)), fds)
}

#[derive(Debug)]
pub struct SilentStream {
    world: SharedWorld,
    last: Cookie,
}

impl StreamSys for SilentStream {
    fn create_cookie(&mut self) -> Result<Cookie, Errno> {
        // <llm-prose>
        // We take and drop a file descriptor so creating a cookie fails when none are
        // free.
        // </llm-prose>
        drop(self.world.borrow().take_descriptor()?);
        self.last.0 += 1;
        Ok(self.last)
    }

    fn remove_cookie(&mut self, _cookie: Cookie) {}

    fn wait_events(&mut self, events: &mut Vec<StreamEvent>) -> Wait {
        events.push(StreamEvent::Cookie(self.last));
        Wait::Received
    }

    fn arrived_events(&mut self, _events: &mut Vec<StreamEvent>) {}
}

// <llm-prose>
/// An FSEvents stream that keeps delivering change events and never delivers the cookie,
/// so only the event-count limit ends the wait.
// </llm-prose>
#[derive(Debug, Default)]
pub struct BusyStream {
    pub waits: Rc<Cell<usize>>,
}

impl StreamSys for BusyStream {
    fn create_cookie(&mut self) -> Result<Cookie, Errno> {
        Ok(Cookie(1))
    }

    fn remove_cookie(&mut self, _cookie: Cookie) {}

    fn wait_events(&mut self, events: &mut Vec<StreamEvent>) -> Wait {
        self.waits.set(self.waits.get() + 1);
        events.extend(iter::repeat_n(StreamEvent::Changed(RelPath::root()), 1_000));
        Wait::Received
    }

    fn arrived_events(&mut self, _events: &mut Vec<StreamEvent>) {}
}
