// SPDX-License-Identifier: MPL-2.0

use super::{
    config::IgnoreRule,
    error::SystemError,
    paths::PathBytes,
    root_status::{CheckStatus, EventProblem, TreeState},
    stat::Stat,
    uncovered::{LookedAtBy, UncoveredReason},
    units::Millis,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PathStatus {
    pub path: PathBytes,
    pub state: PathState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PathState {
    NotWatched,
    // <llm-prose>
    /// The watch for this root path is still being restored.
    // </llm-prose>
    Restoring(PathBytes),
    Ignored(Box<IgnoredPath>),
    Watched(Box<WatchedPath>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IgnoredPath {
    pub root: PathBytes,
    pub rule: IgnoreRule,
    pub on_disk: OnDisk,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchedPath {
    pub root: PathBytes,
    // <llm-prose>
    /// State of the whole root, matching `root-status`. Unless this is `read` with
    /// `lacks_changes` false, `known` can be out of date.
    // </llm-prose>
    pub tree: TreeState,
    pub event_problem: Option<EventProblem>,
    pub on_disk: OnDisk,
    // <llm-prose>
    /// Null until watchgoose reads the tree for the first time.
    // </llm-prose>
    pub known: Option<KnownPath>,
    // <llm-prose>
    /// Set when `path` itself isn't ignored but its contents are, such as `.git/refs` by
    /// default. Changes inside aren't reported.
    // </llm-prose>
    #[serde(deserialize_with = "Option::deserialize")]
    pub ignored_contents: Option<IgnoreRule>,
    pub checks: CheckStatus,
}

// <llm-prose>
/// What watchgoose's view records for a path as of the last sync.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KnownPath {
    pub in_view: InView,
    pub coverage: PathCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InView {
    NeverSeen,
    Present(PresentPath),
    Deleted(DeletedPath),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresentPath {
    pub entry: Entry,
    // <llm-prose>
    /// Minimum time elapsed since watchgoose found the path's latest change. Watchgoose
    /// stores only whole seconds, so the real time can be up to a second more. Null for
    /// the root, or if the system clock moved back since.
    // </llm-prose>
    pub found_ago_ms: Option<Millis>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletedPath {
    // <llm-prose>
    /// Null if watchgoose never recorded the metadata, for example when a file was
    /// created and deleted between two syncs.
    // </llm-prose>
    pub last_known: Option<Stat>,
    pub found_ago_ms: Option<Millis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnDisk {
    Present(DiskEntry),
    Missing,
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiskEntry {
    pub stat: Stat,
    // <llm-prose>
    /// The symlink's target. Null for non-symlinks, when it can't be read, or in JSON
    /// responses when it isn't UTF-8.
    // </llm-prose>
    pub target: Option<PathBytes>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    // <llm-prose>
    /// Any non-directory entry.
    // </llm-prose>
    File(Stat),
    Directory(Directory),
    Unreadable(SystemError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Directory {
    // <llm-prose>
    /// Null for the root, because the daemon's view omits it. When the directory's
    /// contents are ignored, only the kind, creation time, device ID, and file ID are
    /// guaranteed to be up to date.
    // </llm-prose>
    pub stat: Option<Stat>,
    pub contents: DirectoryContents,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryContents {
    // <llm-prose>
    /// Number of non-ignored direct children recorded in the view.
    // </llm-prose>
    Entries(u64),
    // <llm-prose>
    /// This rule keeps watchgoose from looking inside the directory.
    // </llm-prose>
    Ignored(IgnoreRule),
    Unreadable(SystemError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PathCoverage {
    Covered,
    Uncovered(UncoveredPath),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UncoveredPath {
    pub reason: UncoveredReason,
    pub looked_at_by: LookedAtBy,
    // <llm-prose>
    /// The ancestor directory that `reason` applies to, or `null` if `reason` applies to
    /// the path itself.
    // </llm-prose>
    pub directory: Option<PathBytes>,
}
