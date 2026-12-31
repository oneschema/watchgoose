// SPDX-License-Identifier: MPL-2.0

use crate::uncovered::Uncovered;

// <llm-prose>
/// A bug that `Engine::set_mistake` plants in the engine to test whether the simulator's
/// tests catch it.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineMistake {
    // <llm-prose>
    /// Nothing below a directory counts as changed after an event for that directory.
    // </llm-prose>
    ReportsOnlyTheTop,
    // <llm-prose>
    /// Deleted paths that may have returned for a while aren't reported again.
    // </llm-prose>
    KeepsOldTombstones,
    // <llm-prose>
    /// A caller gets changes for a clock from before a loss or before the first sync that
    /// succeeded.
    // </llm-prose>
    KeepsHistory,
    // <llm-prose>
    /// When the root can't be read, the next sync doesn't keep this sync's hints or know
    /// that events were lost.
    // </llm-prose>
    ForgetsFailedSync,
    // <llm-prose>
    /// After a loss, files that look the same keep their ticks, even though another file
    /// system may have been mounted.
    // </llm-prose>
    KeepsTicksAfterLoss,
    // <llm-prose>
    /// The view's directory-ID set is built once and isn't rebuilt when the view's
    /// directories change.
    // </llm-prose>
    KeepsDirIds,
    IgnoresListedIds,
    // <llm-prose>
    /// A hint for an unlisted name isn't resolved to the file's real names.
    // </llm-prose>
    IgnoresUnlistedNames,
    // <llm-prose>
    /// A changed file that the platform names by ID isn't looked at. Only its directory
    /// is listed.
    // </llm-prose>
    RecordsOnlyList,
    // <llm-prose>
    /// After the platform loses track of changes, every directory is listed without
    /// looking at its files.
    // </llm-prose>
    ListsAfterLoss,
    // <llm-prose>
    /// When a listing includes no file IDs, changed files the platform named in that
    /// directory aren't looked at.
    // </llm-prose>
    NeedsListedIds,
    // <llm-prose>
    /// A directory with more changed files than the platform names is only listed.
    // </llm-prose>
    ListsManyFiles,
    // <llm-prose>
    /// A directory that the platform names as changed isn't looked at.
    // </llm-prose>
    RecordsSkipDirs,
    // <llm-prose>
    /// Only the low half of a listing's file ID is compared with the view's.
    // </llm-prose>
    ComparesHalfIds,
    // <llm-prose>
    /// Only one of the directories the platform reported as changed gets a hint.
    // </llm-prose>
    HintsOneChangedDir,
    // <llm-prose>
    /// On illumos, a directory counts as covered once a stat settles its association,
    /// even though it hasn't been listed since.
    // </llm-prose>
    CoversUnlistedDirs,
    KeepsDoubts,
    // <llm-prose>
    /// A `Normal` sync leaves paths uncovered for this reason to the next background
    /// check.
    // </llm-prose>
    SkipsUncovered(Uncovered),
    IgnoresUnopenedDirs,
    SkipsRequestedCrawl,
    FailsForAnyPath,
    // <llm-prose>
    /// If a file can't be read, its directory counts as unreadable instead.
    // </llm-prose>
    BlamesDirectory,
    DropsHintsEarly,
}
