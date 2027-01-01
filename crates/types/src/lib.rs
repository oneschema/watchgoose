// SPDX-License-Identifier: MPL-2.0

pub mod bser;
pub mod hello;

pub use watchgoose_types_versions::latest::{
    config, daemon_status, error, limits, native_stat, path_status, paths, query,
    request, root_status, stat, sync, uncovered, units, watch,
};

pub mod version {
    pub use watchgoose_types_versions::{ProtocolVersion, SchemaFingerprint};
}
