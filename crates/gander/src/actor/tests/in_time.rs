// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Verifies that a subscriber sees every change within bound _B_ from "Uncovered paths
//! and checks" in `docs/design.md`, on every simulated kernel.
// </llm-prose>

use super::helpers::{
    Finish, HOUR, LONG_ENOUGH_TO_SETTLE, SECOND, StartedJob, TestRoot, millis,
    remove_root, scale, settle, simulate,
};
use crate::{
    query::{Changes, FileState, Query},
    runtime::now,
    schedule::CHECK_INTERVAL,
    subscription::Progress,
    sync::SyncMode as QuerySync,
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    time::Duration,
};
use tokio::{
    select,
    time::{Instant as PausedInstant, sleep, sleep_until},
};
use watchgoose_core::{
    directory_fds::DirectoryFds, engine::Limits, fsevents::Fsevents, inotify::Inotify,
    path::RelPath, platform::FileSystem, ports::Ports, windows::Windows,
};
use watchgoose_sim::{
    dirs::SimDirs,
    fs::{CaseRule, EIO, InodeReuse, Op, Version},
    fsevents::SimStream,
    inotify::SimInotify,
    kqueue::SimKqueue,
    ports::SimPorts,
    windows::{JournalLimits, SimJournal, SimWindows},
    world::{OpenedFile, System, World},
};

// <llm-prose>
/// Longest listening time before a change is reported.
///
/// This includes the pause, the background check that just misses the change, a job
/// running when the next check is due, the sync catching up with events, the check, and
/// the subscriber's query (twice if `listen` ends before the answer).
// </llm-prose>
fn bound(job_takes: Duration) -> Duration {
    CHECK_INTERVAL + 6 * job_takes
}

const LINKED: [&str; 2] = ["a", "d/b"];

struct Subscriber {
    test: TestRoot,
    progress: Progress,
    has_late_cookies: bool,
    can_fail: bool,
    job_takes: Duration,
    running: Option<(StartedJob, PausedInstant)>,
    // <llm-prose>
    /// Time spent listening. The times below use this because no change is reported
    /// during our own queries.
    // </llm-prose>
    listened: Duration,
    // <llm-prose>
    /// The bound also resets from here because a failed sync has to be retried.
    // </llm-prose>
    last_failure: Duration,
    // <llm-prose>
    /// Gander may never notice the root moved away, so the subscriber keeps reading
    /// these.
    // </llm-prose>
    files_in_moved_root: Option<BTreeMap<RelPath, OpenedFile>>,
    read: BTreeMap<RelPath, Version>,
    stale_since: BTreeMap<RelPath, Duration>,
    last_changes: BTreeMap<RelPath, Duration>,
}

