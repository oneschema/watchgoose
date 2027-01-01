// SPDX-License-Identifier: MPL-2.0

use super::units::ByteSize;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

// <llm-prose>
/// Metadata for a file, directory, or symlink. For symlinks, this describes the link
/// itself.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stat {
    pub kind: FileKind,
    pub size: ByteSize,
    pub access: Access,
    pub links: u64,
    pub modified: Timestamp,
    pub changed: Timestamp,
    // <llm-prose>
    /// This is null except on Windows.
    // </llm-prose>
    pub created: Option<Timestamp>,
    pub device: DeviceId,
    pub file: FileId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    #[serde(rename = "directory")]
    Dir,
    Symlink,
    Fifo,
    Socket,
    #[serde(rename = "character_device")]
    CharDevice,
    BlockDevice,
    Door,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Unix(UnixAccess),
    Windows(WindowsAccess),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnixAccess {
    pub permissions: Permissions,
    pub user: UserId,
    pub group: GroupId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WindowsAccess {
    pub read_only: bool,
}

// <llm-prose>
/// The low 12 bits of the Unix mode, excluding the file type.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Permissions(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct UserId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct GroupId(pub u32);

// <llm-prose>
/// A UTC timestamp relative to 1970-01-01. Because `nanos` always counts forward, 1.5
/// seconds before the epoch is `secs: -2, nanos: 500_000_000`.
// </llm-prose>
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

// <llm-prose>
/// The device number (on Windows, the volume's serial number), serialized as 16 hex
/// digits because BSER and many JSON parsers can't represent every `u64`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[schemars(with = "String")]
pub struct DeviceId(pub u64);

// <llm-prose>
/// The inode number, or the Windows file ID (which can use all 128 bits), serialized as
/// 32 hex digits.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[schemars(with = "String")]
pub struct FileId(pub u128);

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{:016x}", self.0))
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = u64::try_from(from_hex(deserializer, 16)?);
        Ok(Self(id.expect("16 hex digits are 64 bits")))
    }
}

impl Serialize for FileId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{:032x}", self.0))
    }
}

impl<'de> Deserialize<'de> for FileId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        from_hex(deserializer, 32).map(Self)
    }
}

fn from_hex<'de, D: Deserializer<'de>>(
    deserializer: D,
    digits: usize,
) -> Result<u128, D::Error> {
    let text = String::deserialize(deserializer)?;
    let is_hex = text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if text.len() != digits || !is_hex {
        return Err(de::Error::custom(format!("{text:?} should be {digits} hex digits")));
    }
    u128::from_str_radix(&text, 16).map_err(de::Error::custom)
}
