// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! If the simulated kernel generates an event that the real kernel doesn't, gander could
//! come to rely on it while simulated tests still pass. The real kernel may generate
//! extra events.
// </llm-prose>

use crate::helpers::test_dir;
use hegel::{TestCase, generators as gs};
#[cfg(not(target_os = "illumos"))]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::{fs::OFlags, process::geteuid};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    iter,
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};
use tempfile::TempDir;
use watchgoose_core::{
    path::Name,
    stat::{Ino, Permissions},
};
use watchgoose_sim::{
    fs::{CaseRule, Descriptor, Effect, Op},
    path::SimPath,
    world::{SharedWorld, World},
};

const NANOSECOND: Duration = Duration::from_nanos(1);

const PATHS: &[&str] = &[
    "root/a",
    "root/b",
    "root/a/a",
    "root/a/b",
    "root/b/a",
    "root/b/b",
    "root/a/a/a",
    "root/a/a/b",
    "out/a",
    "out/b",
    "out/a/a",
    "root/A",
    "root/a/B",
];

#[hegel::composite]
fn paths(tc: &TestCase) -> SimPath {
    let path: &str = tc.draw(gs::sampled_from(PATHS));
    path.into()
}

#[hegel::composite]
fn ops(tc: &TestCase) -> Op {
    let path = || tc.draw(paths());
    let descriptor = || Descriptor(tc.draw(gs::integers::<usize>().max_value(3)));
    match tc.draw(gs::integers::<u8>().max_value(33)) {
        0..=3 => Op::Create(path()),
        4..=8 => Op::Mkdir(path()),
        9 => Op::Symlink(path()),
        10 | 11 => Op::Link(path(), path()),
        12..=14 => Op::Remove(path()),
        21 | 22 if !cfg!(target_os = "illumos") => Op::Exchange(path(), path()),
        15..=22 => Op::Rename(path(), path()),
        23..=25 => Op::Write(path()),
        28 | 29 => Op::Open(path()),
        30 | 31 => Op::WriteOpen(descriptor()),
        32 | 33 => Op::Close(descriptor()),
        _ => {
            let mode = tc.draw(gs::sampled_from(&[0o755, 0o000, 0o500]));
            Op::Chmod(path(), Permissions::new(mode))
        }
    }
}

#[derive(Clone, Debug)]
struct Plan {
    setup: Vec<Op>,
    changes: Vec<Op>,
}

#[hegel::composite]
fn plans(tc: &TestCase, case: CaseRule) -> Plan {
    let mut fs = World::new(case, NANOSECOND).borrow().fs.clone();
    // <llm-prose>
    // We keep an `Open` or `Close` even when it has no effect, because it determines
    // whether a later `WriteOpen` succeeds.
    // </llm-prose>
    let mut draw = |max| -> Vec<Op> {
        let count = tc.draw(gs::integers::<u8>().max_value(max));
        let mut working = || {
            let mut attempts = (0..10).map(|_| tc.draw(ops()));
            attempts.find(|op| {
                let is_silent = op.is_silent();
                fs.apply(op).is_ok_and(|effects| is_silent || !effects.is_empty())
            })
        };
        (0..count).filter_map(|_| working()).collect()
    };
    Plan { setup: draw(12), changes: draw(12) }
}

