// SPDX-License-Identifier: MPL-2.0

mod actor;
mod saver;
mod state_file;
mod usage;

pub use actor::{IdleAnswer, Subscribers};

#[cfg(test)]
use crate::inspect::Inspect;
#[cfg(test)]
use crate::sync_gate::SyncGate;
use crate::{
    clock::Era,
    config::RootConfig,
    environment::Environment,
    error::{CommandError, WatchError},
    filename::relative_path,
    names::TriggerName,
    root::{Root, RootActor, WatchEnd},
    runtime::blocking,
    server::StopRequest,
    system::{self, is_known_to_be_canonical, plain_path},
    trigger::{ListedTrigger, TriggerDefinition, TriggerSpec},
    user_config::UserConfig,
    value::{Object, add_warning},
};
use actor::{
    EndedWatches, Message, RegistryActor, Reply, StopOnceSaved, restoring::Restored,
};
use state_file::SaveProblem;
pub use state_file::{
    NewerState, ReadStateFile, SavedPath, SavedPaths, StateFile, StateLock,
};
use std::{
    collections::BTreeSet,
    io,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::{Instant, SystemTime},
};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    sync::{Semaphore, mpsc, oneshot, watch},
    time::timeout,
};
use tracing::{Instrument, info_span, warn};
#[cfg(not(test))]
use watchy::Ignore;
use watchy::{
    Error as LibraryError, IgnoreRules, LocalWatchy, Options, WatchOptions,
    mailbox::{ask, mailbox},
};
use watchy_sys::{CaseSensitivity, os_errno};

// <llm-prose>
/// The `messages` channel is unbounded, but it can't grow without bound because senders
/// wait for a reply. The only exceptions are `CommandEnded` and `request_end`, and
/// neither is sent often.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Registry {
    environment: Arc<Environment>,
    daemon_started: SystemTime,
    lookups: Arc<Semaphore>,
    messages: mpsc::UnboundedSender<Message>,
    save_problem: watch::Receiver<Option<SaveProblem>>,
}

impl Registry {
    pub fn start(environment: Arc<Environment>, runtime: &Handle) -> Self {
        let (messages, inbox) = mailbox();
        let (problem, save_problem) = watch::channel(None);
        let registry = Self {
            daemon_started: SystemTime::now(),
            lookups: Arc::new(Semaphore::new(environment.limits.lookups)),
            environment,
            messages,
            save_problem,
        };
        let actor = RegistryActor::new(registry.clone(), inbox, problem);
        runtime.spawn(actor.run().instrument(info_span!("registry", label = "registry")));
        registry
    }

    // <llm-prose>
    /// Unlike `resolve`, listing roots doesn't prevent them from becoming idle.
    // </llm-prose>
    pub async fn list(&self) -> Result<Vec<ListedRoot>, DaemonExiting> {
        self.ask(|reply| Message::List { reply }).await
    }

    pub async fn last_news_at(&self) -> Option<Instant> {
        let listed = self.list().await.ok()?;
        let views = listed.iter().filter_map(|listed| listed.root()?.view().ok());
        views.map(|view| view.last_news_at()).max()
    }

    pub async fn paths(&self) -> Result<Vec<PathBuf>, DaemonExiting> {
        Ok(self.list().await?.into_iter().map(|listed| listed.path).collect())
    }

    pub async fn resolve(
        &self,
        path: &Path,
        if_not_watched: IfNotWatched,
    ) -> Result<RootInUse, CommandError> {
        Ok(self.resolve_or_watch(path, if_not_watched).await?.root)
    }

    async fn resolve_or_watch(
        &self,
        path: &Path,
        if_not_watched: IfNotWatched,
    ) -> Result<Resolved, CommandError> {
        self.find_or_watch(path, if_not_watched).await.map_err(
            |WatchError { error, .. }| {
                CommandError::RootResolve(format!(
                    "unable to resolve root {}: {}",
                    path.display(),
                    match error {
                        CommandError::RootResolve(reason) => {
                            format!("failed to resolve root: {reason}")
                        }
                        CommandError::Failed(_)
                        | CommandError::Validation(_)
                        | CommandError::QueryParse(_)
                        | CommandError::QueryExec(_)
                        | CommandError::SourceControl(_) => error.to_string(),
                    }
                ))
            },
        )
    }

