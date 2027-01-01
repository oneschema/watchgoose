// SPDX-License-Identifier: MPL-2.0

use super::{Root, Snapshot, TimeLimit, actor::Reply};
use crate::{caller::Caller, error::CommandError, heap, runtime::blocking};
use gander::mailbox::Inbox;
use std::sync::Arc;
use tokio::{
    select,
    sync::{OwnedSemaphorePermit, oneshot},
};
use tracing::warn;
use watchgoose_scm::{CommitId, Comparer, Comparison, Repository, Revision, ScmError};

impl Root {
    pub(super) async fn find_merge_base(
        &self,
        with: &Revision,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<BaseCommit, CommandError> {
        let find = async {
            let Some(repository) = Repository::find(&self.watched).await? else {
                return Ok(None);
            };
            let commit = repository.merge_base(with).await?;
            Ok(Some(BaseCommit { repository, commit }))
        };
        // <llm-prose>
        // If the watch ends, dropping `find` kills Git or jj.
        // </llm-prose>
        let find = async {
            select! {
                found = find => {
                    found.map_err(|error: ScmError| CommandError::from_scm(&error))
                }
                ended = self.why_it_ended() => Err(CommandError::query_exec(ended)),
            }
        };
        let limit = TimeLimit::or_default(limit);
        let found = limit.run(find, caller).await?.ok_or_else(|| {
            CommandError::source_control(format!(
                "Git or jj didn't find the merge base within {limit}"
            ))
        })?;
        found?.ok_or_else(|| {
            CommandError::source_control("This root does not support SCM-aware queries.")
        })
    }

    // <llm-prose>
    /// Returns `Ok(None)` if the timeout expires.
    // </llm-prose>
    pub(super) async fn compare(
        &self,
        snapshot: Snapshot,
        base: BaseCommit,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<Option<Comparison>, CommandError> {
        let limit = TimeLimit::or_default(limit);
        let (reply, result) = oneshot::channel();
        let compare = async {
            let room = self.comparison_room.clone().acquire_owned().await;
            let room = room.expect("the semaphore is never closed");
            let request = ComparisonRequest { snapshot, base, limit, reply, room };
            let _ = self.comparisons.send(request);
            self.receive(result).await
        };
        let Some(compared) = limit.run(compare, caller).await? else { return Ok(None) };
        compared.map_err(CommandError::query_exec)?.map(Some)
    }
}

#[derive(Clone, Debug)]
pub(super) struct BaseCommit {
    pub(super) repository: Repository,
    pub(super) commit: CommitId,
}

#[derive(Debug)]
pub(super) struct ComparisonRequest {
    pub(super) snapshot: Snapshot,
    pub(super) base: BaseCommit,
    pub(super) limit: TimeLimit,
    pub(super) reply: Reply<Result<Comparison, CommandError>>,
    pub(super) room: OwnedSemaphorePermit,
}

// <llm-prose>
/// Once started, a comparison runs to completion even if its query gives up. Otherwise, a
/// slow first comparison would lose its hashes and the next attempt would be just as
/// slow.
// </llm-prose>
pub(super) async fn run_comparisons(
    root: Arc<Root>,
    mut requests: Inbox<ComparisonRequest>,
) {
    let mut comparer = Comparer::new(&root.watched);
    while let Some(request) = requests.recv().await {
        let ComparisonRequest { snapshot, base, limit, reply, room } = request;
        drop(room);
        // <llm-prose>
        // Starting an unwanted comparison could block every queued one behind it if a
        // file read stalls. We check `limit` too because the caller may not have noticed
        // yet when the timeout expires.
        // </llm-prose>
        if reply.is_closed() || limit.left().is_zero() {
            continue;
        }
        #[cfg(test)]
        {
            let root = root.clone();
            blocking(move || root.run_hook(|hooks| &mut hooks.before_comparison)).await;
        }
        let compare = async {
            let BaseCommit { repository, commit } = &base;
            let comparer =
                comparer.as_mut().map_err(|error| CommandError::from_scm(error))?;
            let compared =
                comparer.compare(snapshot.into_view(), repository, commit).await;
            compared.map_err(|error| CommandError::from_scm(&error))
        };
        let compared = compare.await;
        if let Ok(Comparison { changed_files, .. }) = &compared {
            root.look_again(changed_files.clone()).await;
        }
        let unsent = reply.send(compared).err();
        if let Some(Err(error)) = &unsent {
            warn!(
                "{}: a comparison with a merge base failed after its query had ended: {error}",
                root.path().display()
            );
        }
        // <llm-prose>
        // A comparison frees much more memory than it returns. The freed memory would
        // stay with the process, so `heap::release` returns it to the kernel.
        // </llm-prose>
        blocking(move || {
            drop(unsent);
            heap::release();
        })
        .await;
    }
}
