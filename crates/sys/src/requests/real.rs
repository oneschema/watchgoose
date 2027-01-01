// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Real Windows system calls for `ReadDirectoryChangesW` requests.
//!
//! This module contains the calls that hand pointers to the kernel for later writes and
//! take them back. Whether Windows upholds the `Kernel` trait's guarantees can't be
//! proven from this code alone. Those guarantees are statements 1 to 4 and 6 in "Request
//! buffer lifetime" in `docs/design.md`, along with their evidence.
// </llm-prose>

use super::{Dequeued, Kernel, Outcome, Overlapped};
use crate::{root::EventReach, windows::nt};
use std::{
    io,
    mem::offset_of,
    os::windows::io::{
        AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle,
    },
    ptr::{null, null_mut},
};
use watchgoose_core::errno::REMOTE_DIRECTORY;
use windows_sys::Win32::{
    Foundation::{
        ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, FALSE, TRUE,
        WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY,
        FILE_NOTIFY_CHANGE_SIZE, FILE_READ_ATTRIBUTES, ReadDirectoryChangesW,
    },
    System::IO::{
        CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
    },
};

// <llm-prose>
// `read_changes` casts `*mut Overlapped` to `*mut OVERLAPPED`, so their layouts must
// match. Both are `repr(C)` with fields in the same order and sizes: two pointer-sized
// integers, a union of two `u32`s and a pointer, and a handle.
// </llm-prose>
const _: () = assert!(size_of::<Overlapped>() == size_of::<OVERLAPPED>());
const _: () = assert!(align_of::<Overlapped>() == align_of::<OVERLAPPED>());
const _: () =
    assert!(offset_of!(Overlapped, internal) == offset_of!(OVERLAPPED, Internal));
const _: () = assert!(
    offset_of!(Overlapped, internal_high) == offset_of!(OVERLAPPED, InternalHigh)
);
const _: () = assert!(offset_of!(Overlapped, event) == offset_of!(OVERLAPPED, hEvent));

const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_ATTRIBUTES
    | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_LAST_WRITE
    | FILE_NOTIFY_CHANGE_CREATION
    | FILE_NOTIFY_CHANGE_SECURITY;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Windows {
    pub(crate) reach: EventReach,
}

#[derive(Debug)]
pub(crate) struct Directory {
    handle: OwnedHandle,
    reach: EventReach,
}

impl Directory {
    pub(crate) fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

#[derive(Debug)]
pub(crate) struct Port(OwnedHandle);

// <llm-prose>
// SAFETY: The `Kernel` trait's guarantees rely on the numbered statements in the table in
// "Request buffer lifetime" in `docs/design.md`:
//
// - **K-ERR:** Statement 4, which was read in the kernel and is otherwise assumed.
// - **K-WRITES:** Statements 1 and 2 for when the kernel accesses the block, and
//   statement 6 for how Rust must treat those accesses. Every byte the kernel writes is
//   initialized because it comes from the kernel's own memory.
// - **K-PACKET:** Statement 3, combined with `open` creating a new port per directory and
//   never exposing the port handle. Another packet could come only from other overlapped
//   I/O on the directory handle borrowed through `as_handle`. No code here does any, and
//   such a packet would have a different address because this request's `OVERLAPPED` is
//   still allocated.
// - **K-CLOSE:** `Directory` and `Port` each own one `OwnedHandle`, which closes its
//   handle when dropped (per `std`'s docs for `OwnedHandle`), and neither type is
//   `Clone`.
// </llm-prose>
unsafe impl Kernel for Windows {
    type Directory = Directory;
    type Port = Port;

    fn open(&self, path: &[u16]) -> io::Result<(Directory, Port)> {
        // <llm-prose>
        // Omitting synchronous I/O flags in `nt::open_path` opens the directory for
        // overlapped I/O.
        // </llm-prose>
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
        let to_io_error =
            |status| io::Error::from_raw_os_error(crate::windows::errno(status).raw());
        let directory =
            nt::open_path(path, access, nt::DIRECTORY_ONLY).map_err(to_io_error)?;
        // <llm-prose>
        // A network file system can write to the buffer at any time and accepts at most
        // 64 KiB. `Backend::open` already rejects remote roots, but the path can point
        // somewhere else by now, so we recheck the opened handle.
        // </llm-prose>
        if nt::is_remote(directory.as_handle()).map_err(to_io_error)? {
            return Err(io::Error::from_raw_os_error(REMOTE_DIRECTORY));
        }
        // <llm-prose>
        // Passing `null_mut()` creates a new port and associates `directory` with it. We
        // pass `u32::MAX` so there is no concurrency limit: a thread that previously took
        // a packet and is still running counts against that limit, and at the limit a
        // non-blocking `dequeue` finds nothing even though a packet is queued.
        //
        // SAFETY: `directory` is an open handle owned by this function, and the call
        // takes no pointers.
        // </llm-prose>
        let port = unsafe {
            CreateIoCompletionPort(directory.as_raw_handle(), null_mut(), 0, u32::MAX)
        };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `OwnedHandle::from_raw_handle` requires an open handle with no other
        // owner. `CreateIoCompletionPort` just succeeded and created a new port, so
        // `port` is its only handle and nothing else wraps it.
        // </llm-prose>
        let port = unsafe { OwnedHandle::from_raw_handle(port) };
        Ok((Directory { handle: directory, reach: self.reach }, Port(port)))
    }