    pub async fn find_or_watch(
        &self,
        path: &Path,
        if_not_watched: IfNotWatched,
    ) -> Result<Resolved, WatchError> {
        let watched_already = |root| Resolved { root, is_new: false };
        if !path.is_absolute() {
            return Err(WatchError::refused(format!(
                "path \"{}\" must be absolute",
                path.display()
            )));
        }
        // <llm-prose>
        // This fast path avoids `canonicalize`, whose blocking-pool job takes about as
        // long as the rest of a small query.
        // </llm-prose>
        if let Some(root) = self.find(path).await?
            && is_known_to_be_canonical(path)
        {
            return Ok(watched_already(root));
        }
        let resolved = self.canonicalize(path).await;
        // <llm-prose>
        // `canonicalize` fails for a deleted directory, even though it may still have a
        // root.
        // </llm-prose>
        let name = resolved.as_deref().unwrap_or(path);
        if name == Path::new("/") {
            return Err(WatchError::refused("cannot watch \"/\"".to_owned()));
        }
        // <llm-prose>
        // If `path` still has a watch even though it now resolves elsewhere, part of
        // `path` became a symlink after the watch started (for example, `/a/b` was
        // watched and `/a` was later replaced with a symlink).
        // </llm-prose>
        if let Ok(resolved) = &resolved
            && resolved != path
            && let Some(stale) = self.find(path).await?
            && let Some(end) = stale.moved().await
        {
            self.end_watch(&stale, end).await?;
        }
        if let Some(root) = self.find(name).await? {
            return Ok(watched_already(root));
        }
        let resolved = resolved.map_err(|error| WatchError {
            errno: error.raw_os_error().map(os_errno),
            ..WatchError::refused(format!("realpath({}) -> {error}", path.display()))
        })?;
        match if_not_watched {
            IfNotWatched::Fail => Err(WatchError::refused(format!(
                "directory {} is not watched",
                resolved.display()
            ))),
            IfNotWatched::Watch => self.watch(&resolved).await,
        }
    }

    // <llm-prose>
    /// This waits if the root is still being restored from the state file.
    // </llm-prose>
    pub async fn find(&self, path: &Path) -> Result<Option<RootInUse>, DaemonExiting> {
        self.ask(|reply| Message::Find { path: path.to_owned(), reply }).await
    }

    // <llm-prose>
    /// `path` must not contain symlinks.
    // </llm-prose>
    async fn watch(&self, path: &Path) -> Result<Resolved, WatchError> {
        let actor = self
            .open(
                path,
                #[cfg(test)]
                Arc::default(),
            )
            .await?;
        self.add(actor).await
    }

    async fn add(&self, actor: RootActor) -> Result<Resolved, WatchError> {
        Ok(self.ask(|reply| Message::Add { actor: Box::new(actor), reply }).await?)
    }

