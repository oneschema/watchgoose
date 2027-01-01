// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! We use NT instead of Win32 because only NT can open a path relative to a directory
//! handle, and Win32 reports a file being deleted as "access denied".
// </llm-prose>

use super::errno;
use std::{
    mem::offset_of,
    os::windows::io::{
        AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle,
    },
    ptr::{null, null_mut},
    slice,
};
use watchgoose_core::{
    errno::{Errno, ErrnoKind},
    platform::FileSystem,
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_DIRECTORY_FILE, FILE_ID_BOTH_DIR_INFORMATION,
            FILE_ID_EXTD_BOTH_DIR_INFORMATION, FILE_ID_INFORMATION,
            FILE_INFORMATION_CLASS, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
            FILE_STAT_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FS_INFORMATION_CLASS,
            FileFsAttributeInformation, FileFsDeviceInformation,
            FileIdBothDirectoryInformation, FileIdExtdBothDirectoryInformation,
            FileIdInformation, FileStatInformation, NtCreateFile, NtQueryDirectoryFile,
            NtQueryInformationFile, NtQueryVolumeInformationFile,
        },
    },
    Win32::{
        Foundation::{
            ERROR_INVALID_DATA, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
            STATUS_BUFFER_OVERFLOW, STATUS_INVALID_DEVICE_REQUEST,
            STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NO_MORE_FILES,
            STATUS_NO_SUCH_FILE, STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED,
            STATUS_OBJECT_NAME_INVALID, UNICODE_STRING,
        },
        Storage::FileSystem::{
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

// <llm-prose>
/// Opens `name` relative to `root` using `\` separators. An empty `name` reopens `root`.
///
/// This never follows a symlink, junction, or mounted volume. One in a directory above
/// the final component makes the open fail, while one at the final component opens the
/// link itself.
// </llm-prose>
pub(super) fn open(
    root: BorrowedHandle<'_>,
    name: &[u16],
    access: u32,
    options: u32,
) -> Result<OwnedHandle, NTSTATUS> {
    let flags = OBJ_DONT_REPARSE | OBJ_CASE_INSENSITIVE;
    create(root.as_raw_handle(), name, access, options | FILE_OPEN_REPARSE_POINT, flags)
}

pub(crate) const DIRECTORY_ONLY: u32 = FILE_DIRECTORY_FILE;

// <llm-prose>
/// Opens a full path such as `\??\D:\src`. Unlike `open`, this follows links because a
/// root's path may pass through them.
// </llm-prose>
pub(crate) fn open_path(
    path: &[u16],
    access: u32,
    options: u32,
) -> Result<OwnedHandle, NTSTATUS> {
    create(null_mut(), path, access, options, OBJ_CASE_INSENSITIVE)
}

fn create(
    root: HANDLE,
    name: &[u16],
    access: u32,
    options: u32,
    flags: u32,
) -> Result<OwnedHandle, NTSTATUS> {
    // <llm-prose>
    // `UNICODE_STRING` holds at most 32,767 `u16` units. A file can still exist at a
    // longer path, so this status doesn't map to `Gone`.
    // </llm-prose>
    let Ok(length) = u16::try_from(size_of_val(name)) else {
        return Err(STATUS_OBJECT_NAME_INVALID);
    };
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root,
        ObjectName: &raw const name,
        Attributes: flags,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut handle = null_mut();
    // <llm-prose>
    // SAFETY: `handle`, `attributes`, `name`, and `status_block` are locals that live
    // until the call returns. `name.Buffer` points to `length` bytes of the caller's
    // slice, which the kernel only reads. The allocation size, the EA buffer,
    // `SecurityDescriptor`, and `SecurityQualityOfService` are null, which is allowed
    // because they are optional. `root` is either null or a handle borrowed from the
    // caller, so it remains open during the call.
    //
    // We assume `NtCreateFile` finishes writing to `handle` and `status_block` before
    // returning, even when opening an overlapped handle. Nobody verified this in the
    // kernel, and every program that opens an overlapped handle relies on it.
    // </llm-prose>
    let status = unsafe {
        NtCreateFile(
            &raw mut handle,
            access,
            &raw const attributes,
            &raw mut status_block,
            null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            options,
            null(),
            0,
        )
    };
    if status < 0 {
        return Err(status);
    }
    // <llm-prose>
    // SAFETY: `NtCreateFile` succeeded, so `handle` is a newly opened handle with no
    // other owner.
    // </llm-prose>
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

#[derive(Default)]
pub(super) struct RawStat {
    pub(super) basic: FILE_STAT_INFORMATION,
    pub(super) id: FILE_ID_INFORMATION,
}

impl RawStat {
    // <llm-prose>
    /// `FILE_STAT_INFORMATION` includes only the lower half of the file ID and no volume,
    /// so we issue a second query for them.
    // </llm-prose>
    pub(super) fn of(file: BorrowedHandle<'_>) -> Result<Self, NTSTATUS> {
        // <llm-prose>
        // SAFETY: Each struct matches its `FILE_INFORMATION_CLASS`, and both contain only
        // integer fields so every bit pattern is valid.
        // </llm-prose>
        unsafe {
            Ok(Self {
                basic: query(file, FileStatInformation)?,
                id: query(file, FileIdInformation)?,
            })
        }
    }
}

// <llm-prose>
/// # Safety
///
/// `T` must be the struct the kernel writes for `class`, and every bit pattern must be
/// valid for `T`.
// </llm-prose>
unsafe fn query<T: Default>(
    file: BorrowedHandle<'_>,
    class: FILE_INFORMATION_CLASS,
) -> Result<T, NTSTATUS> {
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut information = T::default();
    // <llm-prose>
    // SAFETY: `file` is an open handle, and the kernel writes at most `size_of::<T>()`
    // bytes to `information`, which the caller guarantees matches `class` and accepts any
    // bit pattern.
    //
    // Even when `file` was opened for overlapped I/O, the kernel waits inside this call
    // using its own event and status block and copies the results into `status_block` and
    // `information` before returning. We read that in `ntoskrnl.exe` (Windows 11, ARM64),
    // and found no Microsoft documentation stating it. The call also queues no packet on
    // the handle's completion port.
    // </llm-prose>
    let status = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &raw mut status_block,
            (&raw mut information).cast(),
            size_of::<T>() as u32,
            class,
        )
    };
    if status < 0 { Err(status) } else { Ok(information) }
}

// <llm-prose>
/// Returns `true` if the file system driver doesn't support the query.
// </llm-prose>
pub(super) fn is_refusal(status: NTSTATUS) -> bool {
    [
        STATUS_INVALID_INFO_CLASS,
        STATUS_INVALID_PARAMETER,
        STATUS_INVALID_DEVICE_REQUEST,
        STATUS_NOT_IMPLEMENTED,
        STATUS_NOT_SUPPORTED,
    ]
    .contains(&status)
}

pub(crate) fn file_system(file: BorrowedHandle<'_>) -> Result<FileSystem, NTSTATUS> {
    Ok(match file_system_name(file)?.as_deref() {
        Some("NTFS") => FileSystem::Ntfs,
        Some("ReFS") => FileSystem::Refs,
        Some(_) | None => FileSystem::Other,
    })
}

// <llm-prose>
/// Returns `Ok(None)` if the file system name is longer than 32 UTF-16 units.
// </llm-prose>
pub(crate) fn file_system_name(
    file: BorrowedHandle<'_>,
) -> Result<Option<String>, NTSTATUS> {
    #[derive(Default)]
    #[repr(C)]
    struct AttributeInformation {
        attributes: u32,
        longest_component: i32,
        name_bytes: u32,
        name: [u16; 32],
    }
    // <llm-prose>
    // SAFETY: `AttributeInformation` matches `FileFsAttributeInformation`'s three leading
    // integers followed by the name's `u16` units, and every bit pattern is valid for
    // integers.
    // </llm-prose>
    let answer =
        unsafe { query_volume::<AttributeInformation>(file, FileFsAttributeInformation) };
    let information = match answer {
        Ok(information) => information,
        Err(STATUS_BUFFER_OVERFLOW) => return Ok(None),
        Err(status) => return Err(status),
    };
    let units = (information.name_bytes as usize / 2).min(information.name.len());
    Ok(Some(String::from_utf16_lossy(&information.name[..units])))
}

pub(crate) fn is_remote(file: BorrowedHandle<'_>) -> Result<bool, NTSTATUS> {
    #[derive(Default)]
    #[repr(C)]
    struct DeviceInformation {
        device_type: u32,
        characteristics: u32,
    }
    const FILE_REMOTE_DEVICE: u32 = 0x10;
    // <llm-prose>
    // SAFETY: `DeviceInformation` matches `FileFsDeviceInformation`'s layout, and every
    // bit pattern is valid for its two `u32` fields.
    // </llm-prose>
    let information =
        unsafe { query_volume::<DeviceInformation>(file, FileFsDeviceInformation)? };
    Ok(information.characteristics & FILE_REMOTE_DEVICE != 0)
}

// <llm-prose>
/// # Safety
///
/// `T` must be a struct the kernel can write for `class`, and every bit pattern must be
/// valid for `T`.
// </llm-prose>
unsafe fn query_volume<T: Default>(
    file: BorrowedHandle<'_>,
    class: FS_INFORMATION_CLASS,
) -> Result<T, NTSTATUS> {
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut information = T::default();
    // <llm-prose>
    // SAFETY: `file` is an open handle, and the kernel writes at most `size_of::<T>()`
    // bytes to `information`, which the caller guarantees matches `class` and accepts any
    // bit pattern. As in `query`, the kernel finishes writing to `status_block` and
    // `information` before returning, even for a handle opened for overlapped I/O (read
    // in `ntoskrnl.exe`, Windows 11, ARM64).
    // </llm-prose>
    let status = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &raw mut status_block,
            (&raw mut information).cast(),
            size_of::<T>() as u32,
            class,
        )
    };
    if status < 0 { Err(status) } else { Ok(information) }
}

