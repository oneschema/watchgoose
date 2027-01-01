// SPDX-License-Identifier: MPL-2.0

use super::{FileCalls, NativeQueue, imp::CHECK_INTERVAL};
use crate::backend::EventSource;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::retry_on_intr,
    process::geteuid,
};
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::{FileExt, PermissionsExt, symlink},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use watchgoose_core::file_watch::{
    Answer, FileChange, FileClock, FileKey, FilePath, FileWatchId, FileWatches, Notice,
    Observation, StartedLook, TargetState, Turn,
};

struct Watched {
    watches: FileWatches<NativeQueue, ()>,
    source: EventSource,
    key: FileKey,
    clock: FileClock,
    first_check: Option<Instant>,
}

impl Watched {
    fn new(path: &Path, expected: Notice) -> Self {
        let queue = NativeQueue::new().expect("the queue is created");
        let source = queue.event_source().expect("the system has events");
        let mut watches = FileWatches::new(queue);
        let path = FilePath::new(path.as_os_str().as_encoded_bytes());
        let key = watches.watch(path, FileWatchId(1));
        watches.query(key, None, ());
        let first = Self::look(&mut watches).expect("the query is answered");
        assert_eq!(first.notice, expected);
        Self { watches, source, key, clock: first.clock, first_check: None }
    }

    fn look(watches: &mut FileWatches<NativeQueue, ()>) -> Option<Observation> {
        let look = watches.turn(Instant::now(), usize::MAX, |()| true).looks.pop()?;
        Self::run(watches, look)
    }

    fn run(
        watches: &mut FileWatches<NativeQueue, ()>,
        look: StartedLook,
    ) -> Option<Observation> {
        let watch =
            |wanted| watches.register(look.key, wanted, Instant::now()).is_watched;
        let found = look.plan.look(&mut FileCalls, watch);
        let answers = watches.finish_look(look.key, found, Instant::now());
        answers.into_iter().next().map(|Answer { observation, .. }| observation)
    }

    fn next(&mut self) -> Observation {
        let start = Instant::now();
        self.watches.wait(self.key, self.clock, Duration::ZERO, (), start);
        let first_check = *self.first_check.get_or_insert(start + CHECK_INTERVAL);
        loop {
            let now = Instant::now();
            assert!(now < first_check, "no event led to a result");
            let Turn { looks, wakeup, listens } =
                self.watches.turn(now, usize::MAX, |()| true);
            let Some(look) = looks.into_iter().next() else {
                self.wait_until(wakeup.expect("there is always a check"), listens);
                continue;
            };
            if let Some(observation) = Self::run(&mut self.watches, look) {
                assert_eq!(observation.change, FileChange::Changed);
                self.clock = observation.clock;
                return observation;
            }
        }
    }

    fn wait_until(&mut self, wakeup: Instant, listens: bool) {
        let left = wakeup.saturating_duration_since(Instant::now());
        let left = left + Duration::from_nanos(1);
        let left = Timespec::try_from(left).expect("the time is short");
        let mut fds = [PollFd::new(&self.source.fd, PollFlags::IN)];
        let fds = if listens { &mut fds[..] } else { &mut [] };
        retry_on_intr(|| poll(fds, Some(&left))).expect("poll works");
    }

    // <llm-prose>
    /// A single save can produce several observations before `size` is reached.
    // </llm-prose>
    fn expect_size(&mut self, size: usize) {
        let size = Some(size as u64);
        while self.next().state.stat().map(|stat| stat.size) != size {}
    }

    fn is_changed(&mut self) -> bool {
        self.watches.query(self.key, Some(self.clock), ());
        let now = Self::look(&mut self.watches).expect("the query is answered");
        self.clock = now.clock;
        now.change == FileChange::Changed
    }
}

fn directory() -> TempDir {
    tempfile::tempdir().expect("test directory created")
}

fn write(path: &Path, contents: &str) {
    fs::write(path, contents).expect("file written");
}

fn save_by_rename(path: &Path, contents: &str) {
    let new = path.with_extension("new");
    write(&new, contents);
    fs::rename(new, path).expect("file renamed");
}

