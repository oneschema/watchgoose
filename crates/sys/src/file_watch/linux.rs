// SPDX-License-Identifier: MPL-2.0

use super::imp::{CHECK_INTERVAL, stat};
use crate::{
    backend::{EventSource, SourceKind},
    convert::{self, errno},
    linux::{event_support, magic_link},
};
use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, Mode, OFlags, fstat,
        inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        open, statat,
    },
    io::{Errno as RawErrno, ioctl_fionread},
};
use std::{mem::MaybeUninit, sync::Arc, time::Duration};
use watchgoose_core::{
    dirs::EventSupport,
    errno::Errno,
    file_watch::{
        DirectoryRule, EventRules, EventsLost, FileEvent, FileEventKind, FilePath,
        FileQueue, FileSys, LastLink, Opened, Rules,
    },
    inotify::Wd,
    path::Name,
    stat::{FileKind, Stat, Timestamp},
};

#[derive(Debug)]
pub struct FileCalls;

impl FileSys for FileCalls {
    type Object = Arc<OwnedFd>;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn stat(&mut self, path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
        stat(path, last)
    }

    fn open(
        &mut self,
        path: &FilePath,
        last: LastLink,
    ) -> Result<Opened<Arc<OwnedFd>>, Errno> {
        // <llm-prose>
        // `O_PATH` avoids blocking on a FIFO and works without read permission.
        // </llm-prose>
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let flags = match last {
            LastLink::Follow => flags,
            LastLink::Keep => flags | OFlags::NOFOLLOW,
        };
        let object = open(path.as_bytes(), flags, Mode::empty()).map_err(errno)?;
        let stat = convert::stat(&fstat(&object).map_err(errno)?);
        let has_events = event_support(&object) == Ok(EventSupport::Local);
        Ok(Opened { object: Arc::new(object), stat, has_events })
    }

    fn stat_in(&mut self, dir: &Arc<OwnedFd>, name: &Name) -> Result<Stat, Errno> {
        let raw = statat(dir, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW);
        Ok(convert::stat(&raw.map_err(errno)?))
    }
}

#[derive(Debug)]
pub struct NativeQueue(Arc<OwnedFd>);

impl NativeQueue {
    pub fn new() -> Result<Self, Errno> {
        let inotify = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC);
        Ok(Self(Arc::new(inotify.map_err(errno)?)))
    }

    pub fn event_source(&self) -> Option<EventSource> {
        Some(EventSource { fd: self.0.clone(), kind: SourceKind::Queue })
    }

    fn read_waiting(&self, events: &mut Vec<FileEvent<Wd>>) -> Result<(), RawErrno> {
        let waiting = ioctl_fionread(&self.0)?;
        if waiting == 0 {
            return Ok(());
        }
        // <llm-prose>
        // We drain everything waiting in one read, adding extra room because the reader
        // can skip a few bytes for alignment.
        // </llm-prose>
        let size = usize::try_from(waiting).expect("the queue fits in memory");
        let mut buffer = vec![MaybeUninit::uninit(); size + align_of::<u32>()];
        let mut reader = inotify::Reader::new(&self.0, &mut buffer);
        loop {
            let event = reader.next()?;
            let flags = event.events();
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                return Err(RawErrno::OVERFLOW);
            }
            let name = event.file_name().map(|name| Name::new(name.to_bytes()));
            let kind = match name {
                Some(name) => {
                    let name = name.map_err(|_| RawErrno::IO)?;
                    if flags.contains(ReadFlags::ATTRIB) {
                        FileEventKind::EntryChanged(name)
                    } else {
                        FileEventKind::NameChanged(name)
                    }
                }
                None if flags.contains(ReadFlags::MODIFY) => FileEventKind::Written,
                None => FileEventKind::Other,
            };
            events.push(FileEvent { watch: Wd(event.wd()), kind });
            if reader.is_buffer_empty() {
                return Ok(());
            }
        }
    }
}

impl FileQueue for NativeQueue {
    type Object = Arc<OwnedFd>;
    type Watch = Wd;

    fn rules(&self) -> Rules {
        let events = EventRules {
            directory: DirectoryRule::Always,
            watches_link: false,
            reports_writes: true,
            fires_once: false,
            read_rest: Duration::from_millis(10),
        };
        Rules { check_interval: CHECK_INTERVAL, events: Some(events) }
    }

    fn register(
        &mut self,
        opened: Opened<Arc<OwnedFd>>,
        _current: Option<Wd>,
    ) -> Result<Wd, Errno> {
        let itself = WatchFlags::ATTRIB | WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF;
        // <llm-prose>
        // Several files can share an inotify watch, and each call replaces its mask, so
        // the mask must depend only on what is watched.
        // </llm-prose>
        let mask = if opened.stat.kind == FileKind::Dir {
            itself | WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVE
        } else {
            // <llm-prose>
            // Writes through `mmap` show up only when the file is closed.
            // </llm-prose>
            itself | WatchFlags::MODIFY | WatchFlags::CLOSE_WRITE
        };
        let path = magic_link(&opened.object);
        inotify::add_watch(&self.0, path, mask).map(Wd).map_err(errno)
    }

    fn release(&mut self, Wd(watch): Wd) {
        // <llm-prose>
        // If the file was deleted, the kernel has already ended its inotify watch, so
        // `remove_watch` fails.
        // </llm-prose>
        let _ = inotify::remove_watch(&self.0, watch);
    }

    fn read(&mut self, events: &mut Vec<FileEvent<Wd>>) -> Result<(), EventsLost> {
        self.read_waiting(events).map_err(|_| EventsLost)
    }
}