impl Subscriber {
    async fn new(tc: &TestCase) -> Self {
        let system = tc.draw(gs::sampled_from(vec![
            System::Linux,
            System::MacOs,
            System::Illumos,
            System::Windows,
        ]));
        let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
        world.borrow_mut().system = system;
        let is_ahead = tc.draw(gs::booleans());
        let mut setup = Vec::new();
        if is_ahead {
            setup.push(Op::AdvanceClock(HOUR));
        }
        setup.extend([Op::Mkdir("root/d".into()), Op::Mkdir("out/d".into())]);
        for name in LINKED {
            let [file, link] = ["root", "out"].map(|dir| format!("{dir}/{name}"));
            setup.push(Op::Create(file.as_str().into()));
            setup.push(Op::Link(file.as_str().into(), link.as_str().into()));
        }
        if is_ahead {
            setup.push(Op::TurnBackClock(HOUR));
        }
        setup.push(Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
        world.borrow_mut().apply_all(&setup);
        let limits = Limits::default();
        let dirs = SimDirs::new(world.clone());
        let mut has_late_cookies = false;
        let mut test = match system {
            System::Linux => {
                let watches = tc.draw(gs::sampled_from(vec![0, 1, usize::MAX]));
                world.borrow_mut().inotify.watch_limit = watches;
                let sys = SimInotify::new(world.clone());
                TestRoot::on(world, Inotify::new(dirs, sys), limits)
            }
            System::MacOs => {
                has_late_cookies = tc.draw(gs::booleans());
                let fds = tc.draw(gs::sampled_from(vec![0, 1, usize::MAX]));
                let stream = SimStream::new(world.clone());
                let kqueue = (fds > 0).then(|| SimKqueue::new(world.clone()));
                let fds = DirectoryFds::at_most(fds);
                let platform = Fsevents::new(dirs, stream, kqueue, fds);
                TestRoot::on(world, platform, limits)
            }
            System::Illumos => {
                world.borrow_mut().fs.inode_reuse = InodeReuse::WithNewTimestamp;
                let associations = tc.draw(gs::sampled_from(vec![1, 3, usize::MAX]));
                world.borrow_mut().ports.limit = associations;
                let sys = SimPorts::new(world.clone());
                TestRoot::on(world, Ports::new(dirs, sys), limits)
            }
            System::Windows => {
                let volumes = vec![FileSystem::Ntfs, FileSystem::Refs];
                let file_system = tc.draw(gs::sampled_from(volumes));
                let has_journal = tc.draw(gs::booleans());
                let journal =
                    has_journal.then(|| SimJournal::new(JournalLimits::default()));
                world.borrow_mut().windows.file_system = file_system;
                world.borrow_mut().windows.journal = journal;
                let sys = SimWindows::new(world.clone());
                TestRoot::on(world, Windows::new(sys), limits)
            }
        };
        test.finish_first_syncs().await;
        let mut subscriber = Self {
            test,
            progress: Progress::new(Query::default(), Duration::ZERO),
            has_late_cookies,
            can_fail: tc.draw(gs::booleans()),
            job_takes: tc.draw(gs::sampled_from(vec![
                Duration::ZERO,
                Duration::ZERO,
                Duration::from_millis(100),
                SECOND,
            ])),
            running: None,
            listened: Duration::ZERO,
            last_failure: Duration::ZERO,
            files_in_moved_root: None,
            read: BTreeMap::new(),
            stale_since: BTreeMap::new(),
            last_changes: BTreeMap::new(),
        };
        subscriber.listen(5 * SECOND).await;
        subscriber
    }

    fn files(&self) -> BTreeMap<RelPath, OpenedFile> {
        if let Some(files) = &self.files_in_moved_root {
            return files.clone();
        }
        let world = self.test.world.borrow();
        let paths = world.fs.live_paths();
        let paths = paths.iter().filter_map(|(path, _)| path.relative_to_root());
        paths
            .filter_map(|path| {
                let opened = OpenedFile::open(&world.fs, &path)?;
                Some((path, opened))
            })
            .collect()
    }

    fn apply(&mut self, op: Op) {
        let before = self.files();
        self.test.apply(op);
        let after = self.files();
        for path in before.keys().chain(after.keys()) {
            let version = |files: &BTreeMap<RelPath, OpenedFile>| {
                files.get(path).map(|file| file.version)
            };
            if version(&before) != version(&after) {
                self.last_changes.insert(path.clone(), self.listened);
            }
        }
        self.note_stale();
    }

    fn note_stale(&mut self) {
        let files = self.files();
        let paths: BTreeSet<&RelPath> = files.keys().chain(self.read.keys()).collect();
        let mut stale = BTreeMap::new();
        for path in paths {
            if files.get(path).map(|file| file.version) != self.read.get(path).copied() {
                let since = self.stale_since.get(path).or(self.last_changes.get(path));
                // <llm-prose>
                // After a failed call, a report can mark an unchanged file as unreadable.
                // </llm-prose>
                stale.insert(path.clone(), *since.unwrap_or(&self.last_failure));
            }
        }
        self.stale_since = stale;
    }

    async fn run_jobs_during<F: Future>(&mut self, future: F) -> F::Output {
        let start = now();
        let failed_calls = self.test.world.borrow().injected.len();
        let mut future = pin!(future);
        let output = loop {
            let ends = self.running.as_ref().map(|(_, ends)| *ends);
            let is_running = ends.is_some();
            let end = sleep_until(ends.unwrap_or_else(PausedInstant::now));
            select! {
                biased;
                output = &mut future => break output,
                () = end, if is_running => {
                    let (job, _) = self.running.take().expect("a job is running");
                    job.finish(Finish::Normally);
                }
                Some(job) = self.test.started.recv(), if !is_running => {
                    self.running = Some((job, PausedInstant::now() + self.job_takes));
                }
            }
        };
        settle().await;
        self.test.apply(Op::AdvanceClock(now() - start));
        let has_failed = self.test.world.borrow().injected.len() > failed_calls;
        if has_failed || self.test.view().failing().is_some() {
            self.last_failure = self.listened + (now() - start);
        }
        output
    }

    async fn listen_during<F: Future>(&mut self, future: F) -> F::Output {
        let start = now();
        let output = self.run_jobs_during(future).await;
        self.listened += now() - start;
        self.check_ages();
        output
    }

    fn check_ages(&self) {
        for (path, since) in &self.stale_since {
            let late = self.listened.saturating_sub((*since).max(self.last_failure));
            assert!(
                late <= bound(self.job_takes),
                "nobody heard of {path:?} for {late:?}"
            );
        }
    }

    async fn query(&mut self, mode: QuerySync) {
        let root = self.test.root.clone();
        let _ = self.run_jobs_during(root.sync(mode, None)).await;
    }

    fn read_file(&mut self, file: &FileState) {
        self.stale_since.remove(&file.path);
        let opened = self.files().remove(&file.path);
        let as_reported = opened.filter(|opened| file.state.stat() == Some(&opened.stat));
        match as_reported {
            Some(opened) => self.read.insert(file.path.clone(), opened.version),
            None => self.read.remove(&file.path),
        };
    }

    async fn listen(&mut self, time: Duration) {
        let end = now() + time;
        loop {
            let root = self.test.root.clone();
            let mut progress = self.progress.clone();
            let next = progress.next_before(&root, Some(end));
            let report = self.listen_during(next).await;
            self.progress = progress;
            let report = match report {
                Ok(report) => report,
                Err(_) if now() < end => {
                    self.listen_during(sleep(SECOND)).await;
                    continue;
                }
                Err(_) => return,
            };
            let is_over = report.is_none();
            match report.map(|report| report.changes) {
                Some(Changes::Fresh { files }) => {
                    self.stale_since.clear();
                    self.read.clear();
                    files.iter().for_each(|file| self.read_file(file));
                }
                Some(Changes::FreshWithoutFiles) => {
                    panic!("the query asks for the files")
                }
                Some(Changes::Delta { changed, removed }) => {
                    for file in removed {
                        self.stale_since.remove(&file.path);
                        self.read.remove(&file.path);
                    }
                    changed.iter().for_each(|file| self.read_file(file));
                }
                None => {}
            }
            self.note_stale();
            if is_over {
                return;
            }
        }
    }

    async fn step(&mut self, tc: &TestCase) {
        if self.has_late_cookies {
            self.test.world.borrow_mut().fsevents.time_out = tc.draw(gs::booleans());
        }
        match tc.draw(gs::integers::<u8>().max_value(15)) {
            0..=2 => {
                let name = tc.draw(gs::sampled_from(LINKED.to_vec()));
                let dir = tc.draw(gs::sampled_from(vec!["root", "out"]));
                self.apply(Op::Write(format!("{dir}/{name}").as_str().into()));
            }
            3 => {
                let is_new = !self.files().keys().any(|path| path.as_bytes() == b"d/new");
                let path = "root/d/new".into();
                self.apply(if is_new { Op::Create(path) } else { Op::Remove(path) });
            }
            // <llm-prose>
            // The second write leaves identical metadata without an event, so it creates
            // only a doubt.
            // </llm-prose>
            4 | 5 => {
                let name = tc.draw(gs::sampled_from(LINKED.to_vec()));
                let write = Op::Write(format!("out/{name}").as_str().into());
                self.apply(write.clone());
                self.query(QuerySync::Normal).await;
                self.listen(Duration::ZERO).await;
                self.apply(write);
                self.query(QuerySync::Normal).await;
            }
            6 => {
                let name = tc.draw(gs::sampled_from(LINKED.to_vec()));
                let [file, link] = ["root", "out"].map(|dir| format!("{dir}/{name}"));
                let is_there =
                    self.files().keys().any(|path| path.as_bytes() == name.as_bytes());
                if is_there {
                    self.apply(Op::Remove(link.as_str().into()));
                    self.apply(Op::Remove(file.as_str().into()));
                } else {
                    self.apply(Op::Create(file.as_str().into()));
                    self.apply(Op::Link(file.as_str().into(), link.as_str().into()));
                }
            }
            7 | 8 => {
                let modes = vec![
                    QuerySync::Normal,
                    QuerySync::Normal,
                    QuerySync::Events,
                    QuerySync::Crawl,
                ];
                let mode = tc.draw(gs::sampled_from(modes));
                self.query(mode).await;
            }
            9 | 10 if self.can_fail => {
                let call = tc.draw(gs::integers::<u64>().min_value(1).max_value(30));
                self.test.world.borrow_mut().fail_call(call, EIO);
            }
            11 if self.can_fail => {
                self.files_in_moved_root = Some(self.files());
                self.apply(remove_root());
                self.listen(tc.draw(millis(4_000))).await;
                self.test.apply(Op::Rename("moved".into(), "root".into()));
                self.files_in_moved_root = None;
                self.last_failure = self.listened;
            }
            _ => self.listen(tc.draw(millis(4_000))).await,
        }
    }
}

// <llm-prose>
// Ongoing queries and late cookies after the last change must not delay the check.
// </llm-prose>
#[hegel::test(test_cases = 400 * scale())]
fn a_subscriber_hears_about_each_change_in_time(tc: TestCase) {
    simulate(async {
        let mut subscriber = Subscriber::new(&tc).await;
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(30)) {
            subscriber.step(&tc).await;
        }
        let queries = vec![None, Some(QuerySync::Normal), Some(QuerySync::Crawl)];
        let query = tc.draw(gs::sampled_from(queries));
        subscriber.test.world.borrow_mut().clear_faults();
        for _ in 0..(CHECK_INTERVAL + 15 * SECOND).as_secs() {
            if let Some(mode) = query {
                subscriber.query(mode).await;
            }
            subscriber.listen(SECOND).await;
        }
        assert_eq!(subscriber.stale_since, BTreeMap::new());
    });
}