fn save_by_removal(path: &Path, contents: &str) {
    fs::remove_file(path).expect("file removed");
    write(path, contents);
}

#[test]
fn every_way_to_save_a_file_is_reported() {
    let dir = directory();
    let path = dir.path().join("settings");
    write(&path, "");
    let mut watched = Watched::new(&path, Notice::EventDriven);
    let mut contents = String::new();
    for _ in 0..3 {
        for save in [save_by_rename, save_by_removal, write] {
            contents.push('x');
            save(&path, &contents);
            watched.expect_size(contents.len());
        }
    }
}

#[test]
fn a_write_is_reported_before_the_file_is_closed() {
    let dir = directory();
    let path = dir.path().join("log");
    let file = File::create(&path).expect("file created");
    let mut watched = Watched::new(&path, Notice::EventDriven);
    for size in 1..5 {
        file.write_all_at(b"x", size - 1).expect("file written");
        watched.expect_size(size as usize);
    }
}

#[test]
fn a_symlinked_file_is_followed() {
    let dir = directory();
    let [home, dotfiles] = ["home", "dotfiles"].map(|name| dir.path().join(name));
    for dir in [&home, &dotfiles] {
        fs::create_dir(dir).expect("directory created");
    }
    let link = home.join("settings");
    let file = dotfiles.join("settings");
    write(&file, "");
    symlink("../dotfiles/settings", &link).expect("symlink created");
    let mut watched = Watched::new(&link, Notice::EventDriven);

    write(&file, "1");
    watched.expect_size(1);
    save_by_rename(&file, "12");
    watched.expect_size(2);
    fs::set_permissions(&file, Permissions::from_mode(0o600)).expect("mode changed");
    while watched.next().state.stat().map(|stat| stat.permissions.bits()) != Some(0o600) {
    }

    write(&dotfiles.join("other"), "123");
    let new_link = home.join("new");
    symlink("../dotfiles/other", &new_link).expect("symlink created");
    fs::rename(new_link, &link).expect("symlink renamed");
    watched.expect_size(3);
    write(&dotfiles.join("other"), "1234");
    watched.expect_size(4);
}

#[test]
fn a_file_can_appear_in_missing_directories() {
    let dir = directory();
    let parent = dir.path().join("a/b");
    let path = parent.join("settings");
    for is_at_once in [false, true] {
        let mut watched = Watched::new(&path, Notice::EventDriven);
        fs::create_dir(dir.path().join("a")).expect("directory created");
        if !is_at_once {
            assert!(!watched.is_changed());
        }
        fs::create_dir(&parent).expect("directory created");
        if !is_at_once {
            assert!(!watched.is_changed());
        }
        write(&path, "x");
        watched.expect_size(1);
        fs::remove_dir_all(dir.path().join("a")).expect("directory removed");
        while watched.next().state != TargetState::Missing {}
    }
}

#[test]
fn other_files_are_not_reported() {
    let dir = directory();
    let [path, other] = ["settings", "other"].map(|name| dir.path().join(name));
    for exists in [false, true] {
        if exists {
            write(&path, "x");
        }
        let mut watched = Watched::new(&path, Notice::EventDriven);
        for save in [write, save_by_rename, save_by_removal] {
            save(&other, "x");
            assert!(!watched.is_changed(), "{exists}");
        }
    }
}

#[test]
fn what_cant_be_watched_is_still_looked_at() {
    let dir = directory();
    let fifo = dir.path().join("fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo runs");
    assert!(made.success());
    for path in [&fifo, Path::new("/dev/null")] {
        Watched::new(path, Notice::AtNextCheck);
    }
}

#[test]
fn a_file_in_a_locked_directory_is_still_looked_at() {
    if geteuid().is_root() {
        println!("skipped: the superuser can open every directory");
        return;
    }
    let dir = directory();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).expect("directory created");
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).expect("mode changed");
    let mut watched = Watched::new(&locked.join("file"), Notice::AtNextCheck);
    fs::set_permissions(&locked, Permissions::from_mode(0o700)).expect("mode changed");
    assert!(watched.is_changed());
}
