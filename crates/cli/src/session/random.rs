// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Randomized tests for the daemon, where clients rely only on what the documentation
//! promises.
// </llm-prose>

mod answers;
mod builds;
mod checks;
mod client;
mod commands;
mod disk;
mod interest;
mod interruptions;
mod listing;
mod messages;
mod races;
mod roots;
mod steps;
mod triggers;

use crate::{
    registry::testing::{TestRoot, block, git, write_unnoticed},
    root::{Root, SyncError},
    value::Value,
};
use builds::Build;
use client::Client;
use commands::May;
use disk::{Change, Difference, Disk, Moment, PlannedChange};
use hegel::{HealthCheck, Hegel, Settings, TestCase, generators as gs};
use listing::Listing;
use roots::{Announcing, SpareRoots};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    env, fs, mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use steps::{Command, StateLabel, Step, Trouble, first_steps, steps, troubles};

const PATIENCE: Duration = Duration::from_secs(30);
const CLIENTS: usize = 3;
const MAX_SAVED: usize = 12;

#[derive(Clone, Debug)]
struct Saved {
    listing: Listing,
    right_at: Option<i64>,
}

struct World {
    clients: Vec<Client>,
    root: Arc<Root>,
    disk: Disk,
    committed: Option<Disk>,
    announcing: Announcing,
    trouble: Trouble,
    now: Moment,
    states: BTreeMap<StateLabel, usize>,
    recent_states: BTreeSet<StateLabel>,
    cursors: BTreeMap<&'static str, Listing>,
    saved: Vec<Saved>,
    builds: BTreeMap<&'static str, Build>,
    old_builds: Vec<(usize, Build)>,
    dirs_of_builds: PathBuf,
    may_be_made: bool,
    is_lock_known: bool,
    may_repeat: bool,
    is_watch_over: bool,
    lost_at: Option<Moment>,
    // <llm-prose>
    // `test_root` must stay last so it outlives the sessions that use it.
    // </llm-prose>
    test_root: TestRoot,
}

impl World {
    fn new(
        test_root: TestRoot,
        announcing: Announcing,
        trouble: Trouble,
        is_repository: bool,
    ) -> Self {
        let root = test_root.root.clone();
        let above = root.path().parent().expect("the root is in a directory");
        let outside = above.join("outside");
        let dirs_of_builds = above.join("builds");
        for dir in [&outside, &dirs_of_builds] {
            fs::create_dir(dir).expect("directory created");
        }
        let committed = is_repository.then(|| {
            commit_files(&root, &above.join("repository"));
            Disk::new(root.path(), &outside)
        });
        Self {
            clients: (0..CLIENTS).map(|_| Client::new(&test_root)).collect(),
            disk: Disk::new(root.path(), &outside),
            committed,
            root,
            announcing,
            trouble,
            now: Moment(0),
            states: BTreeMap::new(),
            recent_states: BTreeSet::new(),
            cursors: BTreeMap::new(),
            saved: Vec::new(),
            builds: BTreeMap::new(),
            old_builds: Vec::new(),
            dirs_of_builds,
            may_be_made: false,
            is_lock_known: false,
            may_repeat: false,
            is_watch_over: false,
            lost_at: None,
            test_root,
        }
    }

    fn run(&mut self, step: Step) {
        self.now.0 += 1;
        self.look();
        match step {
            Step::Change(change) => self.change(change),
            Step::Announce => self.announce(),
            Step::Deliver(client) => {
                self.deliver(client.of(CLIENTS).expect("there are clients"));
            }
            Step::Ask(client, command) => self.ask(client, command, May::Succeed),
            Step::PassState {
                client,
                state,
                changes,
                is_prompt,
                flusher,
                is_forgotten,
            } => {
                self.ask(client, Command::EnterState(state), May::Succeed);
                if is_prompt {
                    self.deliver_to_all();
                }
                for change in changes {
                    self.now.0 += 1;
                    self.change(change);
                }
                self.now.0 += 1;
                if let Some(flusher) = flusher {
                    self.ask(flusher, Command::Flush { only: None }, May::Succeed);
                    self.now.0 += 1;
                }
                self.ask(client, Command::LeaveState(state), May::Succeed);
                if is_forgotten {
                    self.forget_deleted();
                }
            }
            Step::Interrupt(client, command, interruptions) => {
                self.interrupt(client, command, interruptions);
            }
            Step::FailHalfway(renamed, to) => self.fail_before_delivery(renamed, to),
            Step::FailBatch(client, batch) => self.fail_batch(client, batch),
            Step::FailSync(client, command) => {
                self.root.hooks().next_failure = Some(SyncError::TimedOut(PATIENCE));
                self.ask(client, command, May::Fail);
                self.root.hooks().next_failure = None;
            }
            Step::Overlap { first, second, changes } => {
                self.overlap(first, second, changes);
            }
            Step::HandOver { state, from, to, changes } => {
                self.ask(from, Command::EnterState(state), May::Succeed);
                self.now.0 += 1;
                let leave = (from, Command::LeaveState(state));
                self.overlap(leave, (to, Command::EnterState(state)), changes);
            }
            Step::LeaveEarly(client, command, change) => {
                self.leave_early(client, command, change);
            }
            Step::Reconnect(client) => {
                self.reconnect(client.of(CLIENTS).expect("there are clients"));
            }
            Step::Trigger(step) => self.trigger(step),
            Step::ForgetDeleted => self.forget_deleted(),
            Step::Recrawl => {
                self.may_repeat = true;
                self.command("debug-recrawl", &[]);
            }
            Step::LoseEvents => {
                self.may_repeat = true;
                write_unnoticed(&self.root);
                self.disk.note_unnoticed_write();
                self.look();
                self.lost_at = Some(self.now);
            }
            Step::WatchAgain(changes) => self.watch_again(changes),
            Step::Check => self.check(),
        }
    }

