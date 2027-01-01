// SPDX-License-Identifier: MPL-2.0

use super::imp::{CHECK_INTERVAL, stat};
use crate::{
    backend::{EventSource, SourceKind},
    convert::{self, errno},
    fs_type::FsType,
    kqueue::{ALL_NOTES, EMPTY, EVENTS_PER_READ, Kqueue},
    macos::O_EVTONLY,
};
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, Mode, OFlags, fstat, fstatfs, open, statat},
    io::Errno as RawErrno,
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use watchgoose_core::{
    errno::Errno,
    file_watch::{
        DirectoryRule, EventRules, EventsLost, FileEvent, FileEventKind, FilePath,
        FileQueue, FileSys, LastLink, Opened, Rules,
    },
    kqueue::RegistrationId,
    path::Name,
    stat::{FileKind, Stat, Timestamp},
};

const O_SYMLINK: OFlags = OFlags::from_bits_retain(libc::O_SYMLINK.cast_unsigned());

type Object = Option<Arc<OwnedFd>>;

#[derive(Debug)]
pub struct FileCalls;

impl FileSys for FileCalls {
    type Object = Object;

    fn now(&mut self) -> Timestamp {
        convert::now()
    }

    fn stat(&mut self, path: &FilePath, last: LastLink) -> Result<Stat, Errno> {
        stat(path, last)
    }

    fn open(&mut self, path: &FilePath, last: LastLink) -> Result<Opened<Object>, Errno> {
        let stat = stat(path, last)?;
        let unopened = Opened { object: None, stat, has_events: false };
        match stat.kind {
            FileKind::File | FileKind::Dir | FileKind::Symlink => {}
            FileKind::Fifo
            | FileKind::Socket
            | FileKind::CharDevice
            | FileKind::BlockDevice
            | FileKind::Door
            | FileKind::Unknown => return Ok(unopened),
        }
        let flags = O_EVTONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let flags = match last {
            LastLink::Follow => flags,
            LastLink::Keep => flags | O_SYMLINK,
        };
        let file = match open(path.as_bytes(), flags, Mode::empty()) {
            Ok(file) => file,
            Err(RawErrno::ACCESS | RawErrno::PERM) => return Ok(unopened),
            Err(error) => return Err(errno(error)),
        };
        let stat = convert::stat(&fstat(&file).map_err(errno)?);
        let fs_type = FsType::from_statfs(&fstatfs(&file).map_err(errno)?);
        let has_events = fs_type.as_str() == "apfs";
        Ok(Opened { object: Some(Arc::new(file)), stat, has_events })
    }

    fn stat_in(&mut self, directory: &Object, name: &Name) -> Result<Stat, Errno> {
        let directory = directory.as_ref().ok_or(errno(RawErrno::ACCESS))?;
        let raw = statat(directory, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW);
        Ok(convert::stat(&raw.map_err(errno)?))
    }
}

#[derive(Debug)]
pub struct NativeQueue {
    kqueue: Kqueue,
    files: BTreeMap<RegistrationId, Arc<OwnedFd>>,
    next: u64,
}

impl NativeQueue {
    pub fn new() -> Result<Self, Errno> {
        Ok(Self { kqueue: Kqueue::new()?, files: BTreeMap::new(), next: 0 })
    }

    pub fn event_source(&self) -> Option<EventSource> {
        Some(EventSource { fd: self.kqueue.0.clone(), kind: SourceKind::Queue })
    }
}

impl FileQueue for NativeQueue {
    type Object = Object;
    type Watch = RegistrationId;

    fn rules(&self) -> Rules {
        let events = EventRules {
            // <llm-prose>
            // We haven't yet measured whether a file generates an event when another file
            // takes its name, or whether each write generates one.
            // </llm-prose>
            directory: DirectoryRule::WhileMissing,
            reports_writes: true,
            watches_link: true,
            fires_once: false,
            read_rest: Duration::ZERO,
        };
        Rules { check_interval: CHECK_INTERVAL, events: Some(events) }
    }

    fn register(
        &mut self,
        opened: Opened<Object>,
        current: Option<RegistrationId>,
    ) -> Result<RegistrationId, Errno> {
        // <llm-prose>
        // Keeping the file open prevents its inode number from being reused, so `current`
        // still refers to the same file.
        // </llm-prose>
        if let Some(current) = current.filter(|current| self.files.contains_key(current))
        {
            return Ok(current);
        }
        let file = opened.object.ok_or(errno(RawErrno::ACCESS))?;
        self.next += 1;
        let id = usize::try_from(self.next).expect("a pointer has 64 bits on macOS");
        self.kqueue.register(&file, id, ALL_NOTES)?;
        let watch = RegistrationId(self.next);
        self.files.insert(watch, file);
        Ok(watch)
    }

    fn release(&mut self, watch: RegistrationId) {
        self.files.remove(&watch);
    }

    fn read(
        &mut self,
        events: &mut Vec<FileEvent<RegistrationId>>,
    ) -> Result<(), EventsLost> {
        // <llm-prose>
        // The kernel keeps one kqueue entry per registration, so this bound prevents a
        // busy file from keeping us reading.
        // </llm-prose>
        for _ in 0..=self.files.len() / EVENTS_PER_READ {
            let mut notes = [EMPTY; EVENTS_PER_READ];
            let count = self.kqueue.kevent(&[], &mut notes).map_err(|_| EventsLost)?;
            for note in &notes[..count] {
                let watch = RegistrationId(note.udata.addr() as u64);
                let written = note.fflags & (libc::NOTE_WRITE | libc::NOTE_EXTEND);
                if written != 0 {
                    events.push(FileEvent { watch, kind: FileEventKind::Written });
                }
                if note.fflags & libc::NOTE_REVOKE != 0 {
                    // <llm-prose>
                    // If the volume remounts, the file keeps the same ID, but this
                    // registration stays dead.
                    // </llm-prose>
                    self.files.remove(&watch);
                }
                if written != note.fflags {
                    events.push(FileEvent { watch, kind: FileEventKind::Other });
                }
            }
            if count < EVENTS_PER_READ {
                break;
            }
        }
        Ok(())
    }
}
