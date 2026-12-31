// SPDX-License-Identifier: MPL-2.0

use super::paths::PathBytes;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