pub(super) struct RawEntry<'a> {
    pub(super) name: &'a [u16],
    pub(super) id: Option<[u8; 16]>,
}

// <llm-prose>
/// Byte offsets of the fields we read from one of the two kernel directory-entry
/// structures.
///
/// Every entry begins with a `u32` at byte 0 giving the offset to the next entry.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub(super) struct EntryLayout {
    class: FILE_INFORMATION_CLASS,
    name_length: usize,
    id: Option<usize>,
    name: usize,
}

impl EntryLayout {
    pub(super) const WITH_FULL_IDS: Self = Self {
        class: FileIdExtdBothDirectoryInformation,
        name_length: offset_of!(FILE_ID_EXTD_BOTH_DIR_INFORMATION, FileNameLength),
        id: Some(offset_of!(FILE_ID_EXTD_BOTH_DIR_INFORMATION, FileId)),
        name: offset_of!(FILE_ID_EXTD_BOTH_DIR_INFORMATION, FileName),
    };

    // <llm-prose>
    /// `FILE_ID_BOTH_DIR_INFORMATION` holds only a 64-bit ID, which we ignore because it
    /// doesn't distinguish files on ReFS.
    // </llm-prose>
    pub(super) const WITHOUT_FULL_IDS: Self = Self {
        class: FileIdBothDirectoryInformation,
        name_length: offset_of!(FILE_ID_BOTH_DIR_INFORMATION, FileNameLength),
        id: None,
        name: offset_of!(FILE_ID_BOTH_DIR_INFORMATION, FileName),
    };