    async fn open(
        &self,
        path: &Path,
        #[cfg(test)] sync_gate: Arc<SyncGate>,
    ) -> Result<RootActor, WatchError> {
        // <llm-prose>
        // We load the config first so the library has its ignore rules when starting the
        // watch, but we report a config error only if the watch succeeds. For example, if
        // `path` is a file, the client should hear that it isn't a directory.
        //
        // Each root gets its own `LocalWatchy`, because a shared one could return the
        // directory's old watch before that watch finishes ending.
        // </llm-prose>
        let user_config = self.environment.config.clone();
        let dir = path.to_owned();
        let look_up = self.look_up(move || {
            check_allowed(&user_config, &dir)?;
            #[cfg(feature = "testing")]
            wait_while_stuck(&dir);
            Ok::<_, WatchError>(RootConfig::load(&dir, user_config))
        });
        let config = look_up.await?;
        let rules = config.as_ref().map(|config| config.rules.clone());
        let rules = rules.unwrap_or(IgnoreRules(Vec::new()));
        #[cfg(not(test))]
        let ignore = Ignore::Rules(rules);
        #[cfg(test)]
        let ignore = sync_gate.clone().add_to(rules);
        let directory_fds = self.environment.directory_fds.clone();
        let library = LocalWatchy::with_options(Options { directory_fds });
        let watched = library.watch_with(path, WatchOptions { ignore }).await;
        let watched = watched.map_err(|error| {
            let (reason, errno) =
                if let LibraryError::CantWatch { reason, error, .. } = error {
                    (reason, error)
                } else {
                    (error.to_string(), None)
                };
            let reason = format!("opendir({}) -> {reason}", path.display());
            WatchError { errno, ..WatchError::refused(reason) }
        })?;
        let config = config?;
        let watched_path = plain_path(watched.path());
        if watched_path != path {
            return Err(WatchError::refused(format!(
                "{} was replaced with a symlink to {} just now. Try again",
                path.display(),
                watched_path.display()
            )));
        }
        let dir = path.to_owned();
        let case = self.look_up(move || default_case(&dir)).await;
        Root::create(
            watched,
            self.daemon_started,
            config,
            case,
            self.clone(),
            self.environment.limits.failing_sync,
            #[cfg(test)]
            sync_gate,
        )
        .map_err(WatchError::from)
    }

    // <llm-prose>
    /// Finds and resolves the project containing `requested`.
    ///
    /// Between finding and resolving it, the config can change or another client can
    /// watch the project with different rules, so we recheck the watch's rules.
    // </llm-prose>
    pub async fn resolve_project(
        &self,
        requested: &Path,
        if_not_watched: IfNotWatched,
    ) -> Result<Project, CommandError> {
        let resolved = self.canonicalize(requested).await.map_err(|error| {
            CommandError::validation(format!(
                "resolve_projpath: realpath({}) -> {error}",
                requested.display()
            ))
        })?;
        let mut ignoring = BTreeSet::new();
        let root = loop {
            let found = self.find_project(requested, &resolved, &mut ignoring).await?;
            let path = match found {
                FoundProject::Watched(root) => break root,
                FoundProject::NotWatched(path) => path,
            };
            let root = self.resolve(&path, if_not_watched).await?;
            let below = relative_path(&path, &resolved)?;
            if below.is_root() || !root.config().ignores(&below) {
                break root;
            }
            ignoring.insert(path);
        };
        let relative_path = resolved.strip_prefix(root.path());
        let relative_path = relative_path.expect("the project is above it").to_owned();
        Ok(Project { root, relative_path })
    }

    // <llm-prose>
    /// Returns a watch above `requested` if one already reports its contents, or resolves
    /// `requested` otherwise.
    // </llm-prose>
    pub async fn resolve_unless_covered(
        &self,
        requested: &Path,
        if_not_watched: IfNotWatched,
    ) -> Result<Resolved, CommandError> {
        let resolved = self.canonicalize(requested).await.map_err(|error| {
            CommandError::validation(format!(
                "can't open {}: {error}",
                requested.display()
            ))
        })?;
        let mut innermost_first = self.paths().await?;
        innermost_first.reverse();
        let mut ignoring = BTreeSet::new();
        match self.find_covering(innermost_first, &resolved, &mut ignoring).await? {
            Some(root) => Ok(Resolved { root, is_new: false }),
            None => self.resolve_or_watch(&resolved, if_not_watched).await,
        }
    }

    async fn find_project(
        &self,
        requested: &Path,
        resolved: &Path,
        ignoring: &mut BTreeSet<PathBuf>,
    ) -> Result<FoundProject, CommandError> {
        let outermost_first = self.paths().await?;
        let covering = self.find_covering(outermost_first, resolved, ignoring);
        if let Some(root) = covering.await? {
            return Ok(FoundProject::Watched(root));
        }
        let config = self.environment.config.clone();
        let requested = requested.to_owned();
        let resolved = resolved.to_owned();
        let ignoring = ignoring.clone();
        let marked =
            self.look_up(move || find_marked(&config, &requested, resolved, &ignoring));
        marked.await.map(FoundProject::NotWatched)
    }

