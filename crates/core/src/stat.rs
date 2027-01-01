// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! File metadata independent of the operating system.
//!
//! Two writes within the same timestamp granularity can leave a file's metadata
//! unchanged, so metadata with recent timestamps is _racy_, and gander counts the file as
//! changed even if it sees the same metadata later.
// </llm-prose>

use std::fmt;
#[cfg(windows)]
use std::num::NonZeroI64;

// <llm-prose>
/// Seconds and nanoseconds since the Unix epoch.
///
/// `nanos` is under one billion and counts forward from `secs`, even before 1970 (1.5
/// seconds before 1970 is `secs: -2, nanos: 500_000_000`). The derived `Ord` depends on
/// this.
// </llm-prose>
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl Timestamp {
    // <llm-prose>
    /// Maximum age, in seconds, at which a timestamp counts as recent.
    ///
    /// This window accounts for local file system timestamp granularity (two seconds on
    /// FAT) and in-progress writes, which update timestamps before copying the data.
    /// Don't shorten it for file systems with finer granularity.
    // </llm-prose>
    pub const RACY_WINDOW_SECS: i64 = 2;

    // <llm-prose>
    /// Normalizes raw seconds and nanoseconds from a system call. On macOS, `nanos` is
    /// negative for times before 1970 that aren't whole seconds.
    // </llm-prose>
    pub fn from_raw(secs: i64, nanos: i64) -> Self {
        const NANOS_PER_SEC: i64 = 1_000_000_000;
        let nanos_forward = u32::try_from(nanos.rem_euclid(NANOS_PER_SEC));
        Self {
            secs: secs.saturating_add(nanos.div_euclid(NANOS_PER_SEC)),
            nanos: nanos_forward.expect("the remainder is below one second"),
        }
    }

    // <llm-prose>
    /// Converts a Windows file time, measured in 100-nanosecond intervals since 1601.
    // </llm-prose>
    pub fn from_windows(file_time: i64) -> Self {
        const STEPS_PER_SEC: i64 = 10_000_000;
        const SECS_FROM_1601_TO_1970: i64 = 11_644_473_600;
        Self::from_raw(
            file_time.div_euclid(STEPS_PER_SEC) - SECS_FROM_1601_TO_1970,
            file_time.rem_euclid(STEPS_PER_SEC) * 100,
        )
    }

    // <llm-prose>
    /// Returns true if a write after `observed` could leave this timestamp unchanged.
    ///
    /// Timestamps after `observed` also count, regardless of how far ahead they are,
    /// because a network server uses its own clock.
    // </llm-prose>
    pub fn is_racy_when_observed_at(self, observed: Timestamp) -> bool {
        let trusted_until = Timestamp {
            secs: self.secs.saturating_add(Self::RACY_WINDOW_SECS),
            nanos: self.nanos,
        };
        observed <= trusted_until
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:09}", self.secs, self.nanos)
    }
}

// <llm-prose>
/// The type of a file, such as a directory or a symlink.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
    CharDevice,
    BlockDevice,
    // <llm-prose>
    /// A door, which illumos uses for calls between processes.
    // </llm-prose>
    Door,
    Unknown,
}

// <llm-prose>
/// Device and inode numbers that identify an existing file or directory. The ID can be
/// reused after deletion.
///
/// On Windows, a file ID is 128 bits: `ino` holds the lower half (which callers see as
/// the inode number), and `ino_high` holds the upper half.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId {
    pub dev: DeviceId,
    pub ino: Ino,
    pub ino_high: InoHigh,
}

impl FileId {
    // <llm-prose>
    /// Creates a `FileId` for Unix, where `ino_high` is always zero.
    // </llm-prose>
    pub const fn from_unix(dev: DeviceId, ino: Ino) -> Self {
        Self { dev, ino, ino_high: InoHigh(0) }
    }
}

// <llm-prose>
/// The device containing a file, or the volume's serial number on Windows.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub u64);

// <llm-prose>
/// An inode number, or the lower 64 bits of a Windows file ID.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ino(pub u64);

// <llm-prose>
/// The upper 64 bits of a 128-bit file ID.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InoHigh(pub u64);

// <llm-prose>
/// The metadata gander tracks for a path. It leaves out access time, so reading a file
/// doesn't change its `Stat`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stat {
    pub kind: FileKind,
    pub id: FileId,
    pub size: u64,
    pub permissions: Permissions,
    pub uid: Uid,
    pub gid: Gid,
    pub nlink: u64,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    // <llm-prose>
    /// File creation time. It's always `None` outside Windows, since only Windows reports
    /// it to gander.
    // </llm-prose>
    pub birth: Option<BirthTime>,
}