    fn parse<'a>(
        self,
        entries: &'a [u8],
        name: &mut Vec<u16>,
    ) -> Option<ParsedEntry<'a>> {
        let number = |at: usize| {
            let bytes = entries.get(at..)?.first_chunk()?;
            usize::try_from(u32::from_le_bytes(*bytes)).ok()
        };
        let id = match self.id {
            Some(at) => Some(*entries.get(at..)?.first_chunk()?),
            None => None,
        };
        let name_bytes = entries.get(self.name..)?.get(..number(self.name_length)?)?;
        let (units, []) = name_bytes.as_chunks::<2>() else { return None };
        name.clear();
        name.extend(units.iter().map(|unit| u16::from_le_bytes(*unit)));
        let next = match number(0)? {
            0 => None,
            next if next.is_multiple_of(8) && next >= self.name + name_bytes.len() => {
                Some(entries.get(next..)?)
            }
            _ => return None,
        };
        Some(ParsedEntry { id, next })
    }
}

struct ParsedEntry<'a> {
    id: Option<[u8; 16]>,
    next: Option<&'a [u8]>,
}

// <llm-prose>
/// A directory open for one listing.
///
/// Only `Directory::open` creates one, using a synchronous handle. `Directory::read`
/// relies on this because on an asynchronous handle, the kernel could keep writing to the
/// buffer after returning.
// </llm-prose>
pub(super) struct Directory(OwnedHandle);

