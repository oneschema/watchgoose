// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Reads a volume's change journal to catch changes whose event has a wrong path or
//! doesn't arrive.
//!
//! Each record holds a file ID and its parent directory ID rather than a path, so it
//! stays accurate when a directory above is renamed. See "The change journal" in
//! `docs/design.md`.
// </llm-prose>

use super::nt;
use std::{
    io, mem,
    os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle},
    ptr::null_mut,
};
use watchgoose_core::{
    errno::{MALFORMED_JOURNAL_ANSWER, UNKNOWN_JOURNAL_RECORD},
    platform::ListedId,
    windows::{JournalBatch, JournalId, JournalRecord, JournalState, Usn},
};
use windows_sys::{
    Wdk::Storage::FileSystem::FILE_SYNCHRONOUS_IO_NONALERT,
    Win32::{
        Foundation::NTSTATUS,
        Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE},
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL},
        },
    },
};

#[derive(Debug)]
pub(super) struct Journal {
    handle: OwnedHandle,
    // <llm-prose>
    // This buffer uses `u64` elements so it is 8-byte aligned for the kernel's records.
    // Reading the journal passes our address directly to the file system, and a driver
    // may reject an unaligned buffer.
    // </llm-prose>
    records: Vec<u64>,
}

impl Journal {
    // <llm-prose>
    /// Journal calls are synchronous, whereas the root's event handle is opened for
    /// overlapped I/O, so we open a separate handle here.
    // </llm-prose>
    pub(super) fn open(directory: BorrowedHandle<'_>) -> Result<Self, NTSTATUS> {
        let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let handle = nt::open(directory, &[], access, FILE_SYNCHRONOUS_IO_NONALERT)?;
        Ok(Self { handle, records: vec![0; READ_BYTES / 8] })
    }

    pub(super) fn state(&self) -> io::Result<JournalState> {
        // <llm-prose>
        // `USN_JOURNAL_DATA_V1` is 64 bytes (60 bytes of fields plus 4 bytes of padding).
        // Older systems return the 56-byte version 0 struct, which shares the same
        // leading fields.
        // </llm-prose>
        let mut data = [0_u64; 8];
        let written = self.control(Request::Query, &Aligned([]), &mut data)?;
        let [id, first, next, ..] = data.map(u64::from_le);
        if written < size_of_val(&[id, first, next]) {
            return Err(malformed_answer());
        }
        Ok(JournalState {
            id: JournalId(id),
            first: Usn(first.cast_signed()),
            next: Usn(next.cast_signed()),
        })
    }

