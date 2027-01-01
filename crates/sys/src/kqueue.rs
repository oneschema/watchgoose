// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The kernel posts no note on a directory when something is mounted on it, so
//! `MacKqueue` also registers `EVFILT_FS` to watch for mounts anywhere on the machine.
//! `Kqueue` itself doesn't watch for mounts.
// </llm-prose>

use crate::{
    backend::{EventSource, SourceKind},
    convert::{errno, io_errno},
};
use rustix::{
    event::kqueue::kqueue,
    fd::{AsRawFd, OwnedFd},
    fs::fstat,
    io::{Errno as RawErrno, FdFlags, fcntl_setfd},
};
use std::{
    ffi::c_int,
    io, ptr,
    sync::Arc,
    task::{Wake, Waker},
};
use watchgoose_core::{
    errno::Errno,
    kqueue::{KqueueSys, Note, NoteKind, RegistrationId},
};

const CHANGED: u32 =
    libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_LINK | libc::NOTE_ATTRIB;
pub(crate) const ALL_NOTES: u32 =
    CHANGED | libc::NOTE_RENAME | libc::NOTE_DELETE | libc::NOTE_REVOKE;
const VQ_MOUNT: u32 = 0x8;
const VQ_UNMOUNT: u32 = 0x10;
const VQ_UPDATE: u32 = 0x100;
pub(crate) const EVENTS_PER_READ: usize = 256;

#[derive(Debug)]
pub struct MacKqueue(Arc<Kqueue>);

impl MacKqueue {
    pub fn new() -> Result<Self, Errno> {
        let new = Kqueue::new()?;
        let mounts = libc::kevent {
            filter: libc::EVFILT_FS,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: VQ_MOUNT | VQ_UNMOUNT | VQ_UPDATE,
            ..EMPTY
        };
        let wakeups = libc::kevent { flags: libc::EV_ADD | libc::EV_CLEAR, ..WAKEUP };
        new.kevent(&[mounts, wakeups], &mut [])?;
        Ok(Self(Arc::new(new)))
    }

    pub fn event_source(&self) -> EventSource {
        EventSource { fd: self.0.0.clone(), kind: SourceKind::Queue }
    }
}

impl KqueueSys<Arc<OwnedFd>> for MacKqueue {
    fn register(&mut self, id: RegistrationId, dir: &Arc<OwnedFd>) -> Result<(), Errno> {
        let id = usize::try_from(id.0).expect("a pointer has 64 bits on macOS");
        self.0.register(dir, id, ALL_NOTES)
    }

    fn unregister(&mut self, _id: RegistrationId, dir: &Arc<OwnedFd>) {
        // <llm-prose>
        // The kernel may already have removed the registration when the volume is
        // unmounted, which makes this call fail.
        // </llm-prose>
        let _ = self.0.kevent(&[change_for(dir, libc::EV_DELETE)], &mut []);
    }

    fn waiting(&mut self) -> Result<usize, Errno> {
        // <llm-prose>
        // On macOS, a kqueue's `st_size` reports how many notes are pending. Because it
        // can overcount, callers stop after reading either that many notes or an empty
        // batch.
        // </llm-prose>
        let stat = fstat(&self.0.0).map_err(errno)?;
        usize::try_from(stat.st_size).map_err(|_| errno(RawErrno::IO))
    }

    fn read_notes(&mut self, notes: &mut Vec<Note>) -> Result<usize, Errno> {
        let mut events = [EMPTY; EVENTS_PER_READ];
        let count = self.0.kevent(&[], &mut events)?;
        for event in &events[..count] {
            let libc::kevent { filter, flags, fflags, udata, .. } = *event;
            notes.push(match filter {
                libc::EVFILT_VNODE => {
                    let id = RegistrationId(udata.addr() as u64);
                    Note::Dir { id, kind: note_kind(flags, fflags) }
                }
                libc::EVFILT_USER => Note::Woken,
                _ => Note::MountsChanged,
            });
        }
        Ok(count)
    }

    fn waker(&self) -> Waker {
        self.0.clone().into()
    }
}