// <llm-prose>
// An inotify watch follows a directory when it moves, and the simulated kernel has to do
// the same.
// </llm-prose>
#[test]
fn plans_have_enough_moved_directories() {
    static MOVED: AtomicUsize = AtomicUsize::new(0);

    #[hegel::standalone_function(test_cases = 1_000)]
    fn count(tc: TestCase) {
        let plan = tc.draw(plans(CaseRule::Sensitive));
        let mut fs = World::new(CaseRule::Sensitive, NANOSECOND).borrow().fs.clone();
        for op in &plan.setup {
            fs.apply(op).expect("the plan has only changes that work");
        }
        for op in &plan.changes {
            let effects = fs.apply(op).expect("the plan has only changes that work");
            let moved = effects.iter().filter(|effect| match effect {
                Effect::Renamed { to, .. } => fs.entries(to.ino).is_ok(),
                Effect::Exchanged { a, b } => {
                    fs.entries(a.ino).is_ok() || fs.entries(b.ino).is_ok()
                }
                Effect::Created(_)
                | Effect::Linked(_)
                | Effect::Removed { .. }
                | Effect::Written(_)
                | Effect::WrittenWhileOpen(_)
                | Effect::WrittenWithoutName(_)
                | Effect::ClosedAfterWrite(_)
                | Effect::ClosedAfterDelete(_)
                | Effect::AttributesChanged(_)
                | Effect::MountChanged(_)
                | Effect::UnmountAttempted
                | Effect::RolledBack => false,
            });
            MOVED.fetch_add(moved.count(), Ordering::Relaxed);
        }
    }

    count();
    let moved = MOVED.load(Ordering::Relaxed);
    assert!(moved > 100, "{moved} moved directories are enough");
}

#[cfg(not(target_os = "illumos"))]
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    Ok(renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE)?)
}

#[cfg(target_os = "illumos")]
fn exchange(_a: &Path, _b: &Path) -> io::Result<()> {
    unreachable!("illumos can't exchange names, so its tests leave this out")
}

struct RealTree {
    dir: TempDir,
    open: Vec<Option<File>>,
}

impl RealTree {
    fn new() -> Self {
        let dir = test_dir();
        for name in ["root", "out"] {
            fs::create_dir(dir.path().join(name)).expect("directory created");
        }
        Self { dir, open: Vec::new() }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("test directory is there")
    }

