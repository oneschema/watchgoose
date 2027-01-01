// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests commands interrupted by file changes, a sync failing halfway, or another
//! client's request. The answer must still match the disk as of the command's own last
//! sync.
// </llm-prose>

use super::{
    answers::Meanwhile,
    client::Client,
    commands::{May, Meaning, Request},
    disk::{Change, Entry, PlannedChange, SeenTree, Size, TreePath},
    steps::{Command, Handover, Interruption, Pick, Trouble},
    world::{CLIENTS, World},
};
use crate::{
    registry::testing::{block, rename_with_gates},
    root::{Root, TestHook},
    value::{Object, Value},
};
use gander::SyncMode;
use std::{
    collections::{BTreeSet, VecDeque},
    fs, mem,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
};

impl World {
    pub(super) fn interrupt(
        &mut self,
        mut client: Pick,
        command: Command,
        interruptions: Vec<(Handover, Interruption)>,
    ) {
        if let Command::Flush { .. } = &command {
            let subscribers = (0..CLIENTS)
                .filter(|client| !self.clients[*client].subscriptions.is_empty());
            let subscribers: Vec<usize> = subscribers.collect();
            let Some(index) = client.of(subscribers.len()) else { return };
            client = Pick::exactly(subscribers[index]);
        }
        let Some(Request { client, value, meaning }) = self.request(client, command)
        else {
            return;
        };
        // <llm-prose>
        // A trigger's search can take the hook, so our answer may come from before or
        // after the change.
        // </llm-prose>
        let has_builds = !self.builds.is_empty();
        let (sender, pauses) = mpsc::channel();
        let mut planned = VecDeque::new();
        let mut effects = Vec::new();
        for (handover, interruption) in interruptions {
            let Some((action, effect)) = self.plan_interruption(interruption) else {
                continue;
            };
            effects.push(effect);
            let root = self.root.clone();
            let sender = sender.clone();
            let run = move || {
                let before = root.hooks().syncs_of_requests;
                let answer = action.run(&root);
                root.hooks().syncs_of_requests = before;
                let seen = SeenTree::read(root.path());
                let pause = Pause { syncs_before: before, seen, answer };
                sender.send(pause).expect("the test waits for this");
            };
            planned.push_back((handover, Box::new(run) as TestHook));
        }
        drop(sender);
        let progress = Arc::new(Mutex::new(Progress::NotReached));
        self.root.hooks().syncs_of_requests = 0;
        install(&self.root, planned, &progress);
        let messages = self.clients[client].answer(&value);
        let syncs = self.root.hooks().syncs_of_requests;
        let (left, was_reached) = self.stop_interrupting(&progress);
        match left {
            Some(run) if !was_reached => run(),
            left => drop(left),
        }
        // <llm-prose>
        // This waits until every interruption has finished or been dropped, since a
        // trigger's search may still be running one.
        // </llm-prose>
        let pauses: Vec<Pause> = pauses.iter().collect();
        let pauses = pauses.into_iter().zip(effects);

        let is_exact = match &meaning {
            Meaning::Query { .. }
            | Meaning::QueryChosen { .. }
            | Meaning::QueryCompared { .. }
            | Meaning::Clock { .. }
            | Meaning::Subscribe { .. }
            | Meaning::Unsubscribe { .. }
            | Meaning::SetPaused { .. } => true,
            // <llm-prose>
            // If a file changes while being read, each subscription can sync again on its
            // own.
            // </llm-prose>
            Meaning::Flush { .. } => syncs <= 1,
            Meaning::EnterState { .. } | Meaning::LeaveState { .. } => !was_reached,
        };
        if !is_exact || (has_builds && was_reached) {
            let mut differences = Vec::new();
            let mut others = Vec::new();
            for (Pause { seen, answer, .. }, Effect { tried, asked }) in pauses {
                self.disk.note_tried(tried);
                differences.push(self.disk.note(seen, self.now));
                others.extend(asked.zip(answer));
            }
            let meanwhile = Meanwhile::FilesChanged;
            self.conclude(client, meaning, messages, May::Succeed, meanwhile);
            for (Request { client, meaning, .. }, messages) in others {
                self.conclude(client, meaning, messages, May::Succeed, meanwhile);
            }
            for difference in differences {
                self.note_overlapping(&difference, &[client]);
            }
            return;
        }
        let (earlier, later): (Vec<_>, Vec<_>) =
            pauses.partition(|(pause, _)| pause.syncs_before < syncs);
        for (pause, effect) in earlier {
            self.note_pause(pause, effect);
        }
        self.conclude(client, meaning, messages, May::Succeed, Meanwhile::Nothing);
        for (pause, effect) in later {
            self.note_pause(pause, effect);
        }
    }