impl Directory {
    pub(super) fn open(root: BorrowedHandle<'_>, name: &[u16]) -> Result<Self, NTSTATUS> {
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let options = FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT;
        open(root, name, access, options).map(Self)
    }

    pub(super) fn handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }

    // <llm-prose>
    /// Calls `on_entry` for every entry in the directory, including `.` and `..`.
    /// Consumes `self` because a second listing on the same handle would continue where
    /// the first one ended.
    // </llm-prose>
    pub(super) fn read<F>(
        self,
        first_layout: EntryLayout,
        mut on_entry: F,
    ) -> Result<(), Errno>
    where
        F: FnMut(RawEntry<'_>) -> Result<(), Errno>,
    {
        // <llm-prose>
        // This buffer uses `u64` elements so it is aligned for the kernel's entries.
        // </llm-prose>
        let mut buffer = vec![0u64; 8 * 1024];
        let mut is_first_call = true;
        let mut layout = first_layout;
        loop {
            let mut status_block = IO_STATUS_BLOCK::default();
            // <llm-prose>
            // SAFETY: `self.0` is an open synchronous handle created by
            // `Directory::open`, and the kernel writes at most `size_of_val(&buffer[..])`
            // bytes into `buffer` (any bytes are valid `u64`s). Because the handle is
            // synchronous, the call finishes before returning, so the kernel doesn't
            // access `buffer` or `status_block` afterward.
            // </llm-prose>
            let status = unsafe {
                NtQueryDirectoryFile(
                    self.0.as_raw_handle(),
                    null_mut(),
                    None,
                    null(),
                    &raw mut status_block,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(&buffer[..]) as u32,
                    layout.class,
                    false,
                    null(),
                    is_first_call,
                )
            };
            // <llm-prose>
            // A filter driver above NTFS or ReFS can reject the full-ID class on the
            // first call without returning any entries, so we retry with the older class.
            // </llm-prose>
            if is_first_call && is_refusal(status) && layout.id.is_some() {
                layout = EntryLayout::WITHOUT_FULL_IDS;
                continue;
            }
            // <llm-prose>
            // A directory with no entries, such as an empty volume's root, returns
            // `STATUS_NO_SUCH_FILE` on the first call.
            // </llm-prose>
            let is_empty = is_first_call && status == STATUS_NO_SUCH_FILE;
            if status == STATUS_NO_MORE_FILES || is_empty {
                return Ok(());
            }
            if status < 0 {
                return Err(errno(status));
            }
            let written = bytes_of(&buffer).get(..status_block.Information);
            for_each_entry(written.ok_or(MALFORMED_LISTING)?, layout, &mut on_entry)?;
            is_first_call = false;
        }
    }
}