    async fn find_covering(
        &self,
        watches: Vec<PathBuf>,
        path: &Path,
        ignoring: &mut BTreeSet<PathBuf>,
    ) -> Result<Option<RootInUse>, CommandError> {
        for watch in watches {
            if !path.starts_with(&watch) || ignoring.contains(&watch) {
                continue;
            }
            let Some(root) = self.find(&watch).await? else { continue };
            if !root.config().ignores(&relative_path(&watch, path)?) {
                return Ok(Some(root));
            }
            ignoring.insert(watch);
        }
        Ok(None)
    }

    // <llm-prose>
    /// Caps concurrent blocking jobs at `Limits::lookups`, keeping each permit until its
    /// job finishes even if nobody is waiting for it anymore.
    ///
    /// Use this for work a client can start repeatedly. A root's own jobs must not use
    /// it, or they could block behind another file system.
    // </llm-prose>
    pub async fn look_up<T, F>(&self, run: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let permit = self.lookups.clone().acquire_owned().await;
        let permit = permit.expect("the semaphore is never closed");
        blocking(move || {
            let _permit = permit;
            run()
        })
        .await
    }

    pub async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        let path = path.to_owned();
        self.look_up(move || system::canonicalize(&path)).await
    }

    // <llm-prose>
    /// Ends a watch that can't continue and logs any triggers lost with it. When a client
    /// deletes a watch, use `forget_watch` instead.
    ///
    /// Returns false and does nothing if the watch has already ended.
    // </llm-prose>
    pub async fn end_watch<E: Into<WatchEnd>>(
        &self,
        root: &Root,
        end: E,
    ) -> Result<bool, DaemonExiting> {
        let watch = root.key();
        let end = end.into();
        let has_ended = self.ask(|reply| Message::EndWatch { watch, end, reply }).await?;
        if has_ended {
            self.wait_for_library(root.closed()).await;
        }
        Ok(has_ended)
    }

    // <llm-prose>
    /// The root's own task uses this to end its watch without waiting.
    // </llm-prose>
    pub fn request_end(&self, root: &Root, end: WatchEnd) {
        let watch = root.key();
        let (reply, _) = oneshot::channel();
        let _ = self.messages.send(Message::EndWatch { watch, end, reply });
    }

    // <llm-prose>
    /// This doesn't wait for the library's watch to end, because the root's own task
    /// calls it.
    // </llm-prose>
    pub async fn end_if_idle(
        &self,
        root: &Root,
        subscribers: Subscribers,
        now: Instant,
        reason: &str,
    ) -> IdleAnswer {
        let watch = root.key();
        let reason = reason.to_owned();
        let answer = self.ask(|reply| Message::EndIfIdle {
            watch,
            subscribers,
            now,
            reason,
            reply,
        });
        answer.await.unwrap_or(IdleAnswer::AskAgain(None))
    }

    pub async fn end_all(&self, reason: &str) -> Result<Vec<PathBuf>, DaemonExiting> {
        let reason = reason.to_owned();
        self.delete(|reply| Message::EndAll { reason, reply }).await
    }

    // <llm-prose>
    /// We try `path` as given before canonicalizing to avoid touching the file system.
    /// That way, it still works when a watch is still restoring because its file system
    /// is stuck.
    // </llm-prose>
    pub async fn forget_watch(
        &self,
        path: &Path,
        reason: &str,
    ) -> Result<Option<PathBuf>, DaemonExiting> {
        let forget = async |path: &Path| {
            let path = path.to_owned();
            let reason = reason.to_owned();
            let deleted = self.delete(|reply| Message::Forget { path, reason, reply });
            Ok(deleted.await?.into_iter().next())
        };
        if let Some(deleted) = forget(path).await? {
            return Ok(Some(deleted));
        }
        match self.canonicalize(path).await {
            Ok(resolved) => forget(&resolved).await,
            Err(_) => Ok(None),
        }
    }

    // <llm-prose>
    /// Waiting lets a client unmount the file system after `watch-del`. Because the
    /// watches are already deleted, we give up after a timeout rather than letting a
    /// stuck crawl delay the answer.
    // </llm-prose>
    async fn wait_for_library<F: Future<Output = ()>>(&self, ended: F) {
        if timeout(self.environment.limits.unwatch, ended).await.is_err() {
            warn!(
                "a watch is deleted, but its last sync is still running. It goes on in the \
                 background"
            );
        }
    }

    async fn delete<F>(&self, message: F) -> Result<Vec<PathBuf>, DaemonExiting>
    where
        F: FnOnce(Reply<EndedWatches>) -> Message,
    {
        let EndedWatches { paths, roots } = self.ask(message).await?;
        let all = async {
            for root in roots {
                root.closed().await;
            }
        };
        self.wait_for_library(all).await;
        Ok(paths)
    }

    // <llm-prose>
    /// When replacing a trigger, the new trigger doesn't start until the old command
    /// ends, and this returns once it has. If the old command can't be stopped, this
    /// returns an error, but the new trigger is still defined.
    // </llm-prose>
    pub async fn set_trigger(
        &self,
        root: &Root,
        spec: TriggerSpec,
    ) -> Result<Disposition, CommandError> {
        let watch = root.key();
        let spec = Box::new(spec);
        self.ask(|reply| Message::SetTrigger { watch, spec, reply }).await?
    }

    // <llm-prose>
    /// Returns false if no trigger has this name or if the watch has ended. If the
    /// trigger's command can't be stopped, this returns an error, though the trigger is
    /// still deleted.
    // </llm-prose>
    pub async fn remove_trigger(
        &self,
        root: &Root,
        name: &TriggerName,
    ) -> Result<bool, CommandError> {
        let watch = root.key();
        let name = name.clone();
        let removed = self.ask(|reply| Message::RemoveTrigger { watch, name, reply });
        removed.await?
    }

    pub async fn trigger_definitions(
        &self,
        root: &Root,
    ) -> Result<Vec<TriggerDefinition>, DaemonExiting> {
        let watch = root.key();
        self.ask(|reply| Message::TriggerDefinitions { watch, reply }).await
    }

    // <llm-prose>
    /// The daemon calls this before serving clients. It doesn't wait for watches to
    /// finish restoring, because one on a dead network file system can take forever.
    // </llm-prose>
    pub async fn load(&self, file: ReadStateFile) {
        let (file, watches) = blocking(move || file.into_watches()).await;
        let _ = self.ask(|reply| Message::Loaded { file, watches, reply }).await;
    }

    async fn restore(&self, path: PathBuf) -> Restored {
        let saved = path.clone();
        if let Some(rejected) = blocking(move || Restored::reject(&saved)).await {
            return rejected;
        }
        let opened = self.open(
            &path,
            #[cfg(test)]
            Arc::default(),
        );
        match opened.await {
            Ok(actor) => Restored::Opened(Box::new(actor)),
            Err(error) => Restored::Failed(error),
        }
    }

    pub async fn retry_save(&self) {
        let _ = self.ask(|reply| Message::RetrySave { reply }).await;
    }

    // <llm-prose>
    /// We wait before telling a client that a directory is watched so a daemon crash
    /// can't still lose it, even if another client just added the watch.
    // </llm-prose>
    pub async fn wait_for_save(&self) -> Result<(), DaemonExiting> {
        self.ask(|reply| Message::WaitForSave { reply }).await
    }

    pub fn add_save_warning(&self, response: &mut Object) {
        let problem = self.save_problem.borrow();
        add_warning(response, problem.as_ref().map(SaveProblem::warning));
    }

    // <llm-prose>
    /// We cap this at half of `Limits::close` so the client receives this answer before
    /// the daemon disconnects clients after `close`.
    // </llm-prose>
    pub async fn save_before_exit(&self) -> Option<String> {
        let limit = self.environment.limits.close / 2;
        if timeout(limit, self.retry_save()).await.is_err() {
            return Some(SAVE_IS_SLOW.to_owned());
        }
        self.save_problem.borrow().as_ref().map(SaveProblem::warning_at_exit)
    }

    // <llm-prose>
    /// Stops the daemon only if all watches and triggers are saved for the next daemon,
    /// and otherwise returns an error while leaving the daemon running.
    ///
    /// The registry's task sends `stop` itself and rejects further changes afterward, so
    /// no change can arrive between the last save and shutdown.
    // </llm-prose>
    pub async fn stop_once_saved(&self, stop: StopRequest) -> Result<(), CommandError> {
        let (reply, mut decision) = oneshot::channel();
        let message = Message::StopOnceSaved(StopOnceSaved { stop, reply });
        self.messages.send(message).map_err(|_| DaemonExiting)?;
        let decided = timeout(self.environment.limits.unwatch, &mut decision).await;
        let decided = match decided {
            Ok(decided) => decided.map_err(|_| DaemonExiting)?,
            Err(_) => {
                // <llm-prose>
                // Closing `decision` makes the registry keep running if it hasn't decided
                // yet, and `try_recv` catches a decision that just arrived.
                // </llm-prose>
                decision.close();
                decision.try_recv().unwrap_or_else(|_| Err(NOT_SAVED_YET.to_owned()))
            }
        };
        decided.map_err(CommandError::failed)
    }

    pub async fn shut_down(&self) {
        let _ = self.ask(|reply| Message::ShutDown { reply }).await;
    }

    // <llm-prose>
    /// This fails only when the daemon is exiting. Clients must hear about it, because
    /// either the answer is unknown or their change was refused.
    // </llm-prose>
    async fn ask<T, F>(&self, message: F) -> Result<T, DaemonExiting>
    where
        F: FnOnce(Reply<T>) -> Message,
    {
        ask(&self.messages, message).await.ok_or(DaemonExiting)
    }

    #[cfg(test)]
    async fn inspect<T, F>(&self, run: F) -> T
    where
        T: Send + 'static,
        F: FnOnce(&mut RegistryActor) -> T + Send + 'static,
    {
        let result = self.ask(|reply| {
            Message::Inspect(Inspect(Box::new(move |actor| {
                let _ = reply.send(run(actor));
            })))
        });
        result.await.expect("the registry hasn't been shut down")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("the daemon is exiting")]