    // <llm-prose>
    /// Announces a successful sync's changes, then lets another sync fail halfway before
    /// subscriptions search. `receive_files` checks that nothing is sent in that case.
    // </llm-prose>
    pub(super) fn fail_before_delivery(&mut self, renamed: Pick, to: TreePath) {
        let Some(rename) = self.plan_rename(renamed, to) else { return };
        let action = self.rename(rename);
        block(self.root.sync_fully(None)).expect("the root can be read");
        self.announce();
        action.run(&self.root);
        self.look();
        self.deliver_to_all();
    }

    fn plan_interruption(
        &mut self,
        interruption: Interruption,
    ) -> Option<(Action, Effect)> {
        let has_builds = !self.builds.is_empty();
        let (action, asked) = match interruption {
            Interruption::Change(change) => {
                let change = self.plan(change);
                (Action::Change { change, syncs: !has_builds }, None)
            }
            Interruption::Rewrite(file) => {
                let files = self.disk.tree().iter().filter_map(|(path, entry)| {
                    let is_ours = path.as_str().starts_with('.');
                    match entry {
                        Entry::File { .. } if !is_ours => Some(path),
                        Entry::File { .. } | Entry::Dir | Entry::Symlink => None,
                    }
                });
                let files: Vec<&TreePath> = files.collect();
                let path = files[file.of(files.len())?].clone();
                let change = self.plan(Change::Write(path, Size::Small));
                (Action::Change { change, syncs: !has_builds }, None)
            }
            Interruption::FailingSync { renamed, to } => {
                let rename = self.plan_rename(renamed, to)?;
                (self.rename(rename), None)
            }
            Interruption::OtherQuery(_) if has_builds => return None,
            Interruption::OtherQuery(command) => {
                let request = self.request(Pick::FIRST, command)?;
                let client = Box::new(Client::new(&self.test_root));
                let value = request.value.clone();
                (Action::Ask { client, value }, Some(request))
            }
        };
        let tried = self.disk.take_tried();
        Some((action, Effect { tried, asked }))
    }

    // <llm-prose>
    /// A sync still succeeds if a subdirectory can't be listed, so we rename only entries
    /// directly in the root.
    // </llm-prose>
    fn plan_rename(&mut self, renamed: Pick, to: TreePath) -> Option<Rename> {
        let names = self.disk.tree().keys().filter(|path| {
            let name = path.as_str();
            let is_ours = name.starts_with('.') || name.starts_with("gate-");
            path.parent().is_none() && !is_ours
        });
        let names: Vec<&TreePath> = names.collect();
        let from = names[renamed.of(names.len())?].clone();
        let number = self.disk.next_number();
        let is_free = !self.disk.tree().contains_key(&to);
        let to = if is_free { to } else { TreePath::new(&format!("free-{number}")) };
        let gates =
            ["one", "two"].map(|gate| TreePath::new(&format!("gate-{number}-{gate}")));
        let paths = [&from, &to].into_iter().chain(&gates);
        self.disk.note_tried(paths.cloned().collect());
        Some(Rename { from, to, gates })
    }

    // <llm-prose>
    /// Sets `may_repeat` when syncs fail, because the sync after a failed one crawls and
    /// can report unchanged files (see "Recently changed files" in `docs/design.md`).
    // </llm-prose>
    fn rename(&mut self, rename: Rename) -> Action {
        let fails = self.trouble == Trouble::FailingSyncs;
        self.may_repeat |= fails;
        Action::Rename { rename, fails }
    }

