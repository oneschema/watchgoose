// SPDX-License-Identifier: MPL-2.0

pub mod config {
    pub use crate::v1::config::IgnoreRule;
    pub use crate::v1::config::IgnoreSource;
    pub use crate::v1::config::IgnoredPart;
}

pub mod daemon_status {
    pub use crate::v1::daemon_status::ProcessMemory;
}

pub mod error {
    pub use crate::v1::error::CantWatch;
    pub use crate::v1::error::OtherBuild;
    pub use crate::v1::error::RequestError;
    pub use crate::v1::error::SystemError;
    pub use crate::v1::error::SystemErrorKind;
    pub use crate::v1::error::UnsupportedVersion;
}

pub mod hello {
    pub use crate::v1::hello::HelloAnswer;
    pub use crate::v1::hello::InstanceId;
    pub use crate::v1::hello::RequestOptions;
}

pub mod limits {
    pub use crate::v1::limits::LimitKind;
}

pub mod native_stat {
    pub use crate::v1::native_stat::NativeFileId;
    pub use crate::v1::native_stat::NativeStat;
    pub use crate::v1::native_stat::WindowsTime;
}

pub mod paths {
    pub use crate::v1::paths::PathBytes;
}

pub mod query {
    pub use crate::v1::query::Changes;
    pub use crate::v1::query::Clock;
    pub use crate::v1::query::CrawlReason;
    pub use crate::v1::query::Delta;
    pub use crate::v1::query::Doubts;
    pub use crate::v1::query::FileState;
    pub use crate::v1::query::Filter;
    pub use crate::v1::query::LastKnown;
    pub use crate::v1::query::OnFresh;
    pub use crate::v1::query::Query;
    pub use crate::v1::query::QueryResult;
    pub use crate::v1::query::RemovalReason;
    pub use crate::v1::query::RemovedPath;
    pub use crate::v1::query::ReportedState;
    pub use crate::v1::query::Search;
    pub use crate::v1::query::SyncMode;
    pub use crate::v1::query::UncoveredCount;
    pub use crate::v1::query::UnreadableDir;
}

pub mod request {
    pub use crate::v1::request::Answer;
    pub use crate::v1::request::Request;
    pub use crate::v1::request::RootRequest;
    pub use crate::v1::request::WatchId;
    pub use crate::v1::request::WatchRequest;
    pub use crate::v1::request::WatchedTree;
}

pub mod root_status {
    pub use crate::v1::root_status::LossReason;
    pub use crate::v1::root_status::UnreadablePath;
}

pub mod stat {
    pub use crate::v1::stat::FileKind;
    pub use crate::v1::stat::Timestamp;
}

pub mod sync {
    pub use crate::v1::sync::LookAgain;
    pub use crate::v1::sync::Sync;
    pub use crate::v1::sync::Synced;
    pub use crate::v1::sync::Wait;
    pub use crate::v1::sync::WaitOutcome;
    pub use crate::v1::sync::WillLookAgain;
}

pub mod uncovered {
    pub use crate::v1::uncovered::Refusal;
    pub use crate::v1::uncovered::UncoveredReason;
}

pub mod units {
    pub use crate::v1::units::ByteSize;
    pub use crate::v1::units::Nanos;
    pub use crate::v1::units::ProcessId;
    pub use crate::v1::units::Unsigned;
}

pub mod watch {
    pub use crate::v1::watch::SeenPath;
    pub use crate::v1::watch::StartedWatch;
    pub use crate::v1::watch::WatchEnd;
}