pub(super) fn bytes_of(units: &[u64]) -> &[u8] {
    // <llm-prose>
    // SAFETY: The requirements of `slice::from_raw_parts` hold:
    //
    // - The pointer and byte length come from `units`, so the range is within one
    //   allocation, the pointer is non-null, and the byte length is at most `isize::MAX`.
    // - `u8` has alignment 1.
    // - Every byte is initialized because `u64` has no padding, and every bit pattern is
    //   a valid `u8`.
    // - The returned slice borrows `units`, and `u64` can't be mutated behind a shared
    //   reference, so nothing writes to these bytes while the slice is live.
    // </llm-prose>
    unsafe { slice::from_raw_parts(units.as_ptr().cast(), size_of_val(units)) }
}

const MALFORMED_LISTING: Errno = Errno::new(ErrnoKind::Other, ERROR_INVALID_DATA as i32);

fn for_each_entry<F>(
    mut entries: &[u8],
    layout: EntryLayout,
    on_entry: &mut F,
) -> Result<(), Errno>
where
    F: FnMut(RawEntry<'_>) -> Result<(), Errno>,
{
    let mut name = Vec::new();
    loop {
        let parsed = layout.parse(entries, &mut name).ok_or(MALFORMED_LISTING)?;
        on_entry(RawEntry { name: &name, id: parsed.id })?;
        match parsed.next {
            Some(next) => entries = next,
            None => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUTS: [EntryLayout; 2] =
        [EntryLayout::WITH_FULL_IDS, EntryLayout::WITHOUT_FULL_IDS];

    fn entry(layout: EntryLayout, next: usize, name: &str, id: u128) -> Vec<u8> {
        const OTHER: u8 = 0xAA;
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut entry = vec![OTHER; layout.name];
        let mut write =
            |at: usize, bytes: &[u8]| entry[at..][..bytes.len()].copy_from_slice(bytes);
        write(0, &(next as u32).to_le_bytes());
        write(layout.name_length, &(name.len() as u32).to_le_bytes());
        if let Some(at) = layout.id {
            write(at, &id.to_le_bytes());
        }
        entry.extend(name);
        entry.resize(entry.len().max(next), OTHER);
        entry
    }

    type Found = Vec<(String, Option<u128>)>;

    fn read(entries: &[u8], layout: EntryLayout) -> Result<Found, Errno> {
        let mut found = Vec::new();
        for_each_entry(entries, layout, &mut |entry: RawEntry<'_>| {
            let name = String::from_utf16_lossy(entry.name);
            found.push((name, entry.id.map(u128::from_le_bytes)));
            Ok(())
        })?;
        Ok(found)
    }

    #[test]
    fn entries_have_their_long_names_and_full_ids() {
        const ID: u128 = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        for layout in LAYOUTS {
            let entries = [
                entry(layout, 160, "Long file name.txt", ID),
                entry(layout, 120, "a", 7),
                entry(layout, 0, "b", 8),
            ];
            let expected = [("Long file name.txt", ID), ("a", 7), ("b", 8)]
                .map(|(name, id)| (name.to_owned(), layout.id.map(|_| id)));
            assert_eq!(read(&entries.concat(), layout), Ok(expected.into()));
        }
    }

    #[test]
    fn an_entry_that_isnt_inside_the_listing_is_an_error() {
        for layout in LAYOUTS {
            let last = entry(layout, 0, "b", 1);
            let mut odd = last.clone();
            odd[layout.name_length] = 1;
            let mut overlapping =
                [entry(layout, 160, "a", 1), entry(layout, 0, "b", 1)].concat();
            overlapping[layout.name_length] = 60;
            let cases = [
                ("nothing", Vec::new()),
                ("a cut fixed part", last[..layout.name - 1].to_vec()),
                ("a cut name", last[..last.len() - 1].to_vec()),
                ("half a unit in a name", odd),
                ("nothing at the next offset", entry(layout, 160, "a", 1)),
                (
                    "a next entry after the end",
                    entry(layout, 160, "a", 1)[..152].to_vec(),
                ),
                ("overlapping entries", overlapping),
                (
                    "an entry that isn't aligned",
                    [entry(layout, 156, "a", 1), last].concat(),
                ),
            ];
            for (name, entries) in cases {
                assert_eq!(read(&entries, layout), Err(MALFORMED_LISTING), "{name}");
            }
        }
    }
}
