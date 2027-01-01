// SPDX-License-Identifier: MPL-2.0

pub mod config {
    pub use crate::v1::config::ConfigFile;
    pub use crate::v1::config::DaemonConfig;
    pub use crate::v1::config::DaemonSettings;
    pub use crate::v1::config::FullCrawls;
    pub use crate::v1::config::IgnoreRule;
    pub use crate::v1::config::IgnoreSource;
    pub use crate::v1::config::IgnoredPart;
    pub use crate::v1::config::RootConfig;
    pub use crate::v1::config::Setting;
    pub use crate::v1::config::SettingSource;
}

pub mod daemon_status {
    pub use crate::v1::daemon_status::DaemonStatus;
    pub use crate::v1::daemon_status::LogTarget;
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
    pub use crate::v1::limits::Limit;
    pub use crate::v1::limits::LimitKind;
}

pub mod native_stat {
    pub use crate::v1::native_stat::NativeFileId;
    pub use crate::v1::native_stat::NativeStat;
    pub use crate::v1::native_stat::WindowsTime;
}

pub mod path_status {
    pub use crate::v1::path_status::DeletedPath;
    pub use crate::v1::path_status::Directory;
    pub use crate::v1::path_status::DirectoryContents;
    pub use crate::v1::path_status::DiskEntry;
    pub use crate::v1::path_status::Entry;
    pub use crate::v1::path_status::IgnoredPath;
    pub use crate::v1::path_status::InView;
    pub use crate::v1::path_status::KnownPath;
    pub use crate::v1::path_status::OnDisk;
    pub use crate::v1::path_status::PathCoverage;
    pub use crate::v1::path_status::PathState;
    pub use crate::v1::path_status::PathStatus;
    pub use crate::v1::path_status::PresentPath;
    pub use crate::v1::path_status::UncoveredPath;
    pub use crate::v1::path_status::WatchedPath;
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
    pub use crate::v1::root_status::AssertedState;
    pub use crate::v1::root_status::CheckStatus;
    pub use crate::v1::root_status::EventLosses;
    pub use crate::v1::root_status::EventProblem;
    pub use crate::v1::root_status::EventSource;
    pub use crate::v1::root_status::EventStatus;
    pub use crate::v1::root_status::FailingTree;
    pub use crate::v1::root_status::FinishedRun;
    pub use crate::v1::root_status::FirstRead;
    pub use crate::v1::root_status::LastCheck;
    pub use crate::v1::root_status::LossReason;
    pub use crate::v1::root_status::QueryStatus;
    pub use crate::v1::root_status::QueryTimes;
    pub use crate::v1::root_status::ReadTree;
    pub use crate::v1::root_status::RootState;
    pub use crate::v1::root_status::RootStatus;
    pub use crate::v1::root_status::RunOutcome;
    pub use crate::v1::root_status::Signal;
    pub use crate::v1::root_status::StatePhase;
    pub use crate::v1::root_status::Subscription;
    pub use crate::v1::root_status::TreeSize;
    pub use crate::v1::root_status::TreeState;
    pub use crate::v1::root_status::Trigger;
    pub use crate::v1::root_status::TriggerDefinition;
    pub use crate::v1::root_status::TriggerRun;
    pub use crate::v1::root_status::UnreadablePath;
    pub use crate::v1::root_status::UnreadablePaths;
    pub use crate::v1::root_status::WatchedRoot;
    pub use crate::v1::root_status::WholeTreeReads;
}

pub mod stat {
    pub use crate::v1::stat::Access;
    pub use crate::v1::stat::DeviceId;
    pub use crate::v1::stat::FileId;
    pub use crate::v1::stat::FileKind;
    pub use crate::v1::stat::GroupId;
    pub use crate::v1::stat::Permissions;
    pub use crate::v1::stat::Stat;
    pub use crate::v1::stat::Timestamp;
    pub use crate::v1::stat::UnixAccess;
    pub use crate::v1::stat::UserId;
    pub use crate::v1::stat::WindowsAccess;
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
    pub use crate::v1::uncovered::LookedAtBy;
    pub use crate::v1::uncovered::Refusal;
    pub use crate::v1::uncovered::UncoveredExample;
    pub use crate::v1::uncovered::UncoveredGroup;
    pub use crate::v1::uncovered::UncoveredReason;
}

pub mod units {
    pub use crate::v1::units::ByteSize;
    pub use crate::v1::units::Micros;
    pub use crate::v1::units::Millis;
    pub use crate::v1::units::Nanos;
    pub use crate::v1::units::ProcessId;
    pub use crate::v1::units::Unsigned;
}

pub mod watch {
    pub use crate::v1::watch::SeenPath;
    pub use crate::v1::watch::StartedWatch;
    pub use crate::v1::watch::WatchEnd;
}
