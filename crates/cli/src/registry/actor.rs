// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Requests that change watches or triggers aren't answered until the state file records
//! the change or writing fails.
// </llm-prose>

pub(super) mod restoring;
mod triggers;

use super::{
    Disposition, ListedRoot, ListedState, Registry, Resolved, RootInUse, WatchKey,
    saver::{Answer, Saver, answer},
    state_file::{SaveProblem, SavedWatches, StateFile},
    usage::Usage,
};
#[cfg(test)]
use crate::inspect::Inspect;
use crate::{
    error::CommandError,
    names::TriggerName,
    root::{End, Root, RootActor, WatchEnd},
    runtime::sleep_until_time,
    server::StopRequest,
    trigger::{Trigger, TriggerDefinition, TriggerSpec},
};
use iddqd::IdOrdMap;
use restoring::{Restored, trigger_names};
use std::{
    collections::{BTreeMap, BTreeSet},
    io, mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use tokio::{
    select,
    sync::{oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tracing::{Instrument, Span, error, info_span, warn};
use watchy::mailbox::Inbox;

pub(super) type Reply<T> = oneshot::Sender<T>;

#[derive(Debug)]
pub(super) enum Message {
    List {
        reply: Reply<Vec<ListedRoot>>,
    },
    Find {
        path: PathBuf,
        reply: Reply<Option<RootInUse>>,
    },
    Add {
        actor: Box<RootActor>,
        reply: Reply<Resolved>,
    },
    CommandEnded {
        watch: WatchKey,
    },
    EndWatch {
        watch: WatchKey,
        end: WatchEnd,
        reply: Reply<bool>,
    },
    EndIfIdle {
        watch: WatchKey,
        subscribers: Subscribers,
        now: Instant,
        reason: String,
        reply: Reply<IdleAnswer>,
    },
    EndAll {
        reason: String,
        reply: Reply<EndedWatches>,
    },
    Forget {
        path: PathBuf,
        reason: String,
        reply: Reply<EndedWatches>,
    },
    SetTrigger {
        watch: WatchKey,
        spec: Box<TriggerSpec>,
        reply: Reply<Result<Disposition, CommandError>>,
    },
    RemoveTrigger {
        watch: WatchKey,
        name: TriggerName,
        reply: Reply<Result<bool, CommandError>>,
    },
    TriggerDefinitions {
        watch: WatchKey,
        reply: Reply<Vec<TriggerDefinition>>,
    },
    Loaded {
        file: StateFile,
        watches: io::Result<SavedWatches>,
        reply: Reply<()>,
    },
    RetrySave {
        reply: Reply<()>,
    },
    WaitForSave {
        reply: Reply<()>,
    },
    StopOnceSaved(StopOnceSaved),
    ShutDown {
        reply: Reply<()>,
    },
    #[cfg(test)]
    Inspect(Inspect<RegistryActor>),
}

impl Message {
    fn is_change(&self) -> bool {
        match self {
            Self::Add { .. }
            | Self::EndWatch { .. }
            | Self::EndIfIdle { .. }
            | Self::EndAll { .. }
            | Self::Forget { .. }
            | Self::SetTrigger { .. }
            | Self::RemoveTrigger { .. }
            | Self::Loaded { .. } => true,
            Self::List { .. }
            | Self::Find { .. }
            | Self::CommandEnded { .. }
            | Self::TriggerDefinitions { .. }
            | Self::RetrySave { .. }
            | Self::WaitForSave { .. }
            | Self::StopOnceSaved(_)
            | Self::ShutDown { .. } => false,
            #[cfg(test)]
            Self::Inspect(_) => false,
        }
    }
}

#[derive(Debug)]
pub(super) struct StopOnceSaved {
    pub(super) stop: StopRequest,
    // <llm-prose>
    /// If the caller stops waiting before a decision, the daemon keeps running.
    // </llm-prose>
    pub(super) reply: Reply<Result<(), String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscribers {
    pub count: usize,
    pub last_left: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAnswer {
    Ended,
    AskAgain(Option<Instant>),
}

#[derive(Debug, Default)]
pub(super) struct EndedWatches {
    pub(super) paths: Vec<PathBuf>,
    pub(super) roots: Vec<Arc<Root>>,
}

pub(super) struct RegistryActor {
    registry: Registry,
    inbox: Inbox<Message>,
    directories: BTreeMap<PathBuf, Directory>,
    // <llm-prose>
    /// We key this by path, not `WatchKey`, so a new trigger with the same name waits for
    /// the old task to end even under a new watch.
    // </llm-prose>
    ending: BTreeMap<(PathBuf, TriggerName), JoinHandle<()>>,
    pub(super) saver: Saver,
    stops: Vec<StopOnceSaved>,
    is_stopping: bool,
    jobs: JoinSet<Answer>,
    // <llm-prose>
    /// `shut_down` doesn't wait for these, because they can take forever.
    // </llm-prose>
    restores: JoinSet<(PathBuf, Restored)>,
    roots: JoinSet<PathBuf>,
}

impl RegistryActor {
    pub(super) fn new(
        registry: Registry,
        inbox: Inbox<Message>,
        save_problem: watch::Sender<Option<SaveProblem>>,
    ) -> Self {
        let retry_after = registry.environment.limits.save_retry;
        Self {
            registry,
            inbox,
            directories: BTreeMap::new(),
            ending: BTreeMap::new(),
            saver: Saver::new(save_problem, retry_after),
            stops: Vec::new(),
            is_stopping: false,
            jobs: JoinSet::new(),
            restores: JoinSet::new(),
            roots: JoinSet::new(),
        }
    }

    // <llm-prose>
    /// This task holds a `Registry` handle to itself, so dropping external handles won't
    /// stop it.
    // </llm-prose>
    pub(super) async fn run(mut self) {
        loop {
            let retry_at = self.saver.retry_at();
            select! {
                message = self.inbox.recv() => match message {
                    Some(Message::ShutDown { reply }) => {
                        self.shut_down().await;
                        let _ = reply.send(());
                        return;
                    }
                    // <llm-prose>
                    // The next daemon wouldn't see this change, so the caller must get an
                    // error.
                    // </llm-prose>
                    Some(message) if self.is_stopping && message.is_change() => {
                        drop(message);
                    }
                    Some(message) => self.handle(message),
                    None => return,
                },
                Some(stopped) = self.jobs.join_next() => {
                    let answer = stopped.expect("a job of the registry ends normally");
                    self.saver.answer_once_saved(answer);
                }
                () = self.saver.finish_save(), if self.saver.is_saving() => {}
                () = sleep_until_time(retry_at) => self.saver.retry(),
                Some(restored) = self.restores.join_next() => {
                    let (saved, restored) = restored.expect("no restore panics");
                    self.finish_restore(&saved, restored);
                }
                Some(path) = self.roots.join_next() => {
                    path.expect("a root's task ends normally");
                }
            }
            self.start_save_if_needed();
            self.decide_on_stops();
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::List { reply } => {
                let listed = self.directories.iter().filter_map(|(path, directory)| {
                    let (state, triggers) = match directory {
                        Directory::Watched(watched) => {
                            let triggers = watched.triggers.iter().map(Trigger::listed);
                            let root = Arc::downgrade(&watched.root);
                            (ListedState::Watched(root), triggers.collect())
                        }
                        Directory::Restoring { .. } => {
                            (ListedState::Restoring, Vec::new())
                        }
                        Directory::NotRestored { .. } => return None,
                    };
                    Some(ListedRoot { path: path.clone(), triggers, state })
                });
                let _ = reply.send(listed.collect());
            }
            Message::Find { path, reply } => {
                if let Some(Directory::Restoring { waiting, .. }) =
                    self.directories.get_mut(&path)
                {
                    waiting.retain(|reply| !reply.is_closed());
                    waiting.push(reply);
                    return;
                }
                // <llm-prose>
                // If the caller has left, `send` drops `RootInUse`, which sends
                // `CommandEnded`.
                // </llm-prose>
                let _ = reply.send(self.begin_command(&path));
            }
            Message::Add { actor, reply } => {
                let path = actor.root().path().to_owned();
                let is_new = self.watched(&path).is_none();
                self.add(*actor);
                self.saver.note_change();
                let root = self.begin_command(&path);
                let root = root.expect("the root is there, or was just added");
                self.saver.answer_once_saved(answer(reply, Resolved { root, is_new }));
            }
            Message::CommandEnded { watch } => {
                if let Some(watched) = self.find(&watch) {
                    watched.usage.end_command(Instant::now());
                }
            }
            Message::EndWatch { watch, end, reply } => {
                let is_watched = self.find(&watch).is_some();
                if is_watched {
                    self.warn_about_lost_triggers(&watch.path, &end.reason);
                    self.end(&watch.path, end);
                }
                self.saver.answer_once_saved(answer(reply, is_watched));
            }
            Message::EndIfIdle { watch, subscribers, now, reason, reply } => {
                let idle = self.end_if_idle(&watch, subscribers, now, &reason);
                self.saver.answer_once_saved(answer(reply, idle));
            }
            Message::EndAll { reason, reply } => {
                let paths = self.directories.keys().cloned().collect();
                self.end_and_answer(paths, &reason, reply);
            }
            Message::Forget { path, reason, reply } => {
                self.end_and_answer(vec![path], &reason, reply);
            }
            Message::SetTrigger { watch, spec, reply } => {
                self.set_trigger(&watch, *spec, reply);
            }
            Message::RemoveTrigger { watch, name, reply } => {
                self.remove_trigger(&watch, name, reply);
            }
            Message::TriggerDefinitions { watch, reply } => {
                let definitions = self.find(&watch).map(|watched| watched.definitions());
                let _ = reply.send(definitions.unwrap_or_default());
            }
            Message::Loaded { file, watches, reply } => {
                self.start_restoring(file, watches);
                self.saver.answer_once_saved(answer(reply, ()));
            }
            Message::RetrySave { reply } => {
                self.saver.retry();
                self.saver.answer_once_saved(answer(reply, ()));
            }
            Message::WaitForSave { reply } => {
                self.saver.answer_once_saved(answer(reply, ()))
            }
            Message::StopOnceSaved(stop) => {
                self.saver.check_and_save();
                self.stops.push(stop);
            }
            Message::ShutDown { .. } => unreachable!("`run` handles this message"),
            #[cfg(test)]
            Message::Inspect(Inspect(run)) => run(self),
        }
    }

    // --- Watches ---

    fn watched(&mut self, path: &Path) -> Option<&mut Watched> {
        match self.directories.get_mut(path)? {
            Directory::Watched(watched) => Some(watched),
            Directory::Restoring { .. } | Directory::NotRestored { .. } => None,
        }
    }

    fn find(&mut self, watch: &WatchKey) -> Option<&mut Watched> {
        self.watched(&watch.path).filter(|watched| watched.root.era() == watch.era)
    }

    fn begin_command(&mut self, path: &Path) -> Option<RootInUse> {
        let watched = self.watched(path)?;
        watched.usage.begin_command();
        Some(RootInUse(watched.root.clone()))
    }

    fn add(&mut self, actor: RootActor) {
        let root = actor.root().clone();
        let path = root.path().to_owned();
        let (saved, waiting) = match self.directories.get_mut(&path) {
            Some(Directory::Watched(_)) => return,
            Some(Directory::Restoring { triggers, waiting }) => {
                (mem::take(triggers), mem::take(waiting))
            }
            Some(Directory::NotRestored { triggers }) => {
                (mem::take(triggers), Vec::new())
            }
            None => (Vec::new(), Vec::new()),
        };
        let (end, ends) = oneshot::channel();
        let span = root_span(&path);
        self.roots.spawn(actor.run(ends).instrument(span));
        let watched = Watched {
            usage: Usage::new(root.idle_reap_age(), Instant::now()),
            root: root.clone(),
            end,
            triggers: IdOrdMap::new(),
            unparsed_triggers: Vec::new(),
        };
        self.directories.insert(path.clone(), Directory::Watched(watched));
        self.restore_triggers(&root, saved);
        for reply in waiting {
            let _ = reply.send(self.begin_command(&path));
        }
    }

    fn end_if_idle(
        &mut self,
        watch: &WatchKey,
        subscribers: Subscribers,
        now: Instant,
        reason: &str,
    ) -> IdleAnswer {
        let Some(watched) = self.find(watch) else {
            return IdleAnswer::AskAgain(None);
        };
        watched.usage.note_use(subscribers.last_left);
        // <llm-prose>
        // Unparsed triggers exist only in the state file, so ending the watch would
        // remove them.
        // </llm-prose>
        let triggers = watched.triggers.len() + watched.unparsed_triggers.len();
        let listeners = subscribers.count + triggers;
        if !watched.usage.is_idle(now, listeners) {
            return IdleAnswer::AskAgain(watched.usage.next_check(now, listeners));
        }
        self.end(&watch.path, reason);
        IdleAnswer::Ended
    }

    fn warn_about_lost_triggers(&self, path: &Path, reason: &str) {
        let triggers = self.directories[path].triggers_to_save();
        if !triggers.is_empty() {
            warn!(
                "{}: the watch ends: {reason}. This also removes its triggers: {}. Watching \
                 this path again won't restore them",
                path.display(),
                trigger_names(&triggers)
            );
        }
    }

    fn end<E: Into<WatchEnd>>(&mut self, path: &Path, reason: E) -> Option<Arc<Root>> {
        let directory = self.directories.remove(path)?;
        self.saver.note_change();
        let Watched { root, end, triggers, .. } = match directory {
            Directory::Watched(watched) => watched,
            Directory::Restoring { waiting, .. } => {
                for reply in waiting {
                    let _ = reply.send(None);
                }
                return None;
            }
            Directory::NotRestored { .. } => return None,
        };
        let _ = end.send(End::Watch(reason.into()));
        self.stop_triggers(path, triggers);
        Some(root)
    }

    fn end_and_answer(
        &mut self,
        paths: Vec<PathBuf>,
        reason: &str,
        reply: Reply<EndedWatches>,
    ) {
        let mut ended = EndedWatches::default();
        for path in paths {
            if self.directories.contains_key(&path) {
                ended.roots.extend(self.end(&path, reason));
                ended.paths.push(path);
            }
        }
        self.saver.answer_once_saved(answer(reply, ended));
    }

    // --- The state file ---

    fn start_save_if_needed(&mut self) {
        self.saver.start_save_if_needed(|| {
            let watches = self.directories.iter();
            let watches = watches
                .map(|(path, directory)| (path.clone(), directory.triggers_to_save()));
            SavedWatches(watches.collect())
        });
    }

    // --- Shutdown ---

    fn decide_on_stops(&mut self) {
        if self.stops.is_empty() || self.saver.is_saving() {
            return;
        }
        let unsaved = self.saver.why_unsaved();
        for StopOnceSaved { stop, reply } in mem::take(&mut self.stops) {
            let decision = unsaved.clone().map_or(Ok(()), Err);
            let is_stop = decision.is_ok();
            if reply.send(decision).is_ok() && is_stop {
                self.saver.finish();
                self.is_stopping = true;
                stop.send();
            }
        }
    }

    // <llm-prose>
    /// Ends every watch on daemon exit while leaving them in the state file for the next
    /// daemon. These steps must run in order:
    ///
    /// 1. We drop queued requests first, so a task we wait for can't wait forever for a
    ///    reply.
    /// 2. We save and close `saver` before ending watches, so ending them doesn't change
    ///    the state file.
    /// 3. We keep `StateFile` (and its lock) until triggers have stopped, so another
    ///    daemon can't run the same commands at the same time.
    // </llm-prose>
    async fn shut_down(&mut self) {
        self.inbox.close();
        for directory in self.directories.values_mut() {
            if let Directory::Restoring { waiting, .. } = directory {
                waiting.clear();
            }
        }
        let limit = self.registry.environment.limits.unwatch;
        let started = Instant::now();
        if timeout(limit, self.save_for_the_last_time()).await.is_err() {
            error!(
                "writing the state file takes too long, so the daemon exits without saving the \
                 latest changes to its watches and triggers"
            );
        }
        let state_file = self.saver.close();
        // <llm-prose>
        // Even if saving used the entire limit, we still leave time for watches that can
        // end quickly.
        // </llm-prose>
        let left = limit.saturating_sub(started.elapsed()).max(limit / 5);

        let mut waiting: BTreeSet<PathBuf> = BTreeSet::new();
        let mut ends = Vec::new();
        for (path, directory) in mem::take(&mut self.directories) {
            if let Directory::Watched(Watched { end, triggers, .. }) = directory {
                ends.push(end);
                self.stop_triggers(&path, triggers);
                waiting.insert(path);
            }
        }
        while let Some(stopped) = self.jobs.join_next().await {
            let answer = stopped.expect("a job of the registry ends normally");
            self.saver.answer_once_saved(answer);
        }
        drop(state_file);

        for end in ends {
            let _ = end.send(End::Daemon);
        }
        let all = async {
            while let Some(path) = self.roots.join_next().await {
                waiting.remove(&path.expect("a root's task ends normally"));
            }
        };
        if timeout(left, all).await.is_err() {
            for path in waiting {
                warn!(
                    "{}: ending the watch takes too long, so the daemon exits without it",
                    path.display()
                );
            }
        }
    }

    async fn save_for_the_last_time(&mut self) {
        self.finish_saving().await;
        self.saver.retry();
        self.finish_saving().await;
    }

    async fn finish_saving(&mut self) {
        loop {
            self.start_save_if_needed();
            if !self.saver.is_saving() {
                return;
            }
            self.saver.finish_save().await;
        }
    }

    #[cfg(test)]
    pub(super) fn is_restoring(&self) -> bool {
        !self.restores.is_empty()
    }

    #[cfg(test)]
    pub(super) fn running_jobs(&self) -> usize {
        self.jobs.len()
    }
}

fn root_span(path: &Path) -> Span {
    let label = format!("root {}", path.display());
    info_span!("root", label = %label)
}

// <llm-prose>
/// All three variants are saved to the state file so a watch isn't lost if the daemon is
/// killed during restoration or if restoring it fails.
// </llm-prose>
enum Directory {
    Restoring { triggers: Vec<TriggerDefinition>, waiting: Vec<Reply<Option<RootInUse>>> },
    NotRestored { triggers: Vec<TriggerDefinition> },
    Watched(Watched),
}

impl Directory {
    fn triggers_to_save(&self) -> Vec<TriggerDefinition> {
        match self {
            Self::Restoring { triggers, .. } | Self::NotRestored { triggers } => {
                triggers.clone()
            }
            Self::Watched(watched) => {
                let mut triggers = watched.unparsed_triggers.clone();
                triggers.extend(watched.definitions());
                triggers
            }
        }
    }
}

struct Watched {
    root: Arc<Root>,
    end: oneshot::Sender<End>,
    usage: Usage,
    triggers: IdOrdMap<Trigger>,
    unparsed_triggers: Vec<TriggerDefinition>,
}

impl Watched {
    fn forget_unparsed(&mut self, name: &TriggerName) -> bool {
        let before = self.unparsed_triggers.len();
        self.unparsed_triggers.retain(|trigger| trigger.name().as_ref() != Some(name));
        self.unparsed_triggers.len() < before
    }

    fn definitions(&self) -> Vec<TriggerDefinition> {
        self.triggers.iter().map(|trigger| trigger.definition().clone()).collect()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::registry::{
        IfNotWatched,
        testing::{block, trigger, trigger_spec},
        tests::{read_state, registry, state, state_entry},
    };
    use hegel::{TestCase, generators as gs};
    use std::{collections::BTreeMap, fs};
    use tempfile::TempDir;
    use tokio::sync::oneshot::Receiver;

    const DIRS: [&str; 2] = ["a", "b"];
    const TRIGGERS: [&str; 2] = ["t", "u"];
    const COMMANDS: [&str; 2] = ["true", "false"];

    struct WatchedDir {
        watch: WatchKey,
        triggers: BTreeMap<&'static str, &'static str>,
    }

    enum Asked {
        Added(Receiver<Resolved>),
        Ended(Receiver<bool>),
        Set { expected: Disposition, answer: Receiver<Result<Disposition, CommandError>> },
        Removed { expected: bool, answer: Receiver<Result<bool, CommandError>> },
    }

    struct Orders {
        registry: Registry,
        dir: TempDir,
        model: BTreeMap<PathBuf, WatchedDir>,
        asked: Vec<Asked>,
    }

    impl Orders {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("directory created");
            for name in DIRS {
                fs::create_dir(dir.path().join(name)).expect("directory created");
            }
            let registry = registry(&dir.path().join("state"));
            Self { registry, dir, model: BTreeMap::new(), asked: Vec::new() }
        }

        fn send(&self, message: Message) {
            self.registry.messages.send(message).expect("the registry is running");
        }

        fn step(&mut self, tc: &TestCase) {
            let path = self.dir.path().join(tc.draw(gs::sampled_from(DIRS.to_vec())));
            let path = path.canonicalize().expect("the directory exists");
            let name = tc.draw(gs::sampled_from(TRIGGERS.to_vec()));
            let watched = self.model.get(&path).map(|watched| watched.watch.clone());
            let asked = match (tc.draw(gs::integers::<u8>().max_value(9)), watched) {
                (0..=3, Some(watch)) => self.set_trigger(tc, watch, name),
                (4 | 5, Some(watch)) => {
                    let (reply, answer) = oneshot::channel();
                    let name_to_remove = TriggerName::new(name).expect("it is short");
                    self.send(Message::RemoveTrigger {
                        watch,
                        name: name_to_remove,
                        reply,
                    });
                    let watched = self.model.get_mut(&path).expect("it is watched");
                    let expected = watched.triggers.remove(name).is_some();
                    Asked::Removed { expected, answer }
                }
                (6, Some(watch)) => {
                    let (reply, answer) = oneshot::channel();
                    let end = "the test ends it".into();
                    self.send(Message::EndWatch { watch, end, reply });
                    self.model.remove(&path);
                    Asked::Ended(answer)
                }
                (7, _) => {
                    self.check_answers();
                    self.check_state_file();
                    return;
                }
                (_, _) => self.add(path),
            };
            // <llm-prose>
            // Dropping `asked` simulates a caller leaving early, whose requested change
            // must still happen.
            // </llm-prose>
            if tc.draw(gs::integers::<u8>().max_value(3)) > 0 {
                self.asked.push(asked);
            }
        }

        fn add(&mut self, path: PathBuf) -> Asked {
            let root = block(self.registry.open(&path, Arc::default()));
            let mut actor = root.expect("the root can be watched");
            actor.keep_quiet();
            let watch = actor.root().key();
            let (reply, answer) = oneshot::channel();
            self.send(Message::Add { actor: Box::new(actor), reply });
            self.model
                .entry(path)
                .or_insert(WatchedDir { watch, triggers: BTreeMap::new() });
            Asked::Added(answer)
        }

        fn set_trigger(
            &mut self,
            tc: &TestCase,
            watch: WatchKey,
            name: &'static str,
        ) -> Asked {
            let command = tc.draw(gs::sampled_from(COMMANDS.to_vec()));
            let root = block(self.registry.resolve(&watch.path, IfNotWatched::Fail));
            let root = root.expect("the root is watched");
            let spec = trigger_spec(&root, name, command);
            let (reply, answer) = oneshot::channel();
            let watched = self.model.get_mut(&watch.path).expect("it is watched");
            let expected = match watched.triggers.insert(name, command) {
                None => Disposition::Created,
                Some(old) if old == command => Disposition::AlreadyDefined,
                Some(_) => Disposition::Replaced,
            };
            self.send(Message::SetTrigger { watch, spec: Box::new(spec), reply });
            Asked::Set { expected, answer }
        }

        fn check_answers(&mut self) {
            for asked in mem::take(&mut self.asked) {
                match asked {
                    Asked::Added(answer) => {
                        answer.blocking_recv().expect("there is an answer");
                    }
                    Asked::Ended(answer) => {
                        assert_eq!(answer.blocking_recv(), Ok(true));
                    }
                    Asked::Set { expected, answer } => {
                        assert_eq!(answer.blocking_recv(), Ok(Ok(expected)));
                    }
                    Asked::Removed { expected, answer } => {
                        assert_eq!(answer.blocking_recv(), Ok(Ok(expected)));
                    }
                }
            }
        }

        fn check_state_file(&self) {
            // <llm-prose>
            // Callers that left early may have sent the latest changes, so we wait on
            // `retry_save` before reading the state file.
            // </llm-prose>
            block(self.registry.retry_save());
            self.check_saved();
        }

        fn check_saved(&self) {
            let expected = self.model.iter().map(|(path, watched)| {
                let triggers =
                    watched.triggers.iter().map(|(name, command)| trigger(name, command));
                state_entry(path, triggers.collect())
            });
            let expected = state(expected.collect());
            let state_file = self.dir.path().join("state");
            if self.model.is_empty() && !state_file.exists() {
                return;
            }
            let saved = read_state(&state_file);
            assert!(saved.is_same_as(&expected), "{saved:?} instead of {expected:?}");
        }
    }

    impl Drop for Orders {
        fn drop(&mut self) {
            // <llm-prose>
            // We shut down the registry before `dir` drops so an in-progress state-file
            // write can't leave the directory behind.
            // </llm-prose>
            block(self.registry.shut_down());
        }
    }

    #[hegel::test(test_cases = 100)]
    fn every_accepted_change_is_answered_and_saved(tc: TestCase) {
        let mut orders = Orders::new();
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(20)) {
            orders.step(&tc);
        }
        block(orders.registry.shut_down());
        orders.check_saved();
        orders.check_answers();
    }
}
