// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Implements `DirSys` on `SimFs` for tests.
//!
//! Every method except `now` and `uptime` simulates a system call and calls
//! `World::enter_call` first, so a test can change files before the call runs.
// </llm-prose>

use crate::{
    fs::{EACCES, ENOENT, Object, SimFs},
    world::{OpenDescriptor, SharedWorld, System},
};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};
use watchgoose_core::{
    dirs::{DirSys, Entry, EventSupport, Found, Mount},
    errno::Errno,
    path::{Name, RelPath},
    stat::{FileKind, Ino, Stat, Timestamp},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListingRule {
    // <llm-prose>
    /// Returns a file again if it's renamed to a previously returned name.
    // </llm-prose>
    Live,
    // <llm-prose>
    /// Omits names added after `start_reading`, as on btrfs.
    // </llm-prose>
    FrozenAtOpen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListedMetadata {
    None,
    // <llm-prose>
    /// Includes metadata only for regular files. This models gander's macOS listing,
    /// where metadata for other kinds might not match a stat.
    // </llm-prose>
    Files,
}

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
        let file = world.take_descriptor()?;
        DirHandle::open(&world.fs, world.root_ino()?, file)
    }

    fn open_dir(&mut self, root: &DirHandle, path: &RelPath) -> Result<DirHandle, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("open {path:?}"))?;
        let file = world.take_descriptor()?;
        let root = root.live_ino(&world.fs).ok_or(ENOENT)?;
        let ino = world.fs.resolve_from(root, path)?;
        DirHandle::open(&world.fs, ino, file)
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
        // <llm-prose>
        // On macOS, gander opens directories with `O_EVTONLY`, and a deleted directory
        // can't be statted through such a file descriptor. This also fails for a root
        // from `open_root`, even though the real one doesn't use `O_EVTONLY`.
        // </llm-prose>
        if world.system == System::MacOs && dir.live_ino(&world.fs).is_none() {
            return Err(ENOENT);
        }
        Ok(Found { stat: dir.stat(&world.fs), mount })
    }

    fn start_reading(&mut self, dir: &DirHandle) -> Result<DirReader, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("open for reading"))?;
        world.looks.listings += 1;
        // <llm-prose>
        // Real listings open a second descriptor, except on macOS when `getattrlistbulk`
        // works.
        // </llm-prose>
        let opens_again = world.system != System::MacOs || world.lists_names_only;
        let file = if opens_again { Some(world.take_descriptor()?) } else { None };
        DirReader::open(&world.fs, dir, world.listing, file)
    }

    fn read_dir(&mut self, reader: &mut DirReader) -> Result<Option<Vec<Entry>>, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("getdents"))?;
        // <llm-prose>
        // Each batch has one entry so tests can change the directory between any two
        // names.
        // </llm-prose>
        let Some((name, ino)) = reader.next_entry(&world.fs) else { return Ok(None) };
        reader.last = Some(ino);
        let found = match world.listed_metadata {
            ListedMetadata::None => None,
            ListedMetadata::Files if world.lists_names_only => None,
            ListedMetadata::Files => reader.find_file(&world.fs, &name),
        };
        Ok(Some(vec![Entry { name, found }]))
    }

    fn event_support(&mut self, dir: &DirHandle) -> Result<EventSupport, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("fstatfs"))?;
        Ok(if dir.is_remote || world.has_no_cookies(dir.mount.id) {
            EventSupport::Partial
        } else if world.system == System::MacOs {
            EventSupport::LocalWithNotes
        } else {
            EventSupport::Local
        })
    }
}

#[derive(Clone, Debug)]
pub struct DirHandle {
    _file: OpenDescriptor,
    dir: Object,
    opened: Stat,
    mount: Mount,
    is_remote: bool,
}

impl DirHandle {
    fn open(fs: &SimFs, ino: Ino, file: OpenDescriptor) -> Result<Self, Errno> {
        let inode = fs.inode(ino).ok_or(ENOENT)?;
        fs.entries(ino)?;
        Ok(Self {
            _file: file,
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
    _file: Option<OpenDescriptor>,
    dir: DirHandle,
    returned: BTreeSet<(Name, Ino)>,
    frozen: Option<VecDeque<(Name, Ino)>>,
    pub(crate) last: Option<Ino>,
}

impl DirReader {
    fn open(
        fs: &SimFs,
        dir: &DirHandle,
        listing: ListingRule,
        file: Option<OpenDescriptor>,
    ) -> Result<Self, Errno> {
        let entries = match dir.live_ino(fs) {
            Some(ino) if !fs.is_readable(ino) => return Err(EACCES),
            Some(ino) => fs.entries(ino)?,
            None => &[],
        };
        let frozen = match listing {
            ListingRule::Live => None,
            ListingRule::FrozenAtOpen => Some(entries.iter().cloned().collect()),
        };
        Ok(Self {
            _file: file,
            dir: dir.clone(),
            returned: BTreeSet::new(),
            frozen,
            last: None,
        })
    }

    fn find_file(&self, fs: &SimFs, name: &Name) -> Option<Found> {
        let dir = self.dir.live_ino(fs)?;
        let ino = fs.lookup_in(dir, name.as_bytes()).ok()?;
        let stat = fs.stat_inode(ino);
        let mount = Some(fs.inode(ino)?.mount);
        (stat.kind == FileKind::File).then_some(Found { stat, mount })
    }

    // <llm-prose>
    // We track returned entries instead of an index because deleting an entry in `SimFs`
    // shifts later entries, and gander treats a skipped name as deleted.
    // </llm-prose>
    fn next_entry(&mut self, fs: &SimFs) -> Option<(Name, Ino)> {
        if let Some(frozen) = &mut self.frozen {
            return frozen.pop_front();
        }
        let entries = fs.entries(self.dir.live_ino(fs)?).ok()?;
        let next = entries.iter().find(|entry| !self.returned.contains(entry))?.clone();
        self.returned.insert(next.clone());
        Some(next)
    }
}
