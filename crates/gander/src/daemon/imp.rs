// SPDX-License-Identifier: MPL-2.0

use super::{
    exchange::{Daemon, Failure},
    find::find_socket,
    leases::{LeasesHandle, WatchEnd},
    stream::Stream,
};
use crate::{
    clock::WatchId,
    error::Error,
    ignore::IgnoreRules,
    local::LocalGander,
    mounts::{SeenRoot, mount_points_below},
    query::{Query, QueryResult},
    runtime::{Deadline, TimedOut, on_pool, output_of},
    sync::{SyncMode, Synced, Wait, WaitOutcome},
    wire::{BadMessage, Wire},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{runtime::Handle, task::JoinSet};
use watchgoose_core::{path::RelPath, store::Doubts};
use watchgoose_sys::{OpenError, ResolvedRoot};
use watchgoose_types::{
    query::Search,
    request::{RootRequest, WatchRequest, WatchedTree},
    sync::{self, LookAgain, Wait as WaitRequest},
    watch::StartedWatch,
};

// <llm-prose>
// The daemon ends waits on time. This grace period is only for a daemon that stops
// answering.
// </llm-prose>
const WAIT_GRACE: Duration = Duration::from_secs(10);
// <llm-prose>
// The daemon refuses requests above `MAX_REQUEST_LEN`, and 4,096 paths at Linux's
// 4,096-byte limit still fit under it.
// </llm-prose>
const PATHS_PER_REQUEST: usize = 4_096;

#[derive(Clone, Debug)]
pub(crate) struct DaemonGander {
    daemon: Arc<Daemon>,
    leases: LeasesHandle,
    runtime: Handle,
    local: Arc<OnceLock<LocalGander>>,
}

impl DaemonGander {
    pub(crate) async fn connect() -> Result<Self, Error> {
        Self::connect_to(find_socket().await.map_err(Error::CantConnect)?).await
    }

    pub(crate) async fn connect_to(socket: PathBuf) -> Result<Self, Error> {
        Daemon::connect(socket).await.map(Self::new).map_err(Error::CantConnect)
    }

    fn new(daemon: Daemon) -> Self {
        let daemon = Arc::new(daemon);
        let leases = LeasesHandle::spawn(daemon.clone());
        Self { daemon, leases, runtime: Handle::current(), local: Arc::default() }
    }

    pub(crate) fn local(&self) -> &LocalGander {
        self.local.get_or_init(|| {
            let _entered = self.runtime.enter();
            LocalGander::new()
        })
    }

    pub(crate) async fn watch(&self, path: &Path) -> Result<DaemonRoot, Error> {
        let (started, stream) = self.start_root(path).await?;
        let watch = WatchId::from_message(started.target.watch)
            .map_err(|error| Failure::bad_answer(error).about(path, None))?;
        let end = self.leases.add(started.path.clone(), watch, stream).await?;
        Ok(DaemonRoot { gander: self.clone(), started, end })
    }

    // <llm-prose>
    /// A directory can be replaced, or something mounted, between when the daemon
    /// inspects the path and when we do.
    // </llm-prose>
    async fn start_root(&self, path: &Path) -> Result<(StartedRoot, Stream), Error> {
        match self.try_start_root(path).await {
            Err(Error::DaemonSeesSomethingElse { .. }) => self.try_start_root(path).await,
            result => result,
        }
    }

    async fn try_start_root(&self, path: &Path) -> Result<(StartedRoot, Stream), Error> {
        let wanted = path.to_owned();
        let found = on_pool(move || {
            let root = ResolvedRoot::new(&wanted)?;
            let mounts = mount_points_below(root.as_path());
            Ok::<_, OpenError>((root.as_path().to_owned(), mounts))
        });
        let (root, mounts) =
            found.await?.map_err(|error| Error::cant_watch(path, &error))?;
        let mounts = mounts.map_err(|error| Error::cant_watch(path, &error))?;
        let request = WatchRequest {
            path: root.clone().to_message(),
            mounts: mounts.into_iter().map(RelPath::to_message).collect(),
        };
        let (started, stream) = self.request_watch(request, &root).await?;
        let WatchAnswer { target, seen, rules } = started;

        // <llm-prose>
        // Even when `/` matches, the daemon can see different files here, for example if
        // this program is in a sandbox with its own `/tmp`.
        // </llm-prose>
        let differs = {
            let root = root.clone();
            let rules = rules.clone();
            on_pool(move || seen.first_difference(&root, |path| rules.visibility(path)))
                .await?
        };
        if let Some(path) = differs {
            return Err(Error::DaemonSeesSomethingElse { path });
        }
        Ok((StartedRoot { path: root, target, rules }, stream))
    }

    // <llm-prose>
    /// The daemon keeps a root watched at least for as long as a connection that asked
    /// for it is open, and that connection is the _lease_. We open the connection on
    /// `connect_watchgoose`'s runtime because the caller's runtime can shut down before
    /// this `Gander` does.
    // </llm-prose>
    async fn request_watch(
        &self,
        request: WatchRequest,
        path: &Path,
    ) -> Result<(WatchAnswer, Stream), Error> {
        let daemon = self.daemon.clone();
        let mut asking = JoinSet::new();
        asking.spawn_on(
            async move { daemon.ask("watchgoose-watch", request, WatchAnswer::new).await },
            &self.runtime,
        );
        let started = asking.join_next().await.expect("we have just spawned it");
        let started = output_of(started).ok_or(Error::GanderStopped)?;
        started.map_err(|failure| failure.about(path, None))
    }

    pub(crate) async fn roots(&self) -> Result<Vec<PathBuf>, Error> {
        self.leases.paths().await
    }
}

struct WatchAnswer {
    target: WatchedTree,
    seen: SeenRoot,
    rules: Arc<IgnoreRules>,
}

impl WatchAnswer {
    fn new(message: StartedWatch) -> Result<Self, BadMessage> {
        let StartedWatch { target, directory, mounts, ignore_rules } = message;
        Ok(Self {
            target,
            seen: SeenRoot {
                directory: Wire::from_message(directory)?,
                mounts: Wire::from_message(mounts)?,
            },
            rules: Arc::new(IgnoreRules::from_message(ignore_rules)?),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DaemonRoot {
    gander: DaemonGander,
    started: StartedRoot,
    end: WatchEnd,
}

#[derive(Clone, Debug)]
struct StartedRoot {
    path: PathBuf,
    // <llm-prose>
    // This stores the daemon's spelling of the path, which can differ from `path` on
    // Windows.
    // </llm-prose>
    target: WatchedTree,
    rules: Arc<IgnoreRules>,
}

impl DaemonRoot {
    pub(crate) fn path(&self) -> &Path {
        &self.started.path
    }

    pub(crate) fn ignore_rules(&self) -> Option<&IgnoreRules> {
        Some(&self.started.rules)
    }

    pub(crate) async fn unless_ended<T, F>(&self, call: F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        self.end.unless_ended(self.path(), call).await
    }

    pub(crate) async fn query_with(
        &self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        query.filter.check_depth()?;
        let deadline = Deadline::new(query.timeout);
        let search = Search { query: query.to_message(), doubts: doubts.to_message() };
        self.ask("watchgoose-query", search, deadline).await
    }

    pub(crate) async fn sync(
        &self,
        mode: SyncMode,
        timeout: Option<Duration>,
    ) -> Result<Synced, Error> {
        let sync = sync::Sync { mode: mode.to_message(), timeout: timeout.to_message() };
        self.ask("watchgoose-sync", sync, Deadline::new(timeout)).await
    }

    pub(crate) async fn wait(&self, wait: Wait) -> Result<WaitOutcome, Error> {
        let Wait { after, settle, timeout } = wait;
        let request = WaitRequest {
            after: after.to_message(),
            settle: settle.to_message(),
            timeout: timeout.to_message(),
        };
        let deadline = Deadline::with_grace(timeout, WAIT_GRACE);
        self.ask("watchgoose-wait", request, deadline).await
    }

    pub(crate) async fn look_again(&self, paths: Vec<RelPath>) -> Result<(), Error> {
        let ask = async {
            for paths in paths.chunks(PATHS_PER_REQUEST) {
                let look = LookAgain { paths: paths.to_vec().to_message() };
                self.ask::<_, ()>("watchgoose-look-again", look, Deadline::new(None))
                    .await?;
            }
            Ok(())
        };
        self.unless_ended(ask).await
    }

    async fn ask<Q, T>(
        &self,
        command: &str,
        question: Q,
        deadline: Deadline,
    ) -> Result<T, Error>
    where
        Q: Serialize,
        T: Wire<Message: DeserializeOwned> + Send + 'static,
    {
        let StartedRoot { path, target, rules: _ } = &self.started;
        let request = RootRequest { target: target.clone(), question };
        let asked = self.gander.daemon.ask(command, request, T::from_message);
        let answer = deadline.limit(self.end.answer(path, deadline.timeout, asked));
        let in_time = async {
            answer.await.unwrap_or_else(|TimedOut(timeout)| {
                Err(Error::TimedOut { root: path.clone(), timeout })
            })
        };
        self.unless_ended(in_time).await
    }
}