#[derive(Debug)]
pub(crate) struct Kqueue(pub(crate) Arc<OwnedFd>);

impl Kqueue {
    pub(crate) fn new() -> Result<Self, Errno> {
        let kqueue = kqueue().map_err(errno)?;
        fcntl_setfd(&kqueue, FdFlags::CLOEXEC).map_err(errno)?;
        Ok(Self(Arc::new(kqueue)))
    }

    pub(crate) fn register(
        &self,
        file: &OwnedFd,
        id: usize,
        notes: u32,
    ) -> Result<(), Errno> {
        let change = libc::kevent {
            fflags: notes,
            udata: ptr::without_provenance_mut(id),
            ..change_for(file, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT)
        };
        // <llm-prose>
        // Without `EV_RECEIPT`, `kevent` could dequeue a pending note into `receipt` and
        // we would lose it. With `EV_RECEIPT`, `receipt` receives our change's status
        // instead, with zero or an errno in `data`.
        // </llm-prose>
        let mut receipt = [EMPTY];
        let count = self.kevent(&[change], &mut receipt)?;
        let [libc::kevent { data, .. }] = receipt;
        match (count, i32::try_from(data)) {
            (1, Ok(0)) => Ok(()),
            (1, Ok(error)) => Err(Errno::from_unix(error)),
            (_, _) => Err(errno(RawErrno::IO)),
        }
    }

    pub(crate) fn kevent(
        &self,
        changes: &[libc::kevent],
        events: &mut [libc::kevent],
    ) -> Result<usize, Errno> {
        let count = |len| c_int::try_from(len).expect("the lists are short");
        let at_once = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        loop {
            // <llm-prose>
            // SAFETY: All preconditions of `kevent` hold:
            //
            // - The kqueue is open because `self.0` owns its file descriptor.
            // - The kernel reads `changes.len()` entries from `changes` and writes at
            //   most `events.len()` entries to `events`, and both slices stay borrowed
            //   for the whole call (`events` mutably).
            // - The timeout points to the initialized local `at_once`.
            // - `udata` holds an integer rather than a real pointer, and the kernel only
            //   returns it without dereferencing it.
            // </llm-prose>
            let result = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    changes.as_ptr(),
                    count(changes.len()),
                    events.as_mut_ptr(),
                    count(events.len()),
                    &raw const at_once,
                )
            };
            match usize::try_from(result) {
                Ok(read) => return Ok(read),
                Err(_) => {
                    // <llm-prose>
                    // Retrying the same `changes` is harmless even if the kernel already
                    // applied them, because only removing twice fails and `unregister`
                    // ignores errors.
                    // </llm-prose>
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(io_errno(error));
                    }
                }
            }
        }
    }
}

impl Wake for Kqueue {
    fn wake(self: Arc<Self>) {
        let trigger = libc::kevent { fflags: libc::NOTE_TRIGGER, ..WAKEUP };
        // <llm-prose>
        // `MacKqueue::new` registers `WAKEUP` and nothing removes it, so triggering it
        // can't fail.
        // </llm-prose>
        let _ = self.kevent(&[trigger], &mut []);
    }
}

pub(crate) const EMPTY: libc::kevent = libc::kevent {
    ident: 0,
    filter: 0,
    flags: 0,
    fflags: 0,
    data: 0,
    udata: ptr::null_mut(),
};

const WAKEUP: libc::kevent = libc::kevent { filter: libc::EVFILT_USER, ..EMPTY };

fn note_kind(flags: u16, fflags: u32) -> NoteKind {
    if flags & libc::EV_EOF != 0 || fflags & libc::NOTE_REVOKE != 0 {
        NoteKind::Revoked
    } else if flags & libc::EV_ERROR != 0 || fflags & !CHANGED != 0 {
        NoteKind::Moved
    } else {
        NoteKind::Changed
    }
}

fn change_for(dir: &OwnedFd, flags: u16) -> libc::kevent {
    let ident = usize::try_from(dir.as_raw_fd()).expect("the descriptor is open");
    libc::kevent { ident, filter: libc::EVFILT_VNODE, flags, ..EMPTY }
}
