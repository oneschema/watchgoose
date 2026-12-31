// SPDX-License-Identifier: MPL-2.0

use crate::error::ScmError;
use std::panic::resume_unwind;
use tokio::task::{JoinError, spawn_blocking};

// <llm-prose>
/// In a large repository, loops over all files would hold up other tasks, so we run them
/// here too.
// </llm-prose>
pub(crate) async fn blocking<T, F>(run: F) -> Result<T, ScmError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    output_of(spawn_blocking(run).await)
}

pub(crate) fn output_of<T>(ended: Result<T, JoinError>) -> Result<T, ScmError> {
    ended.map_err(|error| match error.try_into_panic() {
        Ok(panic) => resume_unwind(panic),
        Err(_) => ScmError::Stopped,
    })
}