impl Stat {
    // <llm-prose>
    /// Returns true if a change after `observed` could leave this metadata unchanged.
    ///
    /// - A recent ctime, or any ctime after `observed`, makes this return true.
    /// - An mtime within `RACY_WINDOW_SECS` of `observed` does too, because some file
    ///   systems (such as FAT) update only mtime on a write. Programs can set mtime
    ///   arbitrarily, so times further after `observed` are ignored.
    ///
    /// Note that this can return false for a freshly written file on a network file
    /// system that updates only mtime, if the server's clock is ahead of ours.
    // </llm-prose>
    pub fn is_racy_when_observed_at(&self, observed: Timestamp) -> bool {
        let soon = Timestamp {
            secs: observed.secs.saturating_add(Timestamp::RACY_WINDOW_SECS),
            nanos: observed.nanos,
        };
        self.ctime.is_racy_when_observed_at(observed)
            || self.mtime.is_racy_when_observed_at(observed) && self.mtime <= soon
    }
}

// <llm-prose>
/// A file's creation time (called birth time on Unix). This type has values only on
/// Windows, so `Option<BirthTime>` takes zero bytes elsewhere.
// </llm-prose>
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BirthTime(NonZeroI64);

#[cfg(windows)]
impl BirthTime {
    // <llm-prose>
    /// Converts a Windows file time (see `Timestamp::from_windows`). Zero maps to `None`,
    /// since file systems report 0 when they don't track creation times.
    // </llm-prose>
    pub fn from_windows(file_time: i64) -> Option<Self> {
        NonZeroI64::new(file_time).map(Self)
    }

    pub fn to_windows(self) -> i64 {
        self.0.get()
    }

    pub fn time(self) -> Timestamp {
        Timestamp::from_windows(self.0.get())
    }
}

// <llm-prose>
/// A file's creation time. Because only Windows reports it to gander, this type is
/// uninhabited on other operating systems.
// </llm-prose>
#[cfg(not(windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BirthTime {}

#[cfg(not(windows))]
impl BirthTime {
    pub fn time(self) -> Timestamp {
        match self {}
    }
}

// <llm-prose>
/// The permission bits of a file mode, including setuid, setgid, and sticky bits. The
/// file type is stored in `Stat::kind` instead.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Permissions(u32);

impl Permissions {
    pub const fn new(mode: u32) -> Self {
        Self(mode & 0o7777)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }
}

// <llm-prose>
/// A file's owner ID. It's always 0 on Windows.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uid(pub u32);

// <llm-prose>
/// A file's group ID. It's always 0 on Windows.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Gid(pub u32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_file_times_count_from_1601() {
        for (file_time, secs, nanos) in [
            (0, -11_644_473_600, 0),
            (1, -11_644_473_600, 100),
            (116_444_736_000_000_000, 0, 0),
            (116_444_735_999_999_999, -1, 999_999_900),
            (116_444_736_000_000_001, 0, 100),
            (133_500_000_000_000_000, 1_705_526_400, 0),
            (-1, -11_644_473_601, 999_999_900),
        ] {
            let expected = Timestamp { secs, nanos };
            assert_eq!(Timestamp::from_windows(file_time), expected, "{file_time}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_birth_time_is_the_file_time_that_the_system_reported() {
        assert_eq!(BirthTime::from_windows(0), None);
        for file_time in
            [1, -1, 116_444_736_000_000_000, 133_500_000_000_000_001, i64::MAX]
        {
            let birth = BirthTime::from_windows(file_time).expect("the time is reported");
            assert_eq!(birth.time(), Timestamp::from_windows(file_time), "{file_time}");
        }
    }

    #[test]
    fn a_birth_time_takes_no_space_where_no_system_reports_one() {
        let expected = if cfg!(windows) { (8, 96) } else { (0, 88) };
        assert_eq!((size_of::<Option<BirthTime>>(), size_of::<Stat>()), expected);
    }

    #[test]
    fn a_file_is_racy_if_either_timestamp_is_recent() {
        let at = |secs| Timestamp { secs, nanos: 0 };
        let stat = |mtime, ctime| Stat {
            kind: FileKind::File,
            id: FileId::from_unix(DeviceId(1), Ino(1)),
            size: 0,
            permissions: Permissions::new(0o644),
            uid: Uid(0),
            gid: Gid(0),
            nlink: 1,
            mtime: at(mtime),
            ctime: at(ctime),
            birth: None,
        };
        for (mtime, ctime, is_racy) in [
            (50, 50, false),
            (50, 98, true),
            (98, 50, true),
            (97, 97, false),
            (102, 50, true),
            (103, 50, false),
            (50, 1_000, true),
        ] {
            let stat = stat(mtime, ctime);
            assert_eq!(stat.is_racy_when_observed_at(at(100)), is_racy, "{stat:?}");
        }
    }

    #[test]
    fn nanoseconds_count_forward() {
        let time = Timestamp::from_raw;
        assert_eq!(time(7, 5), Timestamp { secs: 7, nanos: 5 });
        assert_eq!(time(0, -500_000_000), Timestamp { secs: -1, nanos: 500_000_000 });
        assert_eq!(time(-3, -1), Timestamp { secs: -4, nanos: 999_999_999 });
        assert_eq!(time(-4, 999_999_999), Timestamp { secs: -4, nanos: 999_999_999 });
        assert_eq!(time(i64::MIN, -1), Timestamp { secs: i64::MIN, nanos: 999_999_999 });
    }
}
