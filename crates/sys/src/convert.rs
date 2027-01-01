// SPDX-License-Identifier: MPL-2.0

#[cfg(not(target_os = "linux"))]
use rustix::fd::OwnedFd;
use rustix::{
    fs::{Dir, FileType, RawMode, Stat as RawStat, fstat},
    io::Errno as RawErrno,
    time::{ClockId, clock_gettime},
};
use std::{
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    time::Duration,
};
#[cfg(not(target_os = "linux"))]
use watchgoose_core::dirs::Found;
use watchgoose_core::{
    dirs::Entry,
    errno::Errno,
    path::Name,
    stat::{DeviceId, FileId, FileKind, Gid, Ino, Permissions, Stat, Timestamp, Uid},
};

pub(crate) fn errno(error: RawErrno) -> Errno {
    Errno::from_unix(error.raw_os_error())
}

pub(crate) fn io_errno(error: io::Error) -> Errno {
    os_errno(error.raw_os_error().unwrap_or(RawErrno::IO.raw_os_error()))
}

pub fn os_errno(number: i32) -> Errno {
    Errno::from_unix(number)
}

// <llm-prose>
/// Returns an open file's metadata as a [`Stat`], matching what gander records in a view.
// </llm-prose>
pub fn stat_file(file: &File) -> io::Result<Stat> {
    Ok(stat(&fstat(file)?))
}

// <llm-prose>
// Some calls fail with `ELOOP` when a symlink replaces a directory, and `ENOTDIR` makes
// gander treat the directory as removed instead of unreadable.
// </llm-prose>
pub(crate) fn lookup_errno(error: RawErrno) -> Errno {
    match error {
        RawErrno::LOOP => errno(RawErrno::NOTDIR),
        other => errno(other),
    }
}

pub(crate) fn now() -> Timestamp {
    let now = clock_gettime(ClockId::Realtime);
    Timestamp::from_raw(now.tv_sec, now.tv_nsec)
}

// <llm-prose>
// Uptime must include time spent asleep, which Linux's `CLOCK_MONOTONIC` and macOS's
// `CLOCK_UPTIME_RAW` exclude.
// </llm-prose>
#[cfg(not(target_os = "macos"))]
pub(crate) fn uptime() -> Duration {
    #[cfg(target_os = "linux")]
    const CLOCK: ClockId = ClockId::Boottime;
    #[cfg(not(target_os = "linux"))]
    const CLOCK: ClockId = ClockId::Monotonic;
    Duration::try_from(clock_gettime(CLOCK)).expect("an uptime isn't negative")
}

#[cfg(target_os = "macos")]
pub(crate) fn uptime() -> Duration {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // <llm-prose>
    // SAFETY: `&raw mut now` is valid for writing a `libc::timespec`.
    // </llm-prose>
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &raw mut now) };
    assert_eq!(result, 0, "the system has this clock");
    Duration::new(
        u64::try_from(now.tv_sec).expect("an uptime isn't negative"),
        u32::try_from(now.tv_nsec).expect("nanoseconds fit"),
    )
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn found(raw: &RawStat) -> Found {
    Found { stat: stat(raw), mount: None }
}

#[allow(clippy::unnecessary_cast)]
pub(crate) fn stat(raw: &RawStat) -> Stat {
    Stat {
        kind: kind(raw.st_mode as u32),
        id: FileId::from_unix(DeviceId(raw.st_dev as u64), Ino(raw.st_ino as u64)),
        size: raw.st_size as u64,
        permissions: Permissions::new(raw.st_mode as u32),
        uid: Uid(raw.st_uid),
        gid: Gid(raw.st_gid),
        nlink: raw.st_nlink as u64,
        mtime: Timestamp::from_raw(raw.st_mtime as i64, raw.st_mtime_nsec as i64),
        ctime: Timestamp::from_raw(raw.st_ctime as i64, raw.st_ctime_nsec as i64),
        birth: None,
    }
}

pub fn stat_of_metadata(metadata: &Metadata) -> Stat {
    Stat {
        kind: kind(metadata.mode()),
        id: FileId::from_unix(DeviceId(metadata.dev()), Ino(metadata.ino())),
        size: metadata.size(),
        permissions: Permissions::new(metadata.mode()),
        uid: Uid(metadata.uid()),
        gid: Gid(metadata.gid()),
        nlink: metadata.nlink(),
        mtime: Timestamp::from_raw(metadata.mtime(), metadata.mtime_nsec()),
        ctime: Timestamp::from_raw(metadata.ctime(), metadata.ctime_nsec()),
        birth: None,
    }
}

#[cfg(target_os = "illumos")]
fn is_door(mode: u32) -> bool {
    const S_IFMT: u32 = 0o170_000;
    const S_IFDOOR: u32 = 0o150_000;
    mode & S_IFMT == S_IFDOOR
}

#[cfg(not(target_os = "illumos"))]
fn is_door(_mode: u32) -> bool {
    false
}

#[allow(clippy::unnecessary_cast)]
pub(crate) fn kind(mode: u32) -> FileKind {
    match FileType::from_raw_mode(mode as RawMode) {
        FileType::RegularFile => FileKind::File,
        FileType::Directory => FileKind::Dir,
        FileType::Symlink => FileKind::Symlink,
        FileType::Fifo => FileKind::Fifo,
        FileType::Socket => FileKind::Socket,
        FileType::CharacterDevice => FileKind::CharDevice,
        FileType::BlockDevice => FileKind::BlockDevice,
        FileType::Unknown if is_door(mode) => FileKind::Door,
        FileType::Unknown => FileKind::Unknown,
    }
}

// <llm-prose>
// Opening `.` would require search permission, whereas duplicating the file descriptor
// works without it. The duplicate shares `dir`'s file offset.
// </llm-prose>
#[cfg(not(target_os = "linux"))]
pub(crate) fn read_from_start(dir: &OwnedFd) -> Result<Dir, Errno> {
    let mut reader = Dir::new(dir.try_clone().map_err(io_errno)?).map_err(errno)?;
    reader.rewind();
    Ok(reader)
}

pub(crate) fn next_names(entries: &mut Dir) -> Result<Option<Vec<Entry>>, Errno> {
    const BATCH: usize = 1024;
    let mut names = Vec::new();
    while names.len() < BATCH {
        let Some(entry) = entries.read() else { break };
        let entry = entry.map_err(errno)?;
        match entry.file_name().to_bytes() {
            b"." | b".." => {}
            bytes => {
                let name = Name::new(bytes).map_err(|_| errno(RawErrno::IO))?;
                names.push(Entry { name, found: None });
            }
        }
    }
    Ok(if names.is_empty() { None } else { Some(names) })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    // <llm-prose>
    // A wrong clock fails this test only if the machine has slept since boot, which
    // `unshare -Tr --boottime 1000` simulates.
    // </llm-prose>
    #[test]
    fn the_uptime_includes_sleep() {
        let with_sleep = || {
            let now = clock_gettime(ClockId::Boottime);
            Duration::try_from(now).expect("an uptime isn't negative")
        };
        let before = with_sleep();
        let uptime = uptime();
        assert!(before <= uptime && uptime <= with_sleep(), "{before:?}, {uptime:?}");
    }
}

#[cfg(all(test, target_os = "illumos"))]
mod door_tests {
    use super::*;

    #[test]
    fn doors_are_recognized() {
        assert_eq!(kind(0o150_644), FileKind::Door);
        assert_eq!(kind(0o140_644), FileKind::Socket);
    }
}