pub struct DaemonExiting;

impl From<DaemonExiting> for CommandError {
    fn from(error: DaemonExiting) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<DaemonExiting> for WatchError {
    fn from(error: DaemonExiting) -> Self {
        CommandError::from(error).into()
    }
}

// <llm-prose>
/// Tests create a FIFO with this name to make a root block.
// </llm-prose>
#[cfg(feature = "testing")]
fn wait_while_stuck(root: &Path) {
    let _ = std::fs::read(root.join(".watchy-test-stuck"));
}

const SAVE_IS_SLOW: &str = "Saving the watches and triggers takes long. The daemon stops anyway. \
                            If it can't finish within a few seconds, the latest changes to them \
                            are lost";
const NOT_SAVED_YET: &str = "Saving the watches and triggers takes long, and the latest changes to \
                             them aren't saved yet";
const PROJECT_FILES: [&str; 5] = [".watchmanconfig", ".hg", ".git", ".jj", ".svn"];

fn check_allowed(config: &UserConfig, path: &Path) -> Result<(), CommandError> {
    if path.join("README_EDEN.txt").exists() {
        return Err(CommandError::RootResolve(format!(
            "{} appears to be an offline EdenFS mount. Try running `eden doctor` to \
             bring it back online and then retry your watch",
            path.display()
        )));
    }
    if let Some(names) = &config.only_watch_directories_with
        && !names.iter().any(|name| path.join(name).symlink_metadata().is_ok())
    {
        let subject = format!("{} has", path.display());
        return Err(CommandError::RootResolve(config.refusal(&subject)));
    }
    Ok(())
}

fn find_marked(
    config: &Arc<UserConfig>,
    requested: &Path,
    resolved: PathBuf,
    ignoring: &BTreeSet<PathBuf>,
) -> Result<PathBuf, CommandError> {
    // <llm-prose>
    // Like Watchman, we check all ancestors for each name before trying the next, so an
    // outer `.watchmanconfig` beats a closer `.git` unless `only-watch-directories-with`
    // orders them differently.
    // </llm-prose>
    let only = config.only_watch_directories_with.as_ref();
    let default = PROJECT_FILES.map(str::to_owned);
    let mut is_ignored = false;
    for name in only.map_or(&default[..], Vec::as_slice) {
        let marked = resolved
            .ancestors()
            .filter(|dir| dir.parent().is_some() && dir.join(name).exists());
        for root in marked {
            let opt_out = root.join(".nowatchman");
            if opt_out.exists() {
                return Err(CommandError::validation(format!(
                    "resolve_projpath: the repository is configured to not enable \
                     watchman. Found .nowatchman at {}",
                    opt_out.display()
                )));
            }
            let relative = relative_path(root, &resolved)?;
            let config = RootConfig::load(root, config.clone());
            if !ignoring.contains(root)
                && !config.is_ok_and(|config| config.ignores(&relative))
            {
                return Ok(root.to_owned());
            }
            is_ignored = true;
        }
    }
    if only.is_some() && !is_ignored {
        let subject =
            format!("{} and the directories above it have", requested.display());
        return Err(CommandError::validation(config.refusal(&subject)));
    }
    Ok(resolved)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchKey {
    pub path: PathBuf,
    pub era: Era,
}

// <llm-prose>
/// Holding this guard keeps the watch from ending as idle, so a command must hold it for
/// as long as it uses the root.
// </llm-prose>
#[derive(Debug)]
pub struct RootInUse(Arc<Root>);

impl Deref for RootInUse {
    type Target = Arc<Root>;

    fn deref(&self) -> &Arc<Root> {
        &self.0
    }
}

impl Drop for RootInUse {
    fn drop(&mut self) {
        let ended = Message::CommandEnded { watch: self.0.key() };
        let _ = self.0.registry().messages.send(ended);
    }
}

// <llm-prose>
/// This holds only a weak reference to the root, so a slow caller iterating the list
/// doesn't keep ended roots alive.
// </llm-prose>
#[derive(Debug)]
pub struct ListedRoot {
    pub path: PathBuf,
    pub triggers: Vec<ListedTrigger>,
    state: ListedState,
}

impl ListedRoot {
    pub fn is_restoring(&self) -> bool {
        match self.state {
            ListedState::Restoring => true,
            ListedState::Watched(_) => false,
        }
    }

    pub fn root(&self) -> Option<Arc<Root>> {
        match &self.state {
            ListedState::Watched(root) => root.upgrade(),
            ListedState::Restoring => None,
        }
    }
}

#[derive(Debug)]
enum ListedState {
    Watched(Weak<Root>),
    Restoring,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfNotWatched {
    Watch,
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    // <llm-prose>
    /// We leave an identical trigger alone because replacing it would rerun its command
    /// on all matching files.
    // </llm-prose>
    AlreadyDefined,
    Created,
    Replaced,
}

#[derive(Debug)]
pub struct Resolved {
    pub root: RootInUse,
    // <llm-prose>
    /// When several callers race to watch the same directory, this is true only for the
    /// one whose watch the registry kept.
    // </llm-prose>
    pub is_new: bool,
}

// <llm-prose>
/// We use an existing watch even if it ends right after. Only an unwatched project can
/// start a new watch.
// </llm-prose>
enum FoundProject {
    Watched(RootInUse),
    NotWatched(PathBuf),
}

#[derive(Debug)]
pub struct Project {
    pub root: RootInUse,
    pub relative_path: PathBuf,
}

// <llm-prose>
/// Defaulting to case-sensitive on error matches Watchman, and we still watch the
/// directory because queries can set `case_sensitive` themselves.
// </llm-prose>
fn default_case(root: &Path) -> CaseSensitivity {
    CaseSensitivity::of_volume(root).unwrap_or_else(|error| {
        warn!(
            "queries for {} are case-sensitive by default, because it isn't known whether \
             its volume ignores case: {error}",
            root.display()
        );
        CaseSensitivity::Sensitive
    })
}

#[cfg(test)]
pub(crate) mod testing;

#[cfg(all(test, target_os = "linux"))]
mod tests;
