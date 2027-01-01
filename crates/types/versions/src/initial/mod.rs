// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Version `INITIAL` of watchgoose's protocol.
//!
//! Enum variants never use named fields, because `serde_bser` 0.4 serializes them in a
//! format it can't deserialize.
//!
//! Some enums include an `Other` variant for unknown names. If a later version adds a
//! value, older clients receive it as `Other` with its name and no data. Display it
//! without comparing it, because the next client version can add a variant for it.
//!
//! A few `Option` fields use `Option::deserialize` so that omitting the field fails
//! instead of decoding as `null`. Otherwise a client would misinterpret the message, for
//! example by treating an ignored directory as watched.
// </llm-prose>

pub mod config;
pub mod daemon_status;
pub mod error;
pub mod hello;
pub mod limits;
pub mod native_stat;
pub mod path_status;
pub mod paths;
pub mod query;
pub mod request;
pub mod root_status;
pub mod stat;
pub mod sync;
pub mod uncovered;
pub mod units;
pub mod watch;
