// SPDX-License-Identifier: MPL-2.0

mod triggers;

use super::{
    Disposition, ListedRoot, Registry, Resolved, RootInUse, WatchKey, usage::Usage,
};
#[cfg(test)]
use crate::inspect::Inspect;
use crate::{
    display::printable::Printable,
    error::CommandError,
    names::TriggerName,
    root::{End, Root, RootActor, WatchEnd},
    trigger::{Trigger, TriggerDefinition, TriggerSpec},
};
use iddqd::IdOrdMap;
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use tokio::{
    select,
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tracing::{Instrument, Span, info_span, warn};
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
    ShutDown {
        reply: Reply<()>,
    },
    #[cfg(test)]
    Inspect(Inspect<RegistryActor>),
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
    directories: BTreeMap<PathBuf, Watched>,
    // <llm-prose>
    /// We key this by path, not `WatchKey`, so a new trigger with the same name waits for
    /// the old task to end even under a new watch.
    // </llm-prose>
    ending: BTreeMap<(PathBuf, TriggerName), JoinHandle<()>>,
    jobs: JoinSet<()>,
    roots: JoinSet<PathBuf>,
}

impl RegistryActor {
    pub(super) fn new(registry: Registry, inbox: Inbox<Message>) -> Self {
        Self {
            registry,
            inbox,
            directories: BTreeMap::new(),
            ending: BTreeMap::new(),
            jobs: JoinSet::new(),
            roots: JoinSet::new(),
        }
    }

    // <llm-prose>
    /// This task holds a `Registry` handle to itself, so dropping external handles won't
    /// stop it.
    // </llm-prose>
    pub(super) async fn run(mut self) {
        loop {
            select! {
                message = self.inbox.recv() => match message {
                    Some(Message::ShutDown { reply }) => {
                        self.shut_down().await;
                        let _ = reply.send(());
                        return;
                    }
                    Some(message) => self.handle(message),
                    None => return,
                },
                Some(stopped) = self.jobs.join_next() => {
                    stopped.expect("a job of the registry ends normally");
                }
                Some(path) = self.roots.join_next() => {
                    path.expect("a root's task ends normally");
                }
            }
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::List { reply } => {
                let listed = self.directories.iter().map(|(path, watched)| ListedRoot {
                    path: path.clone(),
                    root: Arc::downgrade(&watched.root),
                });
                let _ = reply.send(listed.collect());
            }
            Message::Find { path, reply } => {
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
                let root = self.begin_command(&path);
                let root = root.expect("the root is there, or was just added");
                let _ = reply.send(Resolved { root, is_new });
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
                let _ = reply.send(is_watched);
            }
            Message::EndIfIdle { watch, subscribers, now, reason, reply } => {
                let idle = self.end_if_idle(&watch, subscribers, now, &reason);
                let _ = reply.send(idle);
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
            Message::ShutDown { .. } => unreachable!("`run` handles this message"),
            #[cfg(test)]
            Message::Inspect(Inspect(run)) => run(self),
        }
    }

    // --- Watches ---

    fn watched(&mut self, path: &Path) -> Option<&mut Watched> {
        self.directories.get_mut(path)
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
        if self.directories.contains_key(&path) {
            return;
        }
        let (end, ends) = oneshot::channel();
        let span = root_span(&path);
        self.roots.spawn(actor.run(ends).instrument(span));
        let watched = Watched {
            usage: Usage::new(root.idle_reap_age(), Instant::now()),
            root,
            end,
            triggers: IdOrdMap::new(),
        };
        self.directories.insert(path, watched);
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
        let listeners = subscribers.count + watched.triggers.len();
        if !watched.usage.is_idle(now, listeners) {
            return IdleAnswer::AskAgain(watched.usage.next_check(now, listeners));
        }
        self.end(&watch.path, reason);
        IdleAnswer::Ended
    }

    fn warn_about_lost_triggers(&self, path: &Path, reason: &str) {
        let triggers = self.directories[path].definitions();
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
        let Watched { root, end, triggers, .. } = self.directories.remove(path)?;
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
        let _ = reply.send(ended);
    }

    // --- Shutdown ---

    // <llm-prose>
    /// We drop queued requests first, so a task we wait for can't wait forever for a
    /// reply.
    // </llm-prose>
    async fn shut_down(&mut self) {
        self.inbox.close();
        let mut waiting: BTreeSet<PathBuf> = BTreeSet::new();
        let mut ends = Vec::new();
        for (path, Watched { end, triggers, .. }) in mem::take(&mut self.directories) {
            ends.push(end);
            self.stop_triggers(&path, triggers);
            waiting.insert(path);
        }
        while let Some(stopped) = self.jobs.join_next().await {
            stopped.expect("a job of the registry ends normally");
        }

        for end in ends {
            let _ = end.send(End::Daemon);
        }
        let all = async {
            while let Some(path) = self.roots.join_next().await {
                waiting.remove(&path.expect("a root's task ends normally"));
            }
        };
        let limit = self.registry.environment.limits.unwatch;
        if timeout(limit, all).await.is_err() {
            for path in waiting {
                warn!(
                    "{}: ending the watch takes too long, so the daemon exits without it",
                    path.display()
                );
            }
        }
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

struct Watched {
    root: Arc<Root>,
    end: oneshot::Sender<End>,
    usage: Usage,
    triggers: IdOrdMap<Trigger>,
}

impl Watched {
    fn definitions(&self) -> Vec<TriggerDefinition> {
        self.triggers.iter().map(|trigger| trigger.definition().clone()).collect()
    }
}

fn trigger_names(triggers: &[TriggerDefinition]) -> String {
    let names = triggers.iter().filter_map(TriggerDefinition::name);
    let names: Vec<String> = names
        .map(|name| {
            format!("`{}`", Printable::new(&name.to_string()).without_backticks())
        })
        .collect();
    names.join(", ")
}
