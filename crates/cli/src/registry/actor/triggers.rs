// SPDX-License-Identifier: MPL-2.0

use super::{RegistryActor, Reply};
use crate::{
    error::CommandError,
    names::TriggerName,
    registry::{Disposition, WatchKey},
    root::Root,
    trigger::{Origin, StillRunning, StoppingTrigger, Trigger, TriggerSpec},
};
use iddqd::IdOrdMap;
use std::{path::Path, sync::Arc};
use tokio::sync::oneshot;

impl RegistryActor {
    // <llm-prose>
    /// When replacing a trigger, call `stop_trigger` first so `self.ending` holds the old
    /// task.
    // </llm-prose>
    fn start_trigger(&mut self, root: Arc<Root>, spec: TriggerSpec, origin: Origin) {
        let path = root.path().to_owned();
        let ending = self.ending.remove(&(path.clone(), spec.name().clone()));
        let socket = self.registry.environment.socket.clone();
        let trigger = Trigger::spawn(root, spec, origin, socket, ending);
        let watched = self.watched(&path).expect("it is watched");
        watched.triggers.insert_overwrite(trigger);
    }

    pub(super) fn set_trigger(
        &mut self,
        watch: &WatchKey,
        spec: TriggerSpec,
        reply: Reply<Result<Disposition, CommandError>>,
    ) {
        let name = spec.name().clone();
        let Some(watched) = self.find(watch) else {
            let _ = reply.send(Err(CommandError::failed("root was cancelled")));
            return;
        };
        let old = watched.triggers.get(&name);
        if old.is_some_and(|old| old.definition().is_same_as(spec.definition())) {
            let _ = reply.send(Ok(Disposition::AlreadyDefined));
            return;
        }
        // <llm-prose>
        // Even if the new trigger has to wait for the old command, it doesn't miss
        // changes meanwhile because its first run gets every matching file.
        // </llm-prose>
        let old = watched.triggers.remove(&name);
        let origin = if old.is_some() { Origin::Replacement } else { Origin::New };
        let root = watched.root.clone();
        let stopped = old.map(|old| self.stop_trigger(&watch.path, old));
        self.start_trigger(root, spec, origin);
        let disposition =
            if stopped.is_some() { Disposition::Replaced } else { Disposition::Created };
        self.answer_once_stopped(stopped, reply, disposition, move |error| {
            format!(
                "trigger {name} is replaced, but the new command has to wait for the old \
                 one: {error}"
            )
        });
    }

    pub(super) fn remove_trigger(
        &mut self,
        watch: &WatchKey,
        name: TriggerName,
        reply: Reply<Result<bool, CommandError>>,
    ) {
        let Some(watched) = self.find(watch) else {
            let _ = reply.send(Ok(false));
            return;
        };
        let removed = watched.triggers.remove(&name);
        let stopped = removed.map(|removed| self.stop_trigger(&watch.path, removed));
        let is_deleted = stopped.is_some();
        self.answer_once_stopped(stopped, reply, is_deleted, move |error| {
            format!("trigger {name} is deleted, but {error}")
        });
    }

    fn answer_once_stopped<T, F>(
        &mut self,
        stopped: Option<oneshot::Receiver<Result<(), StillRunning>>>,
        reply: Reply<Result<T, CommandError>>,
        value: T,
        explain: F,
    ) where
        T: Send + 'static,
        F: FnOnce(StillRunning) -> String + Send + 'static,
    {
        let Some(stopped) = stopped else {
            let _ = reply.send(Ok(value));
            return;
        };
        self.jobs.spawn(async move {
            let stopped = stopped.await.expect("a trigger reports that it has stopped");
            let result = stopped.map(|()| value);
            let result = result.map_err(|error| CommandError::failed(explain(error)));
            let _ = reply.send(result);
        });
    }

    // <llm-prose>
    /// Spawns a job in `self.jobs` for each trigger so `shut_down` waits for them.
    // </llm-prose>
    pub(super) fn stop_triggers(&mut self, path: &Path, triggers: IdOrdMap<Trigger>) {
        for trigger in triggers {
            let stopped = self.stop_trigger(path, trigger);
            self.jobs.spawn(async move {
                // <llm-prose>
                // If the command keeps running, the trigger's task logs it.
                // </llm-prose>
                let _ = stopped.await.expect("a trigger reports that it has stopped");
            });
        }
    }

    fn stop_trigger(
        &mut self,
        path: &Path,
        trigger: Trigger,
    ) -> oneshot::Receiver<Result<(), StillRunning>> {
        let name = trigger.name().clone();
        let StoppingTrigger { stopped, task } = trigger.stop();
        self.ending.retain(|_, task| !task.is_finished());
        self.ending.insert((path.to_owned(), name), task);
        stopped
    }
}