    pub(super) fn read(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> io::Result<JournalBatch> {
        // <llm-prose>
        // Layout of `READ_USN_JOURNAL_DATA_V1` (44 bytes of fields and 4 bytes of
        // padding):
        //
        // - byte 0: starting USN.
        // - byte 8: reason bitmask.
        // - byte 12: 0, so we don't get records only on close.
        // - byte 16: timeout (0).
        // - byte 24: byte count to wait for (0).
        // - byte 32: journal ID.
        // - bytes 40 and 42: minimum and maximum record versions to accept.
        //
        // We request version 3 for both so we get the 128-bit file IDs that ReFS needs.
        // NTFS also returns version 3 when asked for nothing older (measured).
        // </llm-prose>
        let mut input = Aligned([0_u8; 48]);
        input.0[0..8].copy_from_slice(&from.0.to_le_bytes());
        input.0[8..12].copy_from_slice(&EVERY_REASON.to_le_bytes());
        input.0[32..40].copy_from_slice(&journal.0.to_le_bytes());
        input.0[40..42].copy_from_slice(&RECORD_VERSION.to_le_bytes());
        input.0[42..44].copy_from_slice(&RECORD_VERSION.to_le_bytes());
        let mut records = mem::take(&mut self.records);
        let written = self.control(Request::Read, &input, &mut records);
        let batch = written.and_then(|written| {
            let bytes = nt::bytes_of(&records).get(..written);
            bytes.and_then(parse).ok_or_else(unknown_record)
        });
        self.records = records;
        batch
    }

    fn control<const N: usize>(
        &self,
        request: Request,
        input: &Aligned<N>,
        output: &mut [u64],
    ) -> io::Result<usize> {
        let code = match request {
            Request::Query => FSCTL_QUERY_USN_JOURNAL,
            Request::Read => FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
        };
        let input_bytes = u32::try_from(N).expect("the requests are short");
        let output_bytes =
            u32::try_from(size_of_val(output)).expect("the buffers are short");
        let mut written = 0_u32;
        // <llm-prose>
        // SAFETY:
        //
        // - `self.handle` is open because `Journal` owns it.
        // - `input` is valid for reading `input_bytes` bytes (its size, which is 0 for
        //   `Request::Query`), and `output` is valid for writing `output_bytes` bytes
        //   (its byte size). Per Microsoft's `DeviceIoControl` docs, the kernel reads and
        //   writes no more than those sizes, and any bytes are valid in a `u64`.
        // - `written` is a local `u32` that lives until the call returns.
        // - Per the same docs, the `OVERLAPPED` pointer may be null for a handle not
        //   opened for overlapped I/O. `Journal::open` opens `self.handle` with
        //   `FILE_SYNCHRONOUS_IO_NONALERT`, so the handle is synchronous: the call
        //   returns only when the request completes, and the kernel doesn't write to
        //   `output` or `written` afterward.
        // - `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` passes both addresses directly to the
        //   file system. `Aligned` and `u64` give both 8-byte alignment to match the
        //   kernel's structures (soundness doesn't depend on this, though a driver can
        //   reject unaligned addresses).
        // - Both control codes only read the journal and modify nothing on the volume.
        // </llm-prose>
        let is_done = unsafe {
            DeviceIoControl(
                self.handle.as_raw_handle(),
                code,
                (&raw const input.0).cast(),
                input_bytes,
                output.as_mut_ptr().cast(),
                output_bytes,
                &raw mut written,
                null_mut(),
            )
        };
        if is_done == 0 {
            return Err(io::Error::last_os_error());
        }
        let written = usize::try_from(written).ok();
        written
            .filter(|written| *written <= size_of_val(output))
            .ok_or_else(malformed_answer)
    }
}

#[repr(C, align(8))]
struct Aligned<const N: usize>([u8; N]);

#[derive(Clone, Copy, Debug)]
enum Request {
    Query,
    Read,
}

// <llm-prose>
/// Any change can have an event with a wrong path or no event, so we ask for every reason
/// instead of maintaining a list.
// </llm-prose>
const EVERY_REASON: u32 = u32::MAX;

const RECORD_VERSION: u16 = 3;

const READ_BYTES: usize = 64 * 1024;

fn unknown_record() -> io::Error {
    io::Error::from_raw_os_error(UNKNOWN_JOURNAL_RECORD)
}

fn malformed_answer() -> io::Error {
    io::Error::from_raw_os_error(MALFORMED_JOURNAL_ANSWER)
}

// <llm-prose>
/// Parses a journal read buffer: an 8-byte next USN followed by version 3 records. Any
/// other version or malformed layout returns `None` so we never guess at another
/// version's IDs.
///
/// Relevant fields of a version 3 record:
///
/// ```text
/// byte 0   the record's length
/// byte 4   the version
/// byte 8   the file's ID, 128 bits
/// byte 24  the parent's ID, 128 bits
/// byte 76  the name, after the other fields
/// ```
// </llm-prose>
fn parse(output: &[u8]) -> Option<JournalBatch> {
    const FIXED_BYTES: usize = 76;
    let next = Usn(i64::from_le_bytes(*output.first_chunk()?));
    let mut records = Vec::new();
    let mut rest = output.get(8..)?;
    while !rest.is_empty() {
        let length = usize::try_from(u32::from_le_bytes(*rest.first_chunk()?)).ok()?;
        let record = rest.get(..length).filter(|record| record.len() >= FIXED_BYTES)?;
        let version = u16::from_le_bytes(*record[4..].first_chunk()?);
        if version != RECORD_VERSION {
            return None;
        }
        let id = |at: usize| Some(ListedId::from_le_bytes(*record[at..].first_chunk()?));
        records.push(JournalRecord { file: id(8)?, parent: id(24)? });
        rest = &rest[length..];
    }
    Some(JournalBatch { next, records })
}

#[cfg(test)]
mod tests {
    use super::*;
    use watchgoose_core::stat::{Ino, InoHigh};

    fn record(length: u32, version: u16, file: u128, parent: u128) -> Vec<u8> {
        let mut record = vec![0; length as usize];
        record[0..4].copy_from_slice(&length.to_le_bytes());
        record[4..6].copy_from_slice(&version.to_le_bytes());
        record[8..24].copy_from_slice(&file.to_le_bytes());
        record[24..40].copy_from_slice(&parent.to_le_bytes());
        record
    }

    fn output(next: i64, records: &[Vec<u8>]) -> Vec<u8> {
        let mut output = next.to_le_bytes().to_vec();
        output.extend(records.concat());
        output
    }

    fn id(ino: u64, ino_high: u64) -> ListedId {
        ListedId { ino: Ino(ino), ino_high: InoHigh(ino_high) }
    }

    #[test]
    fn a_read_has_the_next_position_and_each_records_file_and_parent() {
        let (file, parent) = ((3_u128 << 64) | 2, (7_u128 << 64) | 5);
        let read = output(1000, &[record(80, 3, file, parent), record(96, 3, 4, 9)]);
        let records = vec![
            JournalRecord { file: id(2, 3), parent: id(5, 7) },
            JournalRecord { file: id(4, 0), parent: id(9, 0) },
        ];
        assert_eq!(parse(&read), Some(JournalBatch { next: Usn(1000), records }));
        let empty = JournalBatch { next: Usn(12), records: Vec::new() };
        assert_eq!(parse(&output(12, &[])), Some(empty));
    }

    #[test]
    fn a_read_that_isnt_whole_records_of_version_3_is_refused() {
        let good = record(80, 3, 1, 5);
        let cases = [
            ("no position", vec![0; 7]),
            ("a newer version", output(1, &[record(80, 4, 1, 5)])),
            ("an older version", output(1, &[record(80, 2, 1, 5)])),
            (
                "a record that is too short for its fields",
                output(1, &[record(72, 3, 1, 5)]),
            ),
            ("a record that ends after the buffer", output(1, &[good[..79].to_vec()])),
            ("a length of zero", output(1, &[good.clone(), vec![0; 8]])),
            ("three bytes after the last record", output(1, &[good, vec![1, 0, 0]])),
        ];
        for (name, read) in cases {
            assert_eq!(parse(&read), None, "{name}");
        }
    }
}
