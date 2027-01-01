// SPDX-License-Identifier: MPL-2.0

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct ProtocolVersion(pub u32);

impl ProtocolVersion {
    // <llm-prose>
    /// The JSON Schema of the messages in the latest version.
    // </llm-prose>
    pub const LATEST_SCHEMA: &str = include_str!("../schemas/v1.json");

    pub const INITIAL: Self = Self(1);

    pub const LATEST: Self = Self::INITIAL;

    pub const ALL: [Self; 1] = [Self::INITIAL];

    // <llm-prose>
    /// Types in this version and earlier ones are frozen. A test checks them against
    /// their schemas.
    // </llm-prose>
    pub const NEWEST_RELEASED: Option<Self> = None;

    // <llm-prose>
    /// Returns `None` for released versions because their types are frozen.
    // </llm-prose>
    pub fn fingerprint(self) -> Option<SchemaFingerprint> {
        if Self::NEWEST_RELEASED.is_some_and(|released| self <= released) {
            return None;
        }
        match self {
            Self::INITIAL => {
                Some(SchemaFingerprint::of(include_bytes!("../schemas/v1.json")))
            }
            Self(_) => None,
        }
    }
}

// <llm-prose>
/// A hash of a protocol version's schema, used to tell apart builds of an unreleased
/// version whose types can still change.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct SchemaFingerprint(pub String);

impl SchemaFingerprint {
    // <llm-prose>
    /// This uses 64-bit FNV-1a, which is enough since nobody would craft a collision on
    /// purpose.
    // </llm-prose>
    fn of(schema: &[u8]) -> Self {
        let hash = schema.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
        Self(format!("{hash:016x}"))
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