    fn forget_deleted(&mut self) {
        self.command("debug-ageout", &[Value::Int(0)]);
    }

    // --- Files ---

    fn change(&mut self, change: Change) {
        self.plan(change).make();
        self.look();
    }

    fn plan(&mut self, change: Change) -> PlannedChange {
        self.may_repeat |= match &change {
            Change::MoveAwayAndBack(..) | Change::CloseDir(_) | Change::OpenDir(_) => {
                true
            }
            Change::Write(..)
            | Change::MakeDir(_)
            | Change::Remove(_)
            | Change::Rename(..)
            | Change::Symlink(_)
            | Change::Flash(_)
            | Change::MoveOut(_)
            | Change::MoveIn(_)
            | Change::Link(..)
            | Change::LinkOutside(_)
            | Change::WriteOutside(_)
            | Change::LockVcs
            | Change::UnlockVcs => false,
        };
        self.disk.plan(change)
    }

    fn look(&mut self) {
        let difference = self.disk.look(self.now);
        self.note(&difference);
    }

    fn note(&mut self, difference: &Difference) {
        let mut states = mem::take(&mut self.recent_states);
        self.recent_states = self.states.keys().copied().collect();
        states.extend(&self.recent_states);
        self.is_lock_known &= self.disk.is_locked();
        if !difference.paths.is_empty() || !difference.tried.is_empty() {
            let subscriptions = self
                .clients
                .iter_mut()
                .flat_map(|client| client.subscriptions.values_mut());
            for followed in subscriptions {
                followed.note_changed(difference, &states, &self.disk, self.now);
            }
            let saved = self.saved.iter_mut().map(|saved| &mut saved.listing);
            for listing in self.cursors.values_mut().chain(saved) {
                listing.note_changed(difference, &self.disk, self.now);
            }
        }
    }
}

// <llm-prose>
/// The repository lives outside the root because the test reads every file in the root.
// </llm-prose>
fn commit_files(root: &Root, repository: &Path) {
    let dir = root.path();
    let repository = repository.to_str().expect("the path is UTF-8");
    git(dir, &["init", "-q", "-b", "main", "--separate-git-dir", repository]);
    fs::create_dir(dir.join("d")).expect("directory created");
    for name in ["a", "d/a", "d/b.c"] {
        fs::write(dir.join(name), "committed").expect("file written");
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "one"]);
    block(root.sync_fully(None)).expect("the root can be read");
}

fn scale() -> u64 {
    match env::var("WATCHY_TEST_SCALE") {
        Ok(scale) => scale.parse().expect("WATCHY_TEST_SCALE is a number"),
        Err(_) => 1,
    }
}

fn run(announcing: Announcing, cases: u64) {
    let spares = RefCell::new(SpareRoots::new(announcing));
    let test = |tc: TestCase| {
        let is_old = tc.draw(gs::weighted_booleans(0.3));
        // <llm-prose>
        // Drawing the minimum length makes long cases common while still allowing
        // shrinking to zero.
        // </llm-prose>
        let least = tc.draw(gs::integers::<usize>().max_value(40));
        let mut steps = tc.draw(gs::vecs(steps()).min_size(least).max_size(60));
        let first = tc.draw(gs::vecs(first_steps()).max_size(4));
        steps.splice(0..0, first);
        let trouble = tc.draw(troubles());
        if trouble != Trouble::Triggers {
            steps.retain(|step| !step.is_trigger());
        }
        let is_repository = tc.draw(gs::weighted_booleans(0.9));
        let test_root = spares.borrow_mut().take(is_old);
        let mut world = World::new(test_root, announcing, trouble, is_repository);
        for step in steps {
            world.run(step);
        }
        world.let_go_and_check();
    };
    let settings = Settings::new()
        .test_cases(cases * scale())
        .suppress_health_check(HealthCheck::all());
    Hegel::new(test).settings(settings).run();
}

#[test]
fn clients_know_what_is_on_the_disk() {
    run(Announcing::WhenTold, 300);
}

#[test]
fn clients_hear_what_is_on_the_disk() {
    run(Announcing::ByItself, 100);
}