    fn apply(&mut self, op: &Op) -> io::Result<()> {
        let base = self.path();
        let at = |path: &SimPath| base.join(path.as_rel_path().as_path());
        let open_for_writing = |path: &SimPath| {
            let no_follow = i32::try_from(OFlags::NOFOLLOW.bits());
            OpenOptions::new()
                .write(true)
                .custom_flags(no_follow.expect("the flag fits in an i32"))
                .open(at(path))
        };
        match op {
            Op::Create(path) => {
                OpenOptions::new().write(true).create_new(true).open(at(path)).map(drop)
            }
            Op::Mkdir(path) => fs::create_dir(at(path)),
            Op::Symlink(path) => symlink("target", at(path)),
            Op::Link(from, to) => fs::hard_link(at(from), at(to)),
            Op::Remove(path) => {
                if fs::symlink_metadata(at(path))?.is_dir() {
                    fs::remove_dir(at(path))
                } else {
                    fs::remove_file(at(path))
                }
            }
            Op::Rename(from, to) => fs::rename(at(from), at(to)),
            Op::Exchange(a, b) => exchange(&at(a), &at(b)),
            Op::Write(path) => open_for_writing(path)?.write_all(b"x"),
            Op::Open(path) => {
                let file = open_for_writing(path)?;
                self.open.push(Some(file));
                Ok(())
            }
            Op::WriteOpen(Descriptor(number)) => match self.open.get_mut(*number) {
                Some(Some(file)) => file.write_all(b"x"),
                Some(None) | None => Err(io::ErrorKind::InvalidInput.into()),
            },
            Op::Close(Descriptor(number)) => {
                let file = self.open.get_mut(*number).and_then(Option::take);
                file.map(drop).ok_or_else(|| io::ErrorKind::InvalidInput.into())
            }
            Op::Chmod(path, permissions) => {
                if fs::symlink_metadata(at(path))?.is_symlink() {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                fs::set_permissions(
                    at(path),
                    fs::Permissions::from_mode(permissions.bits()),
                )
            }
            Op::AdvanceClock(_)
            | Op::TurnBackClock(_)
            | Op::SetClockAhead(_)
            | Op::FailInPorts(..) => Ok(()),
            Op::SetMtimeAhead(path, ahead) => {
                let mtime = SystemTime::now() + *ahead;
                File::open(at(path))?.set_modified(mtime)
            }
            Op::WriteKeepingTimes(_)
            | Op::Mount(_)
            | Op::Unmount(_)
            | Op::FailToUnmount
            | Op::TakeSnapshot
            | Op::RollBack => {
                panic!("these tests only change files")
            }
        }
    }
}

// <llm-prose>
// Tests can strip permissions from entries they create, which would make `TempDir`
// silently leave them behind. We also restore permissions on files because on illumos,
// `remove_dir_all` tries to open each entry as a directory first and fails without read
// permission.
// </llm-prose>
impl Drop for RealTree {
    fn drop(&mut self) {
        let mut pending = vec![self.dir.path().to_owned()];
        while let Some(path) = pending.pop() {
            let Ok(metadata) = fs::symlink_metadata(&path) else { continue };
            if metadata.is_symlink() {
                continue;
            }
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
            if metadata.is_dir() {
                let entries = fs::read_dir(&path).into_iter().flatten().flatten();
                pending.extend(entries.map(|entry| entry.path()));
            }
        }
    }
}

// <llm-prose>
// The simulated file system doesn't check write permission, so the real file system can
// refuse an operation that the simulated one accepts.
// </llm-prose>
fn apply_both(tc: &TestCase, world: &SharedWorld, real: &mut RealTree, op: &Op) {
    let simulated = world.borrow().fs.clone().apply(op);
    let outcome = real.apply(op);
    if let Err(error) = &outcome
        && error.kind() == io::ErrorKind::PermissionDenied
        && simulated.is_ok()
    {
        tc.reject();
    }
    world.borrow_mut().apply(op);
    assert_eq!(
        simulated.is_ok(),
        outcome.is_ok(),
        "{op:?}: simulated {simulated:?}, real {outcome:?}",
    );
}

fn reachable(world: &SharedWorld) -> BTreeMap<SimPath, Ino> {
    let world = world.borrow();
    let is_listed = |path: &SimPath| {
        let ancestors = iter::successors(path.split_last(), |(dir, _)| dir.split_last());
        ancestors.map(|(dir, _)| dir).all(|dir| {
            let dir = world.fs.resolve(&dir);
            dir.is_ok_and(|dir| world.fs.is_readable(dir) && world.fs.is_searchable(dir))
        })
    };
    let paths = world.fs.live_paths().into_iter();
    paths.filter(|(path, _)| is_listed(path)).collect()
}

fn real_paths(base: &Path) -> BTreeSet<SimPath> {
    let mut found = BTreeSet::new();
    let mut pending = vec![SimPath::from("root"), SimPath::from("out")];
    while let Some(path) = pending.pop() {
        let real = base.join(path.as_rel_path().as_path());
        let Ok(metadata) = fs::symlink_metadata(&real) else { continue };
        if metadata.is_dir() && metadata.permissions().mode() & 0o500 == 0o500 {
            for entry in fs::read_dir(&real).expect("directory is readable") {
                let name = entry.expect("directory is readable").file_name();
                let name = Name::new(name.as_bytes()).expect("the name is valid");
                pending.push(path.join(&name));
            }
        }
        found.insert(path);
    }
    found
}

fn check_same_tree(world: &SharedWorld, real: &Path) {
    let simulated: BTreeSet<SimPath> = reachable(world).into_keys().collect();
    assert_eq!(simulated, real_paths(real), "the simulated and real trees match");
}

fn require_ordinary_user() {
    assert!(
        !geteuid().is_root(),
        "these tests need permission checks; run them as an ordinary user"
    );
}

#[cfg(target_os = "illumos")]
mod illumos {
    use super::*;
    use std::mem;
    use watchgoose_core::{
        dirs::DirSys,
        ports::{AssociationId, FoundBy, PortEvent, PortSys, Target},
    };
    use watchgoose_sys::illumos::{IllumosDirs, IllumosPort};

