// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "illumos")]
use crate::illumos::{IllumosDirs, IllumosPort};
#[cfg(target_os = "linux")]
use crate::linux::{LinuxDirs, LinuxInotify};
use crate::{
    convert::errno,
    root::{OpenError, ResolvedRoot},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::OwnedFd,
    io::retry_on_intr,
};
use std::sync::Arc;
use watchy_core::errno::Errno;
#[cfg(target_os = "linux")]
use watchy_core::inotify::Inotify;
#[cfg(target_os = "illumos")]
use watchy_core::ports::Ports;

#[cfg(target_os = "illumos")]
pub type NativePlatform = Ports<IllumosDirs, IllumosPort>;
#[cfg(target_os = "linux")]
pub type NativePlatform = Inotify<LinuxDirs, LinuxInotify>;

#[derive(Debug)]
pub struct Backend {
    pub root: ResolvedRoot,
    pub platform: NativePlatform,
    pub event_sources: Vec<EventSource>,
}

impl Backend {
    #[cfg(target_os = "linux")]
    pub fn open(root: ResolvedRoot) -> Result<Self, OpenError> {
        let inotify = LinuxInotify::new(root.as_path().to_owned())?;
        let event_sources = inotify.event_sources()?;
        let dirs = LinuxDirs::new(root.as_path().to_owned());
        Ok(Self { root, platform: Inotify::new(dirs, inotify), event_sources })
    }

    #[cfg(target_os = "illumos")]
    pub fn open(root: ResolvedRoot) -> Result<Self, OpenError> {
        let port = IllumosPort::new(root.as_path().to_owned())
            .map_err(|source| OpenError::Events { source })?;
        let event_sources = vec![port.event_source()];
        let dirs = IllumosDirs::new(root.as_path().to_owned());
        Ok(Self { root, platform: Ports::new(dirs, port), event_sources })
    }
}

#[derive(Clone, Debug)]
pub struct EventSource {
    pub fd: Arc<OwnedFd>,
    pub kind: SourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Queue,
    // <llm-prose>
    /// Linux's mount table (`/proc/self/mountinfo`).
    ///
    /// It is always readable, and it signals a mount or unmount with `POLLPRI` only once
    /// per open file description.
    // </llm-prose>
    #[cfg(target_os = "linux")]
    MountTable,
}

// <llm-prose>
/// Returns whether `queue` has events waiting, without blocking.
///
/// Don't call this on `SourceKind::MountTable`, because each `poll` consumes its change
/// signal.
// </llm-prose>
pub fn has_events(queue: &OwnedFd) -> Result<bool, Errno> {
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    let mut fds = [PollFd::new(queue, PollFlags::IN)];
    let ready = retry_on_intr(|| poll(&mut fds, Some(&now))).map_err(errno)?;
    Ok(ready > 0)
}
