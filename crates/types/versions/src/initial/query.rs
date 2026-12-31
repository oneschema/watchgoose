// SPDX-License-Identifier: MPL-2.0

use super::{
    error::SystemError,
    native_stat::NativeStat,
    paths::PathBytes,
    request::WatchId,
    root_status::{LossReason, UnreadablePath},
    stat::FileKind,
    uncovered::UncoveredReason,
    units::{Nanos, Unsigned},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Search {
    pub query: Query,
    pub doubts: Doubts,
}

// <llm-prose>
/// Whether to include files that are recorded as changed only because their timestamps
/// are too recent to rule out another write. Subscriptions leave them out and hear about
/// them after the next background check.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Doubts {
    Include,
    LeaveOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Query {
    pub since: Option<Clock>,
    pub sync: SyncMode,
    pub max_age: Option<Nanos>,
    pub filter: Filter,
    pub on_fresh: OnFresh,
    pub timeout: Option<Nanos>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Clock {
    pub watch: WatchId,
    pub tick: Unsigned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    Normal,
    Events,
    Crawl,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnFresh {
    ListFiles,
    OmitFiles,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    Everything,
    AllOf(Vec<Filter>),
    AnyOf(Vec<Filter>),
    Not(Box<Filter>),
    Kind(FileKind),
    Below(PathBytes),
    Glob(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryResult {
    pub clock: Clock,
    pub changes: Changes,
    pub has_unnamed_root_changes: bool,
    pub uncovered: Vec<UncoveredCount>,
    pub unreadable: Vec<UnreadablePath>,
    pub crawl: Option<CrawlReason>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub events_lost_since: Option<Unsigned>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Changes {
    Fresh(Vec<FileState>),
    FreshWithoutFiles,
    Delta(Delta),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delta {
    pub changed: Vec<FileState>,
    pub removed: Vec<RemovedPath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileState {
    pub path: PathBytes,
    pub state: ReportedState,
    // <llm-prose>
    // `created` and `changed` are ticks from the watch named in the result's `clock`.
    // </llm-prose>
    pub created: Unsigned,
    pub changed: Unsigned,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportedState {
    Known(NativeStat),
    UnreadableDir(UnreadableDir),
    Unknown(SystemError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnreadableDir {
    pub stat: NativeStat,
    pub error: SystemError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemovedPath {
    pub path: PathBytes,
    pub reason: RemovalReason,
    pub created: Unsigned,
    pub changed: Unsigned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemovalReason {
    Gone(LastKnown),
    Unreachable(LastKnown),
    Filtered(NativeStat),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastKnown {
    pub stat: Option<NativeStat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UncoveredCount {
    pub reason: UncoveredReason,
    pub count: Unsigned,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CrawlReason {
    FirstSync,
    Requested,
    EventsLost(LossReason),
    RootChanged,
    // <llm-prose>
    /// A reason from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}
