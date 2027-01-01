// SPDX-License-Identifier: MPL-2.0

use crate::{convert, file::none_if_replaced};
use rustix::fs::{AtFlags, Mode, OFlags, open, readlinkat, statat};
#[cfg(not(target_os = "linux"))]
use rustix::io::Errno as RawErrno;
use std::{
    ffi::OsString,
    io,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use watchgoose_core::stat::{FileKind, Stat};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub stat: Stat,
    pub target: PathBuf,
}

impl Link {
    // <llm-prose>
    /// Reads the metadata and target of the symlink at `path`, with both coming from the
    /// same symlink.
    ///
    /// Returns `None` if there is no symlink at `path`. On macOS and illumos, it also
    /// returns `None` if the symlink is replaced or changed during the call.
    ///
    /// `path` must include a directory component. For a bare `link`, pass `./link`.
    // </llm-prose>
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        none_if_replaced(Self::read_existing(path)).map(Option::flatten)
    }

    #[cfg(target_os = "linux")]
    fn read_existing(path: &Path) -> io::Result<Option<Self>> {
        // <llm-prose>
        // Opening the symlink itself means both `statat` and `readlinkat` inspect the
        // same symlink, whose target can't change.
        // </llm-prose>
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let link = open(path, flags, Mode::empty())?;
        let stat = convert::stat(&statat(&link, "", AtFlags::EMPTY_PATH)?);
        if stat.kind != FileKind::Symlink {
            return Ok(None);
        }
        let target = readlinkat(&link, "", Vec::new())?.into_bytes();
        Ok(Some(Self { stat, target: OsString::from_vec(target).into() }))
    }

    #[cfg(not(target_os = "linux"))]
    fn read_existing(path: &Path) -> io::Result<Option<Self>> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        // <llm-prose>
        // Another process can replace the symlink between calls, so we compare `statat`
        // before and after `readlinkat`. Even if symlink A is swapped for B during
        // `readlinkat` and renamed back, those renames change A's ctime, which is part of
        // `Stat`.
        // </llm-prose>
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let dir = open(parent, flags, Mode::empty())?;
        let stat = || -> io::Result<Stat> {
            Ok(convert::stat(&statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?))
        };
        let before = stat()?;
        let target = match readlinkat(&dir, name, Vec::new()) {
            Ok(target) => target.into_bytes(),
            Err(RawErrno::INVAL) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let link = Self { stat: before, target: OsString::from_vec(target).into() };
        Ok((stat()? == before && before.kind == FileKind::Symlink).then_some(link))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};
    #[cfg(not(target_os = "illumos"))]
    use std::{
        sync::mpsc::{self, TryRecvError},
        thread,
    };

    // <llm-prose>
    // The two targets have different lengths so `stat.size` identifies which symlink the
    // metadata came from.
    // </llm-prose>
    #[cfg(not(target_os = "illumos"))]
    #[test]
    fn a_target_belongs_to_the_metadata_if_directories_are_exchanged() {
        let base = tempfile::tempdir().expect("test directory created");
        let [p, q, away] = ["p", "q", "away"].map(|name| base.path().join(name));
        for (dir, target) in [(&p, "x"), (&q, "a-long-target")] {
            fs::create_dir(dir).expect("directory created");
            symlink(target, dir.join("link")).expect("symlink created");
        }
        let renames = [(&p, &away), (&q, &p), (&away, &q)];
        thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            let renaming = scope.spawn(move || {
                while stopped.try_recv() == Err(TryRecvError::Empty) {
                    for (from, to) in renames {
                        fs::rename(from, to).expect("directory renamed");
                    }
                }
            });
            let mut found = 0;
            while found < 50_000 {
                assert!(!renaming.is_finished(), "the directories are still exchanged");
                let link = Link::read(&p.join("link")).expect("the link can be read");
                let Some(Link { stat, target }) = link else { continue };
                found += 1;
                assert_eq!(stat.size, target.as_os_str().len() as u64, "{target:?}");
            }
            drop(stop);
        });
    }

    #[test]
    fn only_symlinks_have_a_target() {
        let base = tempfile::tempdir().expect("test directory created");
        let path = |name: &str| base.path().join(name);
        fs::write(path("file"), "").expect("file written");
        fs::create_dir(path("dir")).expect("directory created");
        symlink("gone", path("link")).expect("symlink created");
        let target = |name: &str| {
            let link = Link::read(&path(name)).expect("it can be read");
            link.map(|link| link.target)
        };
        assert_eq!(target("file"), None);
        assert_eq!(target("dir"), None);
        assert_eq!(target("gone"), None);
        assert_eq!(target("link"), Some(PathBuf::from("gone")));
    }
}
