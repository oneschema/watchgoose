// SPDX-License-Identifier: MPL-2.0

use crate::{error::Error, files::FileHandle, path_state::PathState, running::Running};
use std::{fs::File, io, path::Path, time::Duration};
use watchgoose_core::file_watch::{
    FileChange, FileClock, Notice, Observation, TargetState,
};

// <llm-prose>
/// A handle for watching a single path, returned by [`Gander::watch_file`].
///
/// It reports what you would see if you opened the path now, so it follows symlinks and
/// notices when a program saves a file by renaming a replacement into place.
///
/// Clones share the same watch, which ends once all clones and their subscriptions are
/// dropped.
///
/// [`Gander::watch_file`]: crate::Gander::watch_file
// </llm-prose>
#[derive(Clone, Debug)]
pub struct WatchedFile(pub(crate) FileHandle);

impl WatchedFile {
    // <llm-prose>
    /// Returns the absolute path being watched, without resolving symlinks.
    // </llm-prose>
    pub fn path(&self) -> &Path {
        self.0.path()
    }

    // <llm-prose>
    /// Looks at the path and returns what is currently there.
    ///
    /// The result's `change` is always [`Initial`], so use [`since`] or [`subscribe`] to
    /// detect changes. Because this doesn't rely on events, the result is still right
    /// even if events were lost, though on a network file system it can be a few seconds
    /// old.
    ///
    /// If a network file system's server is gone, this call and later queries for this
    /// file can wait indefinitely.
    ///
    /// [`Initial`]: crate::FileChange::Initial
    /// [`since`]: WatchedFile::since
    /// [`subscribe`]: WatchedFile::subscribe
    // </llm-prose>
    pub async fn query(&self) -> Result<FileObservation, Error> {
        self.0.query(None).await.map(FileObservation::new)
    }

    // <llm-prose>
    /// Looks at the path like [`query`](Self::query), and reports in `change` whether it
    /// changed since an earlier result's `clock`. It can wait indefinitely in the same
    /// case.
    // </llm-prose>
    pub async fn since(&self, clock: FileClock) -> Result<FileObservation, Error> {
        self.0.query(Some(clock)).await.map(FileObservation::new)
    }

    #[doc(hidden)]
    pub async fn next_after(
        &self,
        after: FileClock,
        settle: Duration,
    ) -> Result<FileObservation, Error> {
        self.0.next(after, settle).await.map(FileObservation::new)
    }

    // <llm-prose>
    /// Subscribes to changes at this path.
    ///
    /// The first result reports what is at the path now, and each later result arrives
    /// after a change once nothing else changes for `settle`. Many programs save in
    /// several steps, so `settle` batches them into one result. A `settle` below 100
    /// milliseconds can still take 100 milliseconds.
    ///
    /// A continuously written file never settles, so you get no more results until
    /// writing stops. For a file like a log, pass a `settle` of zero to get up to ten
    /// results per second.
    // </llm-prose>
    pub fn subscribe(&self, settle: Duration) -> FileSubscription {
        FileSubscription {
            file: self.clone(),
            settle,
            last: None,
            running: Running::default(),
        }
    }
}

// <llm-prose>
/// A subscription returned by [`WatchedFile::subscribe`]. Call [`next`](Self::next) to
/// wait for each result.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct FileSubscription {
    file: WatchedFile,
    settle: Duration,
    last: Option<FileClock>,
    running: Running<FileObservation>,
}

impl FileSubscription {
    // <llm-prose>
    /// Waits for the next result.
    ///
    /// If the file changes between a result and when you open it, another result usually
    /// follows. However, if a symlink in the middle of the path is switched and switched
    /// back before the next check of the file, you can open a different file where
    /// [`FileObservation::matches_file`] returns `false` and no other result follows.
    ///
    /// Dropping this future, for example in a `select!` loop, loses no changes and
    /// doesn't restart `settle`. The wait keeps running in the background until you drop
    /// the subscription, so calling `next` again much later can return an older result,
    /// followed by another if the file changed since.
    ///
    /// If a network file system's server is gone, this waits for as long as the file
    /// system doesn't answer, so use `tokio::time::timeout` if you can't wait.
    ///
    /// The only possible errors are [`Error::GanderStopped`] and [`Error::WatchEnded`]
    /// with [`EndReason::Crashed`]. Every later call will fail as well, so don't call
    /// `next` again after an error.
    ///
    /// [`EndReason::Crashed`]: crate::EndReason::Crashed
    /// [`Error::WatchEnded`]: crate::Error::WatchEnded
    /// [`Error::GanderStopped`]: crate::Error::GanderStopped
    // </llm-prose>
    pub async fn next(&mut self) -> Result<FileObservation, Error> {
        let Self { file, settle, last, running } = self;
        let (after, settle) = (*last, *settle);
        let start = || {
            let file = file.clone();
            async move {
                match after {
                    Some(after) => file.next_after(after, settle).await,
                    None => file.query().await,
                }
            }
        };
        let seen = file.0.unless_ended(running.get(file.0.runtime(), start)).await?;
        *last = Some(seen.clock);
        Ok(seen)
    }
}

// <llm-prose>
/// The state found at a watched path when gander looked.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileObservation {
    // <llm-prose>
    /// A clock marking this result, for passing to [`WatchedFile::since`].
    // </llm-prose>
    pub clock: FileClock,
    // <llm-prose>
    /// What gander found at the path: a target, that nothing is there, or that gander
    /// couldn't find out.
    // </llm-prose>
    pub state: TargetState,
    // <llm-prose>
    /// Whether the path changed. This is always [`Initial`] for [`WatchedFile::query`].
    ///
    /// [`Initial`]: crate::FileChange::Initial
    // </llm-prose>
    pub change: FileChange,
    // <llm-prose>
    /// Which changes normally wake a subscription, and which can take until the next
    /// check of the file.
    ///
    /// Even with [`EventDriven`], a change to a directory earlier in the path can wait
    /// until that check. Call [`WatchedFile::query`] when you need an up-to-date result,
    /// for example when the user switches to your window.
    ///
    /// This reflects the state as of this result. If it changes later, you learn about it
    /// only when the file next changes.
    ///
    /// [`EventDriven`]: crate::Notice::EventDriven
    // </llm-prose>
    pub notice: Notice,
    // <llm-prose>
    /// True if gander may have missed a change since the clock passed to
    /// [`WatchedFile::since`] or since the subscription's previous result. Compare the
    /// file's contents before overwriting it.
    // </llm-prose>
    pub may_have_missed: bool,
}

impl FileObservation {
    fn new(observation: Observation) -> Self {
        let Observation { clock, state, change, notice, may_have_missed } = observation;
        Self { clock, state, change, notice, may_have_missed }
    }

    // <llm-prose>
    /// Returns `true` if `file` is the same file with the same metadata as this result.
    /// Call this after opening the path, because it can change after gander looks.
    // </llm-prose>
    pub fn matches_file(&self, file: &File) -> io::Result<bool> {
        match self.state {
            TargetState::Present { stat } => PathState::Known { stat }.matches_file(file),
            TargetState::Missing | TargetState::Unknown { .. } => Ok(false),
        }
    }
}
