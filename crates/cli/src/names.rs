// SPDX-License-Identifier: MPL-2.0

use std::fmt;
use thiserror::Error;

// <llm-prose>
/// The daemon keeps cursors and triggers after their client disconnects, so unbounded
/// names could use a lot of memory.
// </llm-prose>
const MAX_NAME_LEN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error(
    "the name of a {kind} can have at most {MAX_NAME_LEN} bytes, but this one has {len}"
)]
pub struct NameTooLong {
    kind: &'static str,
    len: usize,
}

macro_rules! client_name {
    ($(#[$attribute:meta])* $name:ident, $kind:literal) => {
        client_name!(@type $(#[$attribute])* $name);

        impl $name {
            pub fn new(name: &str) -> Result<Self, NameTooLong> {
                if name.len() > MAX_NAME_LEN {
                    return Err(NameTooLong { kind: $kind, len: name.len() });
                }
                Ok(Self(name.to_owned()))
            }
        }
    };
    ($(#[$attribute:meta])* $name:ident) => {
        client_name!(@type $(#[$attribute])* $name);

        impl $name {
            pub fn new(name: &str) -> Self {
                Self(name.to_owned())
            }
        }
    };
    (@type $(#[$attribute:meta])* $name:ident) => {
        $(#[$attribute])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

client_name!(CursorName, "cursor");
client_name!(RequestId);
client_name!(StateName, "state");
client_name!(SubscriptionName);
client_name!(TriggerName, "trigger");
