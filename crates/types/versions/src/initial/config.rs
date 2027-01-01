// SPDX-License-Identifier: MPL-2.0

use super::{paths::PathBytes, units::Millis};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonConfig {
    pub file: Option<ConfigFile>,
    pub settings: DaemonSettings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigFile {
    pub path: Option<PathBytes>,
    pub exists: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonSettings {
    pub always_crawl: Setting<bool>,
    pub full_crawls: Setting<FullCrawls>,
    pub idle_timeout_ms: Setting<Option<Millis>>,
    pub ignore_dirs: Setting<Vec<PathBytes>>,
    pub max_open_directories: Setting<Option<u64>>,
    pub only_watch_directories_with: Setting<Option<Vec<String>>>,
    pub settle_ms: Setting<Millis>,
    pub start_daemon_with: Setting<Option<PathBytes>>,
}

// <llm-prose>
/// Which directories a watch accepts when every query has to read the whole directory.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FullCrawls {
    Refuse,
    AllowNested,
    Allow,
    // <llm-prose>
    /// A value from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RootConfig {
    pub always_crawl: Setting<bool>,
    pub content_hash_max_items: Setting<u64>,
    pub content_hash_warming: Setting<bool>,
    pub gc_age_ms: Setting<Millis>,
    pub gc_interval_ms: Setting<Option<Millis>>,
    pub idle_timeout_ms: Setting<Option<Millis>>,
    pub ignored: Vec<IgnoreRule>,
    pub settle_ms: Setting<Millis>,
    pub suppress_recrawl_warnings: Setting<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Setting<T> {
    pub value: T,
    pub source: SettingSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    Default,
    User,
    Project,
    // <llm-prose>
    /// A source from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IgnoreRule {
    pub directory: PathBytes,
    pub part: IgnoredPart,
    pub source: IgnoreSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IgnoredPart {
    // <llm-prose>
    /// The directory itself and its contents.
    // </llm-prose>
    Directory,
    // <llm-prose>
    /// Only the directory's contents.
    // </llm-prose>
    Contents,
    // <llm-prose>
    /// The contents of each immediate subdirectory.
    // </llm-prose>
    SubdirectoryContents,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IgnoreSource {
    // <llm-prose>
    /// `ignore-dirs` in the user's `config.toml`.
    // </llm-prose>
    UserIgnoreDirs,
    // <llm-prose>
    /// `ignore_dirs` in the project's `.watchmanconfig`.
    // </llm-prose>
    ProjectIgnoreDirs,
    // <llm-prose>
    /// `ignore_vcs` in the project's `.watchmanconfig`.
    // </llm-prose>
    ProjectIgnoreVcs,
    // <llm-prose>
    /// The default for `ignore_vcs`.
    // </llm-prose>
    DefaultIgnoreVcs,
    // <llm-prose>
    /// A source from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}
