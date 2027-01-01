// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use crate::{convert::errno, fs_type::FsType, macos};
#[cfg(target_os = "illumos")]
use crate::{convert::io_errno, fs_type::FsType, illumos};
#[cfg(target_os = "linux")]
use crate::{convert::lookup_errno, linux};
#[cfg(target_os = "macos")]
use rustix::fs::statfs;
#[cfg(target_os = "linux")]
use rustix::fs::{Mode, OFlags, open};
use std::path::Path;
use watchgoose_core::{dirs::EventSupport, errno::Errno};

// <llm-prose>
/// The file system that a directory is on.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirFileSystem {
    event_support: EventSupport,
    // <llm-prose>
    /// The operating system's name for the type, such as `nfs4`, if it's known.
    // </llm-prose>
    pub name: Option<String>,
}

impl DirFileSystem {
    #[cfg(target_os = "linux")]
    pub fn of(dir: &Path) -> Result<Self, Errno> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let dir = open(dir, flags, Mode::empty()).map_err(lookup_errno)?;
        let event_support = linux::event_support(&dir)?;
        Ok(Self { event_support, name: linux::file_system_name(&dir) })
    }

    // <llm-prose>
    /// Returns the file system of `dir`, without checking which volume holds gander's
    /// cookie files. If `DirSys::event_support` returns `Partial` for APFS or HFS+, the
    /// reason is that `dir` is on a different volume, so `name` says that.
    // </llm-prose>
    #[cfg(target_os = "macos")]
    pub fn of(dir: &Path) -> Result<Self, Errno> {
        let fs_type = FsType::from_statfs(&statfs(dir).map_err(errno)?);
        let event_support = macos::support_of(&fs_type);
        let name = match event_support {
            EventSupport::Local | EventSupport::LocalWithNotes => format!(
                "{}, on another volume than watchgoose's temporary files",
                fs_type.as_str()
            ),
            EventSupport::Partial => fs_type.as_str().to_owned(),
        };
        Ok(Self { event_support, name: Some(name) })
    }

    #[cfg(target_os = "illumos")]
    pub fn of(dir: &Path) -> Result<Self, Errno> {
        let fs_type = FsType::of(dir).map_err(io_errno)?;
        let name = Some(fs_type.as_str().to_owned());
        Ok(Self { event_support: illumos::support_of(&fs_type), name })
    }

    // <llm-prose>
    /// On Windows, opening a root already refuses every file system that would need full
    /// crawls.
    // </llm-prose>
    #[cfg(windows)]
    pub fn of(_dir: &Path) -> Result<Self, Errno> {
        Ok(Self { event_support: EventSupport::Local, name: None })
    }

    pub fn needs_full_crawls(&self) -> bool {
        match self.event_support {
            EventSupport::Local | EventSupport::LocalWithNotes => false,
            EventSupport::Partial => true,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_type_has_a_name() {
        let proc = DirFileSystem::of(Path::new("/proc")).expect("it is mounted");
        let expected = DirFileSystem {
            event_support: EventSupport::Partial,
            name: Some("proc".to_owned()),
        };
        assert_eq!(proc, expected);
    }
}