    unsafe fn read_changes(
        directory: &Directory,
        overlapped: *mut Overlapped,
        buffer: *mut u32,
        units: usize,
    ) -> io::Result<()> {
        let bytes = units.checked_mul(4).and_then(|bytes| u32::try_from(bytes).ok());
        let Some(bytes) = bytes else {
            return Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32));
        };
        let watches_subtree = match directory.reach {
            EventReach::Tree => TRUE,
            EventReach::Directory => FALSE,
        };
        // <llm-prose>
        // SAFETY: `ReadDirectoryChangesW` requires an open directory handle, a
        // 4-byte-aligned buffer valid for writes of `bytes` bytes, and an `OVERLAPPED`
        // valid for reads and writes. On a handle associated with a completion port, both
        // must stay valid and untouched by the caller until the request completes
        // (statement 1).
        //
        // - `directory` owns an open handle.
        // - This function's safety contract guarantees the validity and alignment of both
        //   pointers, and that the caller leaves both regions untouched and allocated
        //   until either `dequeue` returns the packet or this call returns `Err`.
        //   Statements 2 and 4 guarantee that the kernel has finished with the block at
        //   those two points.
        // - `Overlapped` matches the layout of `OVERLAPPED` (see the assertions above).
        //   The caller zeroed it, so its event handle is null, and we pass no completion
        //   routine, so the completion arrives as a packet on the port.
        // - `watches_subtree` is passed by value and only selects which changes are
        //   reported. The memory statements don't depend on it.
        // </llm-prose>
        let is_started = unsafe {
            ReadDirectoryChangesW(
                directory.handle.as_raw_handle(),
                buffer.cast(),
                bytes,
                watches_subtree,
                FILTER,
                null_mut(),
                overlapped.cast::<OVERLAPPED>(),
                None,
            )
        };
        if is_started != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            Ok(())
        } else {
            Err(error)
        }
    }

    fn dequeue(port: &Port) -> Dequeued {
        let mut bytes = 0;
        let mut key = 0;
        let mut overlapped = null_mut();
        // <llm-prose>
        // SAFETY: `port` owns an open completion port, and `bytes`, `key`, and
        // `overlapped` are valid for writes for the duration of the call. Passing a
        // timeout of zero makes the call non-blocking. If a packet is dequeued, the
        // kernel writes to that request's block during this call, which `Kernel` allows
        // (K-WRITES).
        // </llm-prose>
        let is_taken = unsafe {
            GetQueuedCompletionStatus(
                port.0.as_raw_handle(),
                &raw mut bytes,
                &raw mut key,
                &raw mut overlapped,
                0,
            )
        };
        if is_taken != 0 {
            return Dequeued::Packet {
                overlapped: overlapped.cast(),
                outcome: Outcome::Bytes(bytes),
            };
        }
        let error = io::Error::last_os_error();
        if overlapped.is_null() {
            return if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
                Dequeued::Empty
            } else {
                Dequeued::Failed(error)
            };
        }
        // <llm-prose>
        // Because `overlapped` is non-null, a packet was still dequeued for a failed
        // request.
        // </llm-prose>
        let outcome = if error.raw_os_error() == Some(ERROR_NOTIFY_ENUM_DIR as i32) {
            Outcome::Bytes(0)
        } else {
            Outcome::Failed(error)
        };
        Dequeued::Packet { overlapped: overlapped.cast(), outcome }
    }

    fn cancel(directory: &Directory) {
        // <llm-prose>
        // SAFETY: `directory` owns an open handle. Passing a null `OVERLAPPED` cancels
        // every request on it without reading any of our memory. A canceled request still
        // completes with a packet, so nothing is freed here. We ignore the return value
        // because it only reports whether there was a request.
        // </llm-prose>
        unsafe { CancelIoEx(directory.handle.as_raw_handle(), null()) };
    }
}
