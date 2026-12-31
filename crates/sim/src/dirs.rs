// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Implements `DirSys` on `SimFs` for tests.
//!
//! Every method except `now` and `uptime` simulates a system call and calls
//! `World::enter_call` first, so a test can change files before the call runs.
// </llm-prose>

use crate::{
    fs::{EACCES, ENOENT, Object, SimFs},
    world::SharedWorld,
};
use std::{collections::BTreeSet, time::Duration};
use watchy_core::{
    dirs::{DirSys, Entry, EventSupport, Found, Mount},
    errno::Errno,
    path::{Name, RelPath},
    stat::{Ino, Stat, Timestamp},
};

#[derive(Clone, Debug)]
pub struct SimDirs {
    world: SharedWorld,
}

impl SimDirs {
    pub fn new(world: SharedWorld) -> Self {
        Self { world }
    }
}

impl DirSys for SimDirs {
    type Dir = DirHandle;
    type Reader = DirReader;

    fn now(&mut self) -> Timestamp {
        self.world.borrow().fs.now()
    }

    fn uptime(&mut self) -> Duration {
        self.world.borrow().fs.uptime()
    }

    fn open_root(&mut self) -> Result<DirHandle, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("open root"))?;
        DirHandle::open(&world.fs, world.root_ino()?)
    }

    fn open_dir(&mut self, root: &DirHandle, path: &RelPath) -> Result<DirHandle, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("open {path:?}"))?;
        let root = root.live_ino(&world.fs).ok_or(ENOENT)?;
        let ino = world.fs.resolve_from(root, path)?;
        DirHandle::open(&world.fs, ino)
    }

    fn open_parent(
        &mut self,
        root: &DirHandle,
        path: &RelPath,
    ) -> Result<DirHandle, Errno> {
        // <llm-prose>
        // `open_parent` must succeed without read permission. Delegating works because
        // only `start_reading` checks it.
        // </llm-prose>
        self.open_dir(root, path)
    }

    fn stat_in(&mut self, dir: &DirHandle, name: &Name) -> Result<Found, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("stat {name:?}"))?;
        world.looks.stats += 1;
        let dir = dir.live_ino(&world.fs).ok_or(ENOENT)?;
        let ino = world.fs.lookup_in(dir, name.as_bytes())?;
        let inode = world.fs.inode(ino).ok_or(ENOENT)?;
        let mount = (!world.hides_mounts).then_some(inode.mount);
        Ok(Found { stat: world.fs.stat_inode(ino), mount })
    }

    fn stat_dir(&mut self, dir: &DirHandle) -> Result<Found, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("fstat"))?;
        world.looks.stats += 1;
        let mount = (!world.hides_mounts).then_some(dir.mount);
        Ok(Found { stat: dir.stat(&world.fs), mount })
    }

    fn start_reading(&mut self, dir: &DirHandle) -> Result<DirReader, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("open for reading"))?;
        world.looks.listings += 1;
        DirReader::open(&world.fs, dir)
    }

    fn read_dir(&mut self, reader: &mut DirReader) -> Result<Option<Vec<Entry>>, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("getdents"))?;
        // <llm-prose>
        // Each batch has one entry so tests can change the directory between any two
        // names.
        // </llm-prose>
        let Some((name, _)) = reader.next_entry(&world.fs) else { return Ok(None) };
        Ok(Some(vec![Entry { name, found: None }]))
    }

    fn event_support(&mut self, dir: &DirHandle) -> Result<EventSupport, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("fstatfs"))?;
        Ok(if dir.is_remote { EventSupport::Partial } else { EventSupport::Local })
    }
}

#[derive(Clone, Debug)]
pub struct DirHandle {
    dir: Object,
    opened: Stat,
    mount: Mount,
    is_remote: bool,
}

impl DirHandle {
    fn open(fs: &SimFs, ino: Ino) -> Result<Self, Errno> {
        let inode = fs.inode(ino).ok_or(ENOENT)?;
        fs.entries(ino)?;
        Ok(Self {
            dir: fs.object(ino).ok_or(ENOENT)?,
            opened: fs.stat_inode(ino),
            mount: inode.mount,
            is_remote: fs.is_remote(ino),
        })
    }

    pub(crate) fn live_ino(&self, fs: &SimFs) -> Option<Ino> {
        fs.exists(self.dir).then_some(self.dir.ino)
    }

    // <llm-prose>
    /// Returns the directory's metadata.
    ///
    /// `SimFs` drops a deleted directory's inode, so this falls back to open-time
    /// metadata with `nlink` set to 0, as `fstat` does on Linux.
    // </llm-prose>
    pub fn stat(&self, fs: &SimFs) -> Stat {
        match self.live_ino(fs) {
            Some(ino) => fs.stat_inode(ino),
            None => Stat { nlink: 0, ..self.opened },
        }
    }
}

#[derive(Debug)]
pub struct DirReader {
    dir: DirHandle,
    returned: BTreeSet<(Name, Ino)>,
}

impl DirReader {
    fn open(fs: &SimFs, dir: &DirHandle) -> Result<Self, Errno> {
        if let Some(ino) = dir.live_ino(fs) {
            if !fs.is_readable(ino) {
                return Err(EACCES);
            }
            fs.entries(ino)?;
        }
        Ok(Self { dir: dir.clone(), returned: BTreeSet::new() })
    }

    // <llm-prose>
    // We track returned entries instead of an index because deleting an entry in `SimFs`
    // shifts later entries, and watchy treats a skipped name as deleted.
    // </llm-prose>
    fn next_entry(&mut self, fs: &SimFs) -> Option<(Name, Ino)> {
        let entries = fs.entries(self.dir.live_ino(fs)?).ok()?;
        let next = entries.iter().find(|entry| !self.returned.contains(entry))?.clone();
        self.returned.insert(next.clone());
        Some(next)
    }
}
