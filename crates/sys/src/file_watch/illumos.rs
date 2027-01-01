// SPDX-License-Identifier: MPL-2.0

use super::imp::{CHECK_INTERVAL, stat};
use crate::{
    backend::EventSource,
    convert::{self, errno},
    illumos::{IllumosPort, SEARCH, event_support},
};
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, Mode, OFlags, fstat, open, statat},
    io::Errno as RawErrno,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use watchgoose_core::{
    dirs::EventSupport,
    errno::Errno,
    file_watch::{
        DirectoryRule, EventRules, EventsLost, FileEvent, FileEventKind, FilePath,
        FileQueue, FileSys, LastLink, Opened, Rules,
    },
    path::{Name, RelPath},
    ports::{AssociationId, FailedAllocations, FoundBy, PortEventKind, PortSys, Target},
    stat::{FileKind, Stat, Timestamp},
};

// <llm-prose>
/// A watched object on illumos.
///
/// illumos can't open a symlink itself, so `Symlink` stores the name in its open parent
/// directory.
// </llm-prose>
#[derive(Clone, Debug)]
pub enum Object {
    File(Arc<OwnedFd>),
    Symlink { directory: Arc<OwnedFd>, name: Name },
    Unopened,
}

#[derive(Debug)]
pub struct FileCalls;

impl FileCalls {
    fn open_link(path: &FilePath) -> Result<Opened<Object>, Errno> {
        let (parent, name) = path.split_last().ok_or(errno(RawErrno::INVAL))?;
        let flags = SEARCH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let directory = open(parent.as_bytes(), flags, Mode::empty()).map_err(errno)?;
        let raw = statat(&directory, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW);
        let stat = convert::stat(&raw.map_err(errno)?);
        let has_events = event_support(&directory) == Ok(EventSupport::Local);
        let object = Object::Symlink { directory: Arc::new(directory), name };
        Ok(Opened { object, stat, has_events })
    }

    fn open_target(path: &FilePath) -> Result<Opened<Object>, Errno> {
        let stat = stat(path, LastLink::Follow)?;
        let access = match stat.kind {
            FileKind::File => OFlags::RDONLY,
            FileKind::Dir => SEARCH | OFlags::DIRECTORY,
            FileKind::Symlink
            | FileKind::Fifo
            | FileKind::Socket
            | FileKind::CharDevice
            | FileKind::BlockDevice
            | FileKind::Door
            | FileKind::Unknown => {
                return Ok(Opened { object: Object::Unopened, stat, has_events: false });
            }
        };
        // <llm-prose>
        // The file may have been replaced by a FIFO or terminal since the stat.
        // </llm-prose>
        let flags = access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let file = match open(path.as_bytes(), flags, Mode::empty()) {
            Ok(file) => file,
            Err(RawErrno::ACCESS | RawErrno::PERM) => {
                return Ok(Opened { object: Object::Unopened, stat, has_events: false });
            }
            Err(error) => return Err(errno(error)),
        };
        let stat = convert::stat(&fstat(&file).map_err(errno)?);
        let has_events = event_support(&file) == Ok(EventSupport::Local);
        Ok(Opened { object: Object::File(Arc::new(file)), stat, has_events })
    }
}

impl FileSys for FileCalls {
    type Object = Object;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn stat(&mut self, path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
        stat(path, last)
    }

    fn open(&mut self, path: &FilePath, last: LastLink) -> Result<Opened<Object>, Errno> {
        match last {
            LastLink::Follow => Self::open_target(path),
            LastLink::Keep => Self::open_link(path),
        }
    }

    fn stat_in(&mut self, directory: &Object, name: &Name) -> Result<Stat, Errno> {
        let Object::File(directory) = directory else {
            return Err(errno(RawErrno::NOTDIR));
        };
        let raw = statat(directory, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW);
        Ok(convert::stat(&raw.map_err(errno)?))
    }
}

#[derive(Debug)]
pub struct NativeQueue {
    port: IllumosPort,
    next: u64,
    // <llm-prose>
    /// `None` if the counter can't be read, such as in a chroot. Without it, we can't
    /// tell if the system had no memory for an association or event.
    // </llm-prose>
    failures: Option<FailedAllocations>,
}

impl NativeQueue {
    pub fn new() -> Result<Self, Errno> {
        let mut port = IllumosPort::new(PathBuf::from("/"))?;
        let failures = port.failed_allocations().ok();
        Ok(Self { port, next: 0, failures })
    }

    pub fn event_source(&self) -> Option<EventSource> {
        Some(self.port.event_source())
    }
}

impl FileQueue for NativeQueue {
    type Object = Object;
    type Watch = AssociationId;

    fn rules(&self) -> Rules {
        let events = EventRules {
            directory: DirectoryRule::Always,
            watches_link: true,
            reports_writes: true,
            fires_once: true,
            read_rest: Duration::ZERO,
        };
        Rules { check_interval: CHECK_INTERVAL, events: Some(events) }
    }

    fn register(
        &mut self,
        opened: Opened<Object>,
        current: Option<AssociationId>,
    ) -> Result<AssociationId, Errno> {
        let (dir, name) = match &opened.object {
            Object::File(file) => (&**file, None),
            Object::Symlink { directory, name } => (&**directory, Some(name)),
            Object::Unopened => return Err(errno(RawErrno::ACCESS)),
        };
        if self.failures.is_none() {
            return Err(errno(RawErrno::NOTSUP));
        }
        let id = current.unwrap_or_else(|| {
            self.next += 1;
            AssociationId(self.next)
        });
        let target = Target { dir, name, path: &RelPath::root() };
        let error = match self.port.associate(id, target, &opened.stat) {
            Ok(FoundBy::Directory)
                if self.port.failed_allocations().ok() == self.failures =>
            {
                return Ok(id);
            }
            Ok(FoundBy::Directory) => errno(RawErrno::AGAIN),
            // <llm-prose>
            // Without `/proc`, the port associates by path starting at `/`, so it doesn't
            // associate our file.
            // </llm-prose>
            Ok(FoundBy::Path) => errno(RawErrno::NOTSUP),
            Err(error) => error,
        };
        if current.is_none() {
            self.port.dissociate(id);
        }
        Err(error)
    }

    fn capacity(&self) -> Option<usize> {
        Some(self.port.capacity())
    }

    fn release(&mut self, watch: AssociationId) {
        self.port.dissociate(watch);
    }

    fn read(
        &mut self,
        events: &mut Vec<FileEvent<AssociationId>>,
    ) -> Result<(), EventsLost> {
        // <llm-prose>
        // This loop terminates because each association fires once and nothing renews it
        // here.
        // </llm-prose>
        let mut read = Vec::new();
        while self.port.read_events(&mut read).map_err(|_| EventsLost)? > 0 {}
        events.extend(read.into_iter().map(|event| {
            let kind = match event.kind {
                PortEventKind::Modified => FileEventKind::Written,
                PortEventKind::AttributesOnly
                | PortEventKind::Detached
                | PortEventKind::MountChanged => FileEventKind::Other,
            };
            FileEvent { watch: event.id, kind }
        }));
        let before = self.failures;
        self.failures = self.port.failed_allocations().ok();
        if before == self.failures { Ok(()) } else { Err(EventsLost) }
    }
}
