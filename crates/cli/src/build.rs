// SPDX-License-Identifier: MPL-2.0

use std::{env, io, time::UNIX_EPOCH};
use watchgoose_types::{stat::Timestamp, version::ProtocolVersion};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// <llm-prose>
/// Tells development builds with the same version apart. Returns `None` for a release, or
/// if the program's own path, metadata, or modification time can't be read or represented
/// as a `Timestamp`.
// </llm-prose>
pub fn program_modified() -> Option<Timestamp> {
    find_program_modified().ok().flatten()
}

pub fn find_program_modified() -> io::Result<Option<Timestamp>> {
    if ProtocolVersion::LATEST.fingerprint().is_none() {
        return Ok(None);
    }
    let modified = env::current_exe()?.metadata()?.modified()?;
    let since = modified.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    let secs = i64::try_from(since.as_secs()).map_err(io::Error::other)?;
    Ok(Some(Timestamp { secs, nanos: since.subsec_nanos() }))
}
