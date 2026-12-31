// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! File metadata sent by the daemon to a connected `Watchy`.
//!
//! Unlike `stat::Stat`, which is meant for people and other programs, these types keep
//! every value exactly as the library stores it. They're also smaller, which matters
//! because a result can contain hundreds of thousands of them.
// </llm-prose>

use super::{
    stat::{FileKind, Timestamp},
    units::Unsigned,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeStat {
    pub kind: FileKind,
    pub id: NativeFileId,
    pub size: Unsigned,
    pub permissions: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: Unsigned,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    pub birth: Option<WindowsTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeFileId {
    pub dev: Unsigned,
    pub ino: Unsigned,
    pub ino_high: Unsigned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct WindowsTime(pub i64);
