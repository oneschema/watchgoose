// SPDX-License-Identifier: MPL-2.0

use super::{
    config::RootConfig,
    error::SystemError,
    limits::Limit,
    paths::PathBytes,
    uncovered::UncoveredGroup,
    units::{Micros, Millis, ProcessId},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RootStatus {
    pub path: PathBytes,
    pub state: RootState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootState {
    // <llm-prose>
    /// The path isn't a watched root or inside one.
    // </llm-prose>
    NotWatched,
    Restoring,
    Watched(Box<WatchedRoot>),
    Ended(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchedRoot {
    pub tree: TreeState,
    pub watched_for_ms: Millis,
    pub size: TreeSize,
    pub events: EventStatus,
    pub queries: QueryStatus,
    pub checks: CheckStatus,
    pub uncovered: Vec<UncoveredGroup>,
    pub unreadable: UnreadablePaths,
    pub subscriptions: Vec<Subscription>,
    pub triggers: Vec<Trigger>,
    pub states: Vec<AssertedState>,
    pub config: RootConfig,
    pub limits: Vec<Limit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TreeState {
    FirstRead(FirstRead),
    Read(ReadTree),
    Failing(FailingTree),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FirstRead {
    pub running_for_ms: Option<Millis>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadTree {
    pub sync_running_for_ms: Option<Millis>,
    // <llm-prose>
    /// This is true if watchgoose hasn't crawled since events were lost.
    // </llm-prose>
    pub lacks_changes: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FailingTree {
    pub error: SystemError,
    // <llm-prose>
    /// This is null if no sync has failed yet and only the status command found that the
    /// root can't be opened.
    // </llm-prose>
    pub failing_for_ms: Option<Millis>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TreeSize {
    pub files: u64,
    pub directories: u64,
    pub deleted: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventStatus {
    pub source: EventSource,
    // <llm-prose>
    /// The number of files and directories registered with the kernel, for example as
    /// inotify watches.
    // </llm-prose>
    pub registered: u64,
    pub received: u64,
    pub losses: Option<EventLosses>,
    pub problem: Option<EventProblem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    Inotify,
    FsEvents,
    EventPorts,
    ReadDirectoryChanges,
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventLosses {
    pub count: u64,
    pub last_ago_ms: Millis,
    pub last_reason: LossReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LossReason {
    TooManyEvents,
    TimedOut,
    LossUnknown(SystemError),
    SystemCall(SystemError),
    OutOfMemory,
    EventsDropped,
    TooManyPaths,
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventProblem {
    ReadsWholeTree(WholeTreeReads),
    JournalUnusable(SystemError),
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WholeTreeReads {
    pub reason: LossReason,
    pub syncs_in_a_row: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryStatus {
    pub count: u64,
    pub running: u64,
    pub times: Option<QueryTimes>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryTimes {
    // <llm-prose>
    /// The median duration of the last 256 answered queries, excluding time spent waiting
    /// for the root to settle.
    // </llm-prose>
    pub usual_us: Micros,
    // <llm-prose>
    /// The slowest answered query since the watch started, excluding time spent waiting
    /// for the root to settle.
    // </llm-prose>
    pub slowest_us: Micros,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckStatus {
    pub last: Option<LastCheck>,
    // <llm-prose>
    /// This is null if no background check is planned.
    // </llm-prose>
    pub next_due_ms: Option<Millis>,
    // <llm-prose>
    /// The minimum pause between checks, except after lost events.
    // </llm-prose>
    pub pause_ms: Millis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastCheck {
    pub started_ago_ms: Millis,
    // <llm-prose>
    /// This excludes time spent waiting for events or for a thread.
    // </llm-prose>
    pub took_us: Micros,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnreadablePaths {
    pub count: u64,
    // <llm-prose>
    /// This lists up to three paths and is always empty in `daemon-status`.
    // </llm-prose>
    pub examples: Vec<UnreadablePath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnreadablePath {
    pub path: PathBytes,
    pub error: SystemError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Subscription {
    pub name: String,
    pub process_id: Option<ProcessId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Trigger {
    pub name: String,
    // <llm-prose>
    /// This is null when one of the definition's strings isn't UTF-8 in JSON, or
    /// in `daemon-status` because commands can contain secrets.
    // </llm-prose>
    pub definition: Option<TriggerDefinition>,
    pub was_restored: bool,
    pub running: Option<TriggerRun>,
    // <llm-prose>
    /// The most recent run that finished since the daemon started.
    // </llm-prose>
    pub last_run: Option<FinishedRun>,
}

// <llm-prose>
/// Part of a trigger's definition. The `trigger-list` command returns all fields.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerDefinition {
    pub command: Vec<PathBytes>,
    // <llm-prose>
    /// Limits the trigger to files in this directory of the root.
    // </llm-prose>
    pub relative_root: Option<PathBytes>,
    // <llm-prose>
    /// This is null if the trigger applies to all files. Triggers defined with patterns
    /// appear here as an expression.
    // </llm-prose>
    pub expression: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerRun {
    pub started_ago_ms: Millis,
    // <llm-prose>
    /// The number of files that had changed.
    // </llm-prose>
    pub files: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FinishedRun {
    pub ended_ago_ms: Millis,
    // <llm-prose>
    /// This is zero when the command failed to start.
    // </llm-prose>
    pub took_ms: Millis,
    pub files: u64,
    pub outcome: RunOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Exited(i32),
    Signalled(Signal),
    // <llm-prose>
    /// The error message, or null in `daemon-status` because that message names the
    /// program.
    // </llm-prose>
    NotStarted(Option<String>),
    // <llm-prose>
    /// Watchgoose ended this run to start another because more files had changed.
    // </llm-prose>
    Replaced,
    Unknown(SystemError),
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Signal {
    pub number: i32,
    // <llm-prose>
    /// A name like "SIGKILL", or null if watchgoose has no name for this number.
    // </llm-prose>
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AssertedState {
    pub name: String,
    pub phase: StatePhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatePhase {
    Entering,
    Asserted,
    Leaving,
}