    #[hegel::test(test_cases = 400, suppress_health_check = hegel::HealthCheck::all())]
    fn simulated_port_events_are_real(tc: TestCase) {
        require_ordinary_user();
        let plan = tc.draw(plans(CaseRule::Sensitive));
        let mut real = RealTree::new();
        let base = real.path();
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        for op in &plan.setup {
            apply_both(&tc, &world, &mut real, op);
        }
        check_same_tree(&world, &base);

        let mut port = IllumosPort::new(base.clone()).expect("a port is available");
        let mut dirs = IllumosDirs::new(base.clone());
        let top = dirs.open_root().expect("the base is there");
        let mut next_id = 0;
        let mut described = BTreeMap::new();
        for op in &plan.changes {
            for (path, ino) in reachable(&world) {
                next_id += 1;
                let id = AssociationId(next_id);
                let relative = path.as_rel_path();
                let opened = dirs.open_dir(&top, relative);
                let (dir, name) = match (opened, relative.split_last()) {
                    (Ok(dir), _) => (dir, None),
                    (Err(_), Some((parent, name))) => {
                        let parent = dirs.open_parent(&top, &parent);
                        (parent.expect("the trees match"), Some(name))
                    }
                    (Err(error), None) => panic!("the base can be opened: {error}"),
                };
                let found = match &name {
                    Some(name) => dirs.stat_in(&dir, name),
                    None => dirs.stat_dir(&dir),
                };
                let found = found.expect("the trees match");
                let target = Target { dir: &dir, name: name.as_ref(), path: relative };
                let found_by = port.associate(id, target, &found.stat);
                assert_eq!(found_by, Ok(FoundBy::Directory), "{path:?} can be watched");
                let mut world = world.borrow_mut();
                let world = &mut *world;
                let stat = world.fs.stat_inode(ino);
                let entry = world.fs.dirent(&path).expect("the entry is live");
                world.ports.associate(&world.fs, id, relative, entry, &stat);
                described.insert(id, path);
            }
            apply_both(&tc, &world, &mut real, op);
            let sorted = |mut events: Vec<PortEvent>| {
                events.sort_by_key(|event| event.id);
                events
            };
            let simulated = sorted(world.borrow_mut().ports.take_events());
            let mut events = Vec::new();
            while port.read_events(&mut events).expect("events are readable") > 0 {}
            let events = sorted(events);
            for event in &simulated {
                assert!(
                    events.contains(event),
                    "{op:?} on {:?}: simulated {event:?}, real {events:?}",
                    described[&event.id],
                );
            }
            for id in mem::take(&mut described).into_keys() {
                let was_there = port.dissociate(id);
                let simulated = world.borrow_mut().ports.dissociate(id);
                // <llm-prose>
                // Gander uses `dissociate`'s return value to tell whether a path was
                // still watched. The simulated kernel may say yes when the real port says
                // no, because an extra event from the real kernel ends the association.
                // </llm-prose>
                assert!(simulated || !was_there, "{op:?}: {id:?} is gone");
            }
        }
        check_same_tree(&world, &base);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustix::{
        fd::OwnedFd,
        fs::{Mode, openat},
    };
    use watchgoose_core::inotify::{InotifyEvent, InotifySys, Wd};
    use watchgoose_sys::linux::LinuxInotify;

    #[hegel::test(test_cases = 400, suppress_health_check = hegel::HealthCheck::all())]
    fn simulated_inotify_events_are_real(tc: TestCase) {
        require_ordinary_user();

        let plan = tc.draw(plans(CaseRule::Sensitive));
        let mut real = RealTree::new();
        let base = real.path();
        let world = World::new(CaseRule::Sensitive, NANOSECOND);
        for op in &plan.setup {
            apply_both(&tc, &world, &mut real, op);
        }
        check_same_tree(&world, &base);

        let mut inotify = LinuxInotify::new(base.clone()).expect("inotify is available");
        let mut simulated_watches = BTreeMap::new();
        let mut real_watches = BTreeMap::new();
        for (path, ino) in reachable(&world) {
            let readable = {
                let world = world.borrow();
                world.fs.entries(ino).is_ok() && world.fs.is_readable(ino)
            };
            if !readable {
                continue;
            }
            let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
            let dir: OwnedFd = openat(
                CWD,
                base.join(path.as_rel_path().as_path()),
                flags,
                Mode::empty(),
            )
            .expect("directory opened");
            real_watches
                .insert(inotify.add_watch(&dir).expect("watch added"), path.clone());
            let wd = world.borrow_mut().inotify.add_watch(ino).expect("watch added");
            simulated_watches.insert(wd, path);
        }
        for op in &plan.changes {
            apply_both(&tc, &world, &mut real, op);
            let simulated = world.borrow_mut().inotify.take_events();
            let mut events = Vec::new();
            while inotify.read_events(&mut events).expect("events are readable") > 0 {}
            let simulated = told(simulated, &simulated_watches);
            let events = told(events, &real_watches);
            assert!(
                simulated.is_subset(&events),
                "{op:?}: simulated {simulated:?}, real {events:?}",
            );
        }
        check_same_tree(&world, &base);
    }

    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Told {
        Name(SimPath, Name),
        Child(SimPath, Name),
        Itself(SimPath),
        Moved(SimPath),
        Ignored(SimPath),
    }

    fn told(
        events: Vec<InotifyEvent>,
        watched: &BTreeMap<Wd, SimPath>,
    ) -> BTreeSet<Told> {
        let dir = |wd: Wd| watched[&wd].clone();
        events
            .into_iter()
            .map(|event| match event {
                InotifyEvent::NameChanged { wd, name } => Told::Name(dir(wd), name),
                InotifyEvent::ChildChanged { wd, name } => Told::Child(dir(wd), name),
                InotifyEvent::SelfChanged { wd } => Told::Itself(dir(wd)),
                InotifyEvent::SelfMoved { wd } | InotifyEvent::Unmounted { wd } => {
                    Told::Moved(dir(wd))
                }
                InotifyEvent::Ignored { wd } => Told::Ignored(dir(wd)),
                InotifyEvent::Overflow => panic!("the queue is large enough"),
            })
            .collect()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::helpers::open_to_register;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::{os::unix::net::UnixListener, process::Command, time::Instant};
    use watchgoose_core::{
        fsevents::{StreamEvent, StreamSys, Wait},
        kqueue::{KqueueSys, Note, NoteKind, RegistrationId},
        path::RelPath,
    };
    use watchgoose_sys::{kqueue::MacKqueue, macos::MacStream};

    #[hegel::test(test_cases = 150, suppress_health_check = hegel::HealthCheck::all())]
    fn simulated_fsevents_are_real(tc: TestCase) {
        require_ordinary_user();
        let plan = tc.draw(plans(CaseRule::Insensitive));
        let mut real = RealTree::new();
        let base = real.path();
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        for op in &plan.setup {
            apply_both(&tc, &world, &mut real, op);
        }
        check_same_tree(&world, &base);

        let (_, mut stream) = watchgoose_sys::macos::open(&base.join("root"))
            .expect("a stream is available");
        collect(&mut stream);
        world.borrow_mut().fsevents.take_events();
        for op in &plan.changes {
            apply_both(&tc, &world, &mut real, op);
            let mut events = collect(&mut stream);
            for simulated in world.borrow_mut().fsevents.take_events() {
                let waiting_since = Instant::now();
                while !events.iter().any(|real| is_report_of(real, &simulated)) {
                    assert!(
                        waiting_since.elapsed() < LONGEST_DELAY,
                        "{op:?}: simulated {simulated:?}, real {events:?}"
                    );
                    if stream.wait_events(&mut events) == Wait::TimedOut {
                        events.extend(collect(&mut stream));
                    }
                }
            }
        }
        check_same_tree(&world, &base);
    }

    #[hegel::test(test_cases = 400, suppress_health_check = hegel::HealthCheck::all())]
    fn simulated_kqueue_notes_are_real(tc: TestCase) {
        require_ordinary_user();
        let plan = tc.draw(plans(CaseRule::Insensitive));
        let mut real = RealTree::new();
        let base = real.path();
        let world = World::new(CaseRule::Insensitive, NANOSECOND);
        for op in &plan.setup {
            apply_both(&tc, &world, &mut real, op);
        }
        check_same_tree(&world, &base);

        let mut kqueue = MacKqueue::new().expect("a kqueue is available");
        let queue = world.borrow_mut().add_kqueue();
        let mut registered = BTreeMap::new();
        for (path, ino) in reachable(&world) {
            let can_open = {
                let world = world.borrow();
                world.fs.entries(ino).is_ok()
                    && world.fs.is_readable(ino)
                    && world.fs.is_searchable(ino)
            };
            if !can_open {
                continue;
            }
            let id = RegistrationId(registered.len() as u64);
            let dir = open_to_register(&base.join(path.as_rel_path().as_path()));
            let dir = dir.expect("directory opened");
            kqueue.register(id, &dir).expect("directory registered");
            world.borrow_mut().register(queue, id, ino);
            registered.insert(id, (path, dir));
        }
        for op in &plan.changes {
            apply_both(&tc, &world, &mut real, op);
            // <llm-prose>
            // No wait is needed here because the kernel posts kqueue notes before the
            // modifying system call returns.
            // </llm-prose>
            let notes = read_all(&mut kqueue);
            for note in world.borrow_mut().kqueue(queue).take_notes() {
                let Note::Dir { id, .. } = note else {
                    panic!("these tests don't mount anything");
                };
                let (path, _) = &registered[&id];
                assert!(
                    notes.contains(&note),
                    "{op:?} at {path:?}: simulated {note:?}, real {notes:?}"
                );
            }
        }
        check_same_tree(&world, &base);
    }

    fn read_all(kqueue: &mut MacKqueue) -> Vec<Note> {
        let waiting = kqueue.waiting().expect("the notes can be counted");
        let mut notes = Vec::new();
        let mut read = 0;
        while read < waiting {
            read += kqueue.read_notes(&mut notes).expect("notes are readable");
        }
        // <llm-prose>
        // A kqueue receives mount and unmount notes for the whole machine, so other
        // processes could otherwise make a test fail.
        // </llm-prose>
        notes.retain(|note| *note != Note::MountsChanged);
        notes
    }

    // <llm-prose>
    // Gander lists a registered directory again only after a note for it. Different
    // kernel functions handle different kinds of changes, and the simulated file system
    // can't perform all of them.
    // </llm-prose>
    #[test]
    fn every_way_to_change_a_name_posts_a_note() {
        let real = RealTree::new();
        let base = real.path();
        let at = |path: &str| base.join(path);
        for dir in ["root/d", "root/empty", "root/moved", "out/d"] {
            fs::create_dir(at(dir)).expect("directory created");
        }
        for file in ["root/file", "root/over", "root/case", "root/swapped", "out/file"] {
            fs::write(at(file), file).expect("file written");
        }
        let run = |program: &str, args: &[&Path]| {
            let status = Command::new(program).args(args).status();
            assert!(status.expect("command started").success(), "{program} {args:?}");
        };
        let cp = |from: &str, to: &str| {
            run("cp", &[Path::new("-Rc"), &at(from), &at(to)]);
        };
        let rename = |from: &str, to: &str| {
            fs::rename(at(from), at(to)).expect("renamed");
        };
        let changes: [(&str, &dyn Fn()); 17] = [
            ("create", &|| fs::write(at("root/new"), "").expect("file written")),
            ("mkdir", &|| fs::create_dir(at("root/dir")).expect("directory created")),
            ("symlink", &|| symlink("target", at("root/symlink")).expect("created")),
            ("link", &|| {
                fs::hard_link(at("root/file"), at("root/link")).expect("linked")
            }),
            ("unlink", &|| fs::remove_file(at("root/link")).expect("file removed")),
            ("last link", &|| fs::remove_file(at("root/file")).expect("file removed")),
            ("fifo", &|| run("mkfifo", &[&at("root/fifo")])),
            ("socket", &|| {
                drop(UnixListener::bind(at("root/socket")).expect("socket created"));
            }),
            ("rmdir", &|| fs::remove_dir(at("root/empty")).expect("directory removed")),
            ("rename", &|| rename("root/new", "root/renamed")),
            ("another case", &|| rename("root/case", "root/CASE")),
            ("replace", &|| rename("root/renamed", "root/over")),
            ("move out", &|| rename("root/moved", "out/moved")),
            ("move in", &|| rename("out/moved", "root/moved")),
            ("exchange", &|| {
                exchange(&at("root/swapped"), &at("out/file")).expect("exchanged");
            }),
            ("clone a file", &|| cp("out/file", "root/clone")),
            ("clone a directory", &|| cp("out/d", "root/cloned")),
        ];
        let mut kqueue = MacKqueue::new().expect("a kqueue is available");
        let dir = open_to_register(&at("root")).expect("directory opened");
        let id = RegistrationId(1);
        kqueue.register(id, &dir).expect("directory registered");
        for (name, change) in changes {
            change();
            let expected = Note::Dir { id, kind: NoteKind::Changed };
            assert_eq!(read_all(&mut kqueue), [expected], "{name}");
        }
    }

    // <llm-prose>
    // The delay was under a millisecond in our runs, but it can take minutes when
    // `fseventsd` is far behind.
    // </llm-prose>
    const LONGEST_DELAY: Duration = Duration::from_secs(120);

    // <llm-prose>
    // - On a case-insensitive volume, the real event for a deleted or renamed file uses
    //   the spelling the program passed, whereas the simulator defaults to the directory
    //   listing's spelling, so we ignore ASCII case.
    // - FSEvents retains a path's earlier flags, so the real event for a write may still
    //   say the file was created, which makes it a `NameChanged`.
    // </llm-prose>
    fn is_report_of(real: &StreamEvent, simulated: &StreamEvent) -> bool {
        let same =
            |a: &RelPath, b: &RelPath| a.as_bytes().eq_ignore_ascii_case(b.as_bytes());
        match (real, simulated) {
            (StreamEvent::NameChanged(real), StreamEvent::NameChanged(path))
            | (
                StreamEvent::NameChanged(real) | StreamEvent::Changed(real),
                StreamEvent::Changed(path),
            ) => same(real, path),
            (
                StreamEvent::Changed(_)
                | StreamEvent::MountChanged(_)
                | StreamEvent::MustScan(_)
                | StreamEvent::Cookie(_),
                StreamEvent::NameChanged(_),
            )
            | (
                StreamEvent::MountChanged(_)
                | StreamEvent::MustScan(_)
                | StreamEvent::Cookie(_),
                StreamEvent::Changed(_),
            ) => false,
            (
                _,
                StreamEvent::MountChanged(_)
                | StreamEvent::MustScan(_)
                | StreamEvent::Cookie(_),
            ) => {
                panic!("nothing is dropped, and there are no cookies: {simulated:?}")
            }
        }
    }

    // <llm-prose>
    // A batch with only cookies doesn't write to the pipe we poll, so cookies can be
    // waiting even after `poll` times out.
    // </llm-prose>
    fn wait_for_batch(
        stream: &mut MacStream,
        timeout: Duration,
        events: &mut Vec<StreamEvent>,
    ) {
        let source = stream.event_source();
        let mut fds = [PollFd::new(&*source.fd, PollFlags::IN)];
        let timeout = Timespec::try_from(timeout).expect("the timeout is short");
        poll(&mut fds, Some(&timeout)).expect("the stream can be polled");
        stream.arrived_events(events);
    }

    // <llm-prose>
    // Earlier events have normally arrived by the time the cookie's event does, but
    // `fseventsd` can deliver the cookie's event ahead of an earlier one, so callers
    // still have to wait for any missing event.
    // </llm-prose>
    fn collect(stream: &mut MacStream) -> Vec<StreamEvent> {
        let cookie = stream.create_cookie().expect("cookie created");
        let mut events = Vec::new();
        let waiting_since = Instant::now();
        loop {
            let wait = stream.wait_events(&mut events);
            if events.contains(&StreamEvent::Cookie(cookie)) {
                break;
            }
            assert!(waiting_since.elapsed() < LONGEST_DELAY, "the cookie arrives");
            // <llm-prose>
            // After `wait_events` returns `TimedOut`, later calls don't wait.
            // </llm-prose>
            if wait == Wait::TimedOut {
                wait_for_batch(stream, Duration::from_secs(1), &mut events);
            }
        }
        stream.remove_cookie(cookie);
        events
    }
}
