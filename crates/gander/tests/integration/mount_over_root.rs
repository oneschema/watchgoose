// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! This test drives `watchgoose_core`'s engine directly on the real kernel through
//! `MountsOverRoot` so it can mount right after a sync opens the root.
// </llm-prose>

use crate::{
    helpers::test_dir,
    namespace::{run, with_mount_privileges},
};
use rustix::fd::OwnedFd;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use watchgoose_core::{
    dirs::{DirSys, Entry, EventSupport, Found},
    engine::{Engine, SyncMode},
    errno::Errno,
    inotify::Inotify,
    path::{Name, RelPath},
    stat::Timestamp,
    store::Store,
};
use watchgoose_sys::linux::{LinuxDirs, LinuxInotify};

// <llm-prose>
/// Because `open_root` opens the directory before mounting over it, the rest of that sync
/// still sees the old tree.
// </llm-prose>
struct MountsOverRoot {
    dirs: LinuxDirs,
    root: PathBuf,
    syncs_before_mount: usize,
}

impl DirSys for MountsOverRoot {
    type Dir = OwnedFd;
    type Reader = <LinuxDirs as DirSys>::Reader;

    fn now(&mut self) -> Timestamp {
        self.dirs.now()
    }

    fn uptime(&mut self) -> Duration {
        self.dirs.uptime()
    }

    fn open_root(&mut self) -> Result<OwnedFd, Errno> {
        let root = self.dirs.open_root();
        if self.syncs_before_mount == 0 {
            run("mount", &[Path::new("--bind"), &self.root, &self.root]);
        }
        // <llm-prose>
        // Wrapping from 0 to `usize::MAX` stops later syncs from mounting again.
        // </llm-prose>
        self.syncs_before_mount = self.syncs_before_mount.wrapping_sub(1);
        root
    }

    fn open_dir(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        self.dirs.open_dir(root, path)
    }

    fn open_parent(&mut self, root: &OwnedFd, path: &RelPath) -> Result<OwnedFd, Errno> {
        self.dirs.open_parent(root, path)
    }

    fn stat_in(&mut self, dir: &OwnedFd, name: &Name) -> Result<Found, Errno> {
        self.dirs.stat_in(dir, name)
    }

    fn stat_dir(&mut self, dir: &OwnedFd) -> Result<Found, Errno> {
        self.dirs.stat_dir(dir)
    }

    fn start_reading(&mut self, dir: &OwnedFd) -> Result<Self::Reader, Errno> {
        self.dirs.start_reading(dir)
    }

    fn read_dir(
        &mut self,
        reader: &mut Self::Reader,
    ) -> Result<Option<Vec<Entry>>, Errno> {
        self.dirs.read_dir(reader)
    }

    fn event_support(&mut self, dir: &OwnedFd) -> Result<EventSupport, Errno> {
        self.dirs.event_support(dir)
    }
}

#[test]
fn a_mount_over_the_root_during_a_sync_is_noticed() {
    with_mount_privileges(
        "mount_over_root::a_mount_over_the_root_during_a_sync_is_noticed",
        || {
            let base = test_dir();
            let root =
                base.path().canonicalize().expect("the directory is there").join("root");
            let below = root.join("below");
            fs::create_dir_all(&below).expect("directory created");
            // <llm-prose>
            // `mount --bind` omits file systems mounted below the root, so bind-mounting
            // `root` later hides this tmpfs and exposes `hidden`.
            // </llm-prose>
            fs::write(below.join("hidden"), "").expect("file written");
            let tmpfs = Path::new("tmpfs");
            run("mount", &[Path::new("-t"), tmpfs, tmpfs, &below]);
            fs::write(below.join("mounted"), "").expect("file written");

            let dirs = MountsOverRoot {
                dirs: LinuxDirs::new(root.clone()),
                root: root.clone(),
                syncs_before_mount: 1,
            };
            let inotify = LinuxInotify::new(root).expect("inotify is available");
            let mut engine = Engine::new(Inotify::new(dirs, inotify));
            let mut store = Store::new();
            let paths = |store: &Store| -> BTreeSet<String> {
                store.iter().map(|(path, ..)| path.to_string()).collect()
            };
            let expected =
                |file: &str| BTreeSet::from([".", "below", file].map(String::from));
            engine.sync(SyncMode::Events, &mut store).expect("the root is there");
            assert_eq!(paths(&store), expected("below/mounted"));
            // <llm-prose>
            // The first of these two syncs mounts over the root after opening it, and the
            // second has to notice the mount.
            // </llm-prose>
            engine.sync(SyncMode::Events, &mut store).expect("the root is there");
            engine.sync(SyncMode::Events, &mut store).expect("the root is there");
            assert_eq!(paths(&store), expected("below/hidden"));
        },
    );
}