    // <llm-prose>
    /// Uninstalls any remaining hook so a later command can't be interrupted, returning
    /// the unreached hook (if any) and whether an earlier interruption was reached.
    // </llm-prose>
    fn stop_interrupting(&self, progress: &Mutex<Progress>) -> (Option<TestHook>, bool) {
        let mut hooks = self.root.hooks();
        let progress = mem::replace(&mut *lock(progress), Progress::Over);
        let mut handovers = Handover::ALL.into_iter();
        let left = handovers.find_map(|handover| handover.hook(&mut hooks).take());
        // <llm-prose>
        // If `left` is `None`, a trigger's search may already have taken the hook.
        // </llm-prose>
        let was_reached = left.is_none() || progress == Progress::Reached;
        (left, was_reached)
    }

    fn note_pause(&mut self, pause: Pause, effect: Effect) {
        let Pause { syncs_before: _, seen, answer } = pause;
        let Effect { tried, asked } = effect;
        self.now.0 += 1;
        self.disk.note_tried(tried);
        let difference = self.disk.note(seen, self.now);
        self.note(&difference);
        if let Some((Request { client, meaning, .. }, messages)) = asked.zip(answer) {
            self.conclude(client, meaning, messages, May::Succeed, Meanwhile::Nothing);
        }
    }
}

struct Pause {
    syncs_before: usize,
    seen: SeenTree,
    answer: Option<Vec<Object>>,
}

struct Effect {
    tried: BTreeSet<TreePath>,
    asked: Option<Request>,
}

enum Action {
    Change { change: PlannedChange, syncs: bool },
    Rename { rename: Rename, fails: bool },
    Ask { client: Box<Client>, value: Value },
}

impl Action {
    fn run(self, root: &Arc<Root>) -> Option<Vec<Object>> {
        match self {
            Self::Change { change, syncs } => {
                change.make();
                if syncs {
                    let synced = block(root.sync_library(SyncMode::Events, None));
                    synced.expect("the root can be read");
                }
                None
            }
            Self::Rename { rename: Rename { from, to, gates }, fails } => {
                let at = |path: &TreePath| root.path().join(path.as_str());
                if fails && can_rename(&at(&from), &at(&to)) {
                    let gates = gates.each_ref().map(TreePath::as_str);
                    rename_with_gates(root, from.as_str(), to.as_str(), gates);
                } else {
                    let _ = fs::rename(at(&from), at(&to));
                }
                None
            }
            Self::Ask { mut client, value } => Some(client.answer(&value)),
        }
    }
}

struct Rename {
    from: TreePath,
    to: TreePath,
    gates: [TreePath; 2],
}

fn can_rename(from: &Path, to: &Path) -> bool {
    let parent = to.parent().expect("the root is above this path");
    // <llm-prose>
    // Renaming a closed directory into another directory fails.
    // </llm-prose>
    let is_closed = from.is_dir() && fs::read_dir(from).is_err();
    from.symlink_metadata().is_ok()
        && !is_closed
        && fs::read_dir(parent).is_ok()
        && to.symlink_metadata().is_err()
        && !to.starts_with(from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    NotReached,
    Reached,
    Over,
}

fn lock(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
    progress.lock().expect("no thread panicked with this lock")
}

fn install(
    root: &Arc<Root>,
    mut planned: VecDeque<(Handover, TestHook)>,
    progress: &Arc<Mutex<Progress>>,
) {
    let Some((handover, run)) = planned.pop_front() else { return };
    let next = root.clone();
    let shared = progress.clone();
    let hook: TestHook = Box::new(move || {
        {
            let mut progress = lock(&shared);
            if *progress == Progress::NotReached {
                *progress = Progress::Reached;
            }
        }
        // <llm-prose>
        // Queries without changes run their search in a Tokio task, which can't wait for
        // a sync.
        // </llm-prose>
        thread::spawn(run).join().expect("the interruption doesn't panic");
        install(&next, planned, &shared);
    });
    let mut hooks = root.hooks();
    if *lock(progress) != Progress::Over {
        *handover.hook(&mut hooks) = Some(hook);
    }
}
