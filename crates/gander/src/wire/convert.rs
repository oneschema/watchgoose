// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::{Clock, WatchId},
    error::{EndReason, Error},
    filter::Filter,
    ignore::{IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart},
    mounts::SeenPath,
    path_state::PathState,
    query::{
        Changes, FileState, OnFresh, Query, QueryResult, RemovalReason, RemovedPath,
    },
    reasons::{CrawlReason, LossReason, Uncovered},
    sync::{SyncMode, Synced, UnreadablePath, WaitOutcome},
};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
#[cfg(windows)]
use watchgoose_core::wtf8;
use watchgoose_core::{
    errno::{Errno, ErrnoKind},
    path::RelPath,
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
        Timestamp, Uid,
    },
    store::{Doubts, Tick},
};
use watchgoose_types::{
    config,
    error::{CantWatch, RequestError, SystemError, SystemErrorKind},
    native_stat,
    paths::PathBytes,
    query,
    request::WatchId as WatchIdMessage,
    root_status, stat, sync,
    uncovered::{Refusal, UncoveredReason},
    units::{Nanos, Unsigned},
    watch,
};

const NANOS_PER_SEC: u32 = 1_000_000_000;

pub trait Wire: Sized {
    type Message;

    fn to_message(self) -> Self::Message;
    fn from_message(message: Self::Message) -> Result<Self, BadMessage>;
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct BadMessage(pub String);

impl<T: Wire> Wire for Option<T> {
    type Message = Option<T::Message>;

    fn to_message(self) -> Self::Message {
        self.map(T::to_message)
    }

    fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
        message.map(T::from_message).transpose()
    }
}

impl<T: Wire> Wire for Vec<T> {
    type Message = Vec<T::Message>;

    fn to_message(self) -> Self::Message {
        self.into_iter().map(T::to_message).collect()
    }

    fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
        message.into_iter().map(T::from_message).collect()
    }
}

macro_rules! same_fields {
    ($($type:ty => $message:path { $($field:ident),* $(,)? })*) => {$(
        impl Wire for $type {
            type Message = $message;

            fn to_message(self) -> Self::Message {
                let Self { $($field),* } = self;
                $message { $($field: $field.to_message()),* }
            }

            fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
                let $message { $($field),* } = message;
                Ok(Self { $($field: Wire::from_message($field)?),* })
            }
        }
    )*};
}

macro_rules! same_variants {
    ($($type:ty => $message:path { $($variant:ident $(($value:ident))?),* $(,)? })*) => {$(
        impl Wire for $type {
            type Message = $message;

            fn to_message(self) -> Self::Message {
                match self {
                    $(Self::$variant $(($value))? => {
                        Self::Message::$variant $(($value.to_message()))?
                    })*
                }
            }

            fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
                Ok(match message {
                    $(Self::Message::$variant $(($value))? => {
                        Self::$variant $((Wire::from_message($value)?))?
                    })*
                })
            }
        }
    )*};
}

macro_rules! same_value {
    ($($type:ty),*) => {$(
        impl Wire for $type {
            type Message = Self;

            fn to_message(self) -> Self {
                self
            }

            fn from_message(message: Self) -> Result<Self, BadMessage> {
                Ok(message)
            }
        }
    )*};
}

macro_rules! newtypes {
    ($($type:ident($inner:ty)),*) => {$(
        impl Wire for $type {
            type Message = <$inner as Wire>::Message;

            fn to_message(self) -> Self::Message {
                self.0.to_message()
            }

            fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
                <$inner>::from_message(message).map(Self)
            }
        }
    )*};
}

impl<T: Wire> Wire for Box<T> {
    type Message = Box<T::Message>;

    fn to_message(self) -> Self::Message {
        Box::new((*self).to_message())
    }

    fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
        T::from_message(*message).map(Self::new)
    }
}

// --- Numbers and paths ---

impl Wire for u64 {
    type Message = Unsigned;

    fn to_message(self) -> Unsigned {
        self.into()
    }

    fn from_message(message: Unsigned) -> Result<Self, BadMessage> {
        Ok(message.into())
    }
}

impl Wire for usize {
    type Message = Unsigned;

    fn to_message(self) -> Unsigned {
        self.into()
    }

    fn from_message(message: Unsigned) -> Result<Self, BadMessage> {
        let number = u64::from(message);
        let too_large = |_| BadMessage(format!("the count {number} is too large"));
        Self::try_from(number).map_err(too_large)
    }
}

impl Wire for Duration {
    type Message = Nanos;

    fn to_message(self) -> Nanos {
        self.into()
    }

    fn from_message(message: Nanos) -> Result<Self, BadMessage> {
        Ok(message.into())
    }
}

same_value!(bool, i64, u32, String);
newtypes!(DeviceId(u64), Gid(u32), Ino(u64), InoHigh(u64), Tick(u64), Uid(u32));

impl Wire for RelPath {
    type Message = PathBytes;

    fn to_message(self) -> PathBytes {
        PathBytes(self.as_bytes().to_vec())
    }

    fn from_message(message: PathBytes) -> Result<Self, BadMessage> {
        Self::new(&message.0)
            .map_err(|error| BadMessage(format!("{message:?} can't be a path: {error}")))
    }
}

#[cfg(unix)]
impl Wire for PathBuf {
    type Message = PathBytes;

    fn to_message(self) -> PathBytes {
        PathBytes(self.into_os_string().into_vec())
    }

    fn from_message(PathBytes(bytes): PathBytes) -> Result<Self, BadMessage> {
        Ok(OsString::from_vec(bytes).into())
    }
}

#[cfg(windows)]
impl Wire for PathBuf {
    type Message = PathBytes;

    fn to_message(self) -> PathBytes {
        let wide: Vec<u16> = self.as_os_str().encode_wide().collect();
        PathBytes(wtf8::from_wide(&wide))
    }

    fn from_message(message: PathBytes) -> Result<Self, BadMessage> {
        let wide = wtf8::to_wide(&message.0);
        let wide =
            wide.ok_or_else(|| BadMessage(format!("{message:?} can't be a path")))?;
        Ok(OsString::from_wide(&wide).into())
    }
}

// --- Metadata ---

same_fields! {
    Stat => native_stat::NativeStat {
        kind, id, size, permissions, uid, gid, nlink, mtime, ctime, birth,
    }
    FileId => native_stat::NativeFileId { dev, ino, ino_high }
}

impl Wire for Timestamp {
    type Message = stat::Timestamp;

    fn to_message(self) -> stat::Timestamp {
        let Self { secs, nanos } = self;
        stat::Timestamp { secs, nanos }
    }

    fn from_message(message: stat::Timestamp) -> Result<Self, BadMessage> {
        let stat::Timestamp { secs, nanos } = message;
        if nanos >= NANOS_PER_SEC {
            return Err(BadMessage(format!("a time has {nanos} nanoseconds")));
        }
        Ok(Self { secs, nanos })
    }
}

same_variants! {
    FileKind => stat::FileKind {
        File, Dir, Symlink, Fifo, Socket, CharDevice, BlockDevice, Door, Unknown,
    }
}

impl Wire for Permissions {
    type Message = u32;

    fn to_message(self) -> u32 {
        self.bits()
    }

    fn from_message(message: u32) -> Result<Self, BadMessage> {
        Ok(Self::new(message))
    }
}

#[cfg(windows)]
impl Wire for BirthTime {
    type Message = native_stat::WindowsTime;

    fn to_message(self) -> native_stat::WindowsTime {
        native_stat::WindowsTime(self.to_windows())
    }

    fn from_message(message: native_stat::WindowsTime) -> Result<Self, BadMessage> {
        let zero = || BadMessage("a file has a creation time of zero".to_owned());
        Self::from_windows(message.0).ok_or_else(zero)
    }
}

#[cfg(not(windows))]
impl Wire for BirthTime {
    type Message = native_stat::WindowsTime;

    fn to_message(self) -> native_stat::WindowsTime {
        match self {}
    }

    fn from_message(_: native_stat::WindowsTime) -> Result<Self, BadMessage> {
        Err(BadMessage("only Windows reports when a file was created".to_owned()))
    }
}

impl Wire for Errno {
    type Message = SystemError;

    fn to_message(self) -> SystemError {
        SystemError {
            kind: match self.kind() {
                ErrnoKind::Gone => SystemErrorKind::Gone,
                ErrnoKind::Denied => SystemErrorKind::Denied,
                ErrnoKind::Busy => SystemErrorKind::Busy,
                ErrnoKind::Other => SystemErrorKind::Other,
            },
            code: Some(self.raw()),
            message: self.to_string(),
        }
    }

    fn from_message(message: SystemError) -> Result<Self, BadMessage> {
        let kind = match message.kind {
            SystemErrorKind::Gone => ErrnoKind::Gone,
            SystemErrorKind::Denied => ErrnoKind::Denied,
            SystemErrorKind::Busy => ErrnoKind::Busy,
            SystemErrorKind::Other => ErrnoKind::Other,
        };
        let without_code =
            || BadMessage(format!("the error `{}` has no code", message.message));
        Ok(Self::new(kind, message.code.ok_or_else(without_code)?))
    }
}

// --- Queries ---

same_fields! {
    Clock => query::Clock { watch, tick }
    Query => query::Query { since, sync, max_age, filter, on_fresh, timeout }
    UnreadablePath => root_status::UnreadablePath { path, error }
}

same_variants! {
    SyncMode => query::SyncMode { Normal, Events, Crawl, None }
    OnFresh => query::OnFresh { ListFiles, OmitFiles }
    Doubts => query::Doubts { Include, LeaveOut }
    Filter => query::Filter {
        Everything, AllOf(filters), AnyOf(filters), Not(filter), Kind(kind), Below(path),
        Glob(glob),
    }
    CrawlReason => query::CrawlReason {
        FirstSync, Requested, EventsLost(reason), RootChanged, Other(name),
    }
    LossReason => root_status::LossReason {
        TooManyEvents, TimedOut, LossUnknown(error), SystemCall(error), OutOfMemory,
        EventsDropped, TooManyPaths, Other(name),
    }
}

impl Wire for WatchId {
    type Message = WatchIdMessage;

    fn to_message(self) -> WatchIdMessage {
        WatchIdMessage(self.0.into())
    }

    fn from_message(message: WatchIdMessage) -> Result<Self, BadMessage> {
        Ok(Self(message.0.into()))
    }
}

impl Wire for QueryResult {
    type Message = query::QueryResult;

    fn to_message(self) -> query::QueryResult {
        let Self {
            clock,
            changes,
            has_unnamed_root_changes,
            uncovered,
            unreadable,
            crawl,
            events_lost_since,
        } = self;
        query::QueryResult {
            clock: clock.to_message(),
            changes: match changes {
                Changes::Fresh { files } => query::Changes::Fresh(file_states(files)),
                Changes::FreshWithoutFiles => query::Changes::FreshWithoutFiles,
                Changes::Delta { changed, removed } => {
                    let removed = removed.into_iter().map(|removed| {
                        let RemovedPath { path, reason, created, changed } = removed;
                        query::RemovedPath {
                            path: path.to_message(),
                            reason: reason.to_message(),
                            created: created.tick.to_message(),
                            changed: changed.tick.to_message(),
                        }
                    });
                    query::Changes::Delta(query::Delta {
                        changed: file_states(changed),
                        removed: removed.collect(),
                    })
                }
            },
            has_unnamed_root_changes,
            uncovered: to_counts(uncovered),
            unreadable: unreadable.to_message(),
            crawl: crawl.to_message(),
            events_lost_since: events_lost_since.map(|clock| clock.tick.to_message()),
        }
    }

    fn from_message(message: query::QueryResult) -> Result<Self, BadMessage> {
        let query::QueryResult {
            clock,
            changes,
            has_unnamed_root_changes,
            uncovered,
            unreadable,
            crawl,
            events_lost_since,
        } = message;
        let clock = Clock::from_message(clock)?;
        let clock_at = |tick: Unsigned| Clock { tick: Tick(tick.into()), ..clock };
        let files = |files: Vec<query::FileState>| -> Result<Vec<_>, BadMessage> {
            let files = files.into_iter().map(|file| {
                let query::FileState { path, state, created, changed } = file;
                Ok(FileState {
                    path: Wire::from_message(path)?,
                    state: Wire::from_message(state)?,
                    created: clock_at(created),
                    changed: clock_at(changed),
                })
            });
            files.collect()
        };
        Ok(Self {
            clock,
            changes: match changes {
                query::Changes::Fresh(fresh) => Changes::Fresh { files: files(fresh)? },
                query::Changes::FreshWithoutFiles => Changes::FreshWithoutFiles,
                query::Changes::Delta(query::Delta { changed, removed }) => {
                    let removed = removed.into_iter().map(|removed| {
                        let query::RemovedPath { path, reason, created, changed } =
                            removed;
                        Ok(RemovedPath {
                            path: Wire::from_message(path)?,
                            reason: Wire::from_message(reason)?,
                            created: clock_at(created),
                            changed: clock_at(changed),
                        })
                    });
                    Changes::Delta {
                        changed: files(changed)?,
                        removed: removed.collect::<Result<_, _>>()?,
                    }
                }
            },
            has_unnamed_root_changes,
            uncovered: from_counts(uncovered)?,
            unreadable: Wire::from_message(unreadable)?,
            crawl: Wire::from_message(crawl)?,
            events_lost_since: events_lost_since.map(clock_at),
        })
    }
}

fn file_states(files: Vec<FileState>) -> Vec<query::FileState> {
    let files = files.into_iter().map(|file| {
        let FileState { path, state, created, changed } = file;
        query::FileState {
            path: path.to_message(),
            state: state.to_message(),
            created: created.tick.to_message(),
            changed: changed.tick.to_message(),
        }
    });
    files.collect()
}

impl Wire for PathState {
    type Message = query::ReportedState;

    fn to_message(self) -> query::ReportedState {
        match self {
            Self::Known { stat } => query::ReportedState::Known(stat.to_message()),
            Self::UnreadableDir { stat, error } => {
                query::ReportedState::UnreadableDir(query::UnreadableDir {
                    stat: stat.to_message(),
                    error: error.to_message(),
                })
            }
            Self::Unknown { error } => query::ReportedState::Unknown(error.to_message()),
        }
    }

    fn from_message(message: query::ReportedState) -> Result<Self, BadMessage> {
        Ok(match message {
            query::ReportedState::Known(stat) => {
                Self::Known { stat: Wire::from_message(stat)? }
            }
            query::ReportedState::UnreadableDir(query::UnreadableDir { stat, error }) => {
                Self::UnreadableDir {
                    stat: Wire::from_message(stat)?,
                    error: Wire::from_message(error)?,
                }
            }
            query::ReportedState::Unknown(error) => {
                Self::Unknown { error: Wire::from_message(error)? }
            }
        })
    }
}

impl Wire for RemovalReason {
    type Message = query::RemovalReason;

    fn to_message(self) -> query::RemovalReason {
        let known = |stat: Option<Stat>| query::LastKnown { stat: stat.to_message() };
        match self {
            Self::Gone { last_known } => query::RemovalReason::Gone(known(last_known)),
            Self::Unreachable { last_known } => {
                query::RemovalReason::Unreachable(known(last_known))
            }
            Self::Filtered { stat } => query::RemovalReason::Filtered(stat.to_message()),
        }
    }

    fn from_message(message: query::RemovalReason) -> Result<Self, BadMessage> {
        Ok(match message {
            query::RemovalReason::Gone(query::LastKnown { stat }) => {
                Self::Gone { last_known: Wire::from_message(stat)? }
            }
            query::RemovalReason::Unreachable(query::LastKnown { stat }) => {
                Self::Unreachable { last_known: Wire::from_message(stat)? }
            }
            query::RemovalReason::Filtered(stat) => {
                Self::Filtered { stat: Wire::from_message(stat)? }
            }
        })
    }
}

fn to_counts(uncovered: BTreeMap<Uncovered, usize>) -> Vec<query::UncoveredCount> {
    let counts = uncovered.into_iter().map(|(reason, count)| query::UncoveredCount {
        reason: reason.to_message(),
        count: count.to_message(),
    });
    counts.collect()
}

pub(super) fn from_counts(
    counts: Vec<query::UncoveredCount>,
) -> Result<BTreeMap<Uncovered, usize>, BadMessage> {
    let mut sums = BTreeMap::new();
    for query::UncoveredCount { reason, count } in counts {
        // <llm-prose>
        // Refusals with different limits map to the same `Uncovered` value, so we sum
        // their counts.
        // </llm-prose>
        let sum: &mut usize = sums.entry(Uncovered::from_message(reason)?).or_default();
        let new_sum = sum.checked_add(usize::from_message(count)?);
        *sum = new_sum.ok_or_else(|| BadMessage("a count is too large".to_owned()))?;
    }
    Ok(sums)
}

impl Wire for Uncovered {
    type Message = UncoveredReason;

    fn to_message(self) -> UncoveredReason {
        match self {
            Self::Refused(error) => {
                let error = error.to_message();
                UncoveredReason::Refused(Refusal { error, limit: None })
            }
            Self::NoEvents => UncoveredReason::NoEvents,
            Self::Unreadable => UncoveredReason::Unreadable,
            Self::SeveralLinks => UncoveredReason::SeveralLinks,
            Self::MountPoint => UncoveredReason::MountPoint,
            Self::Unsettled => UncoveredReason::Unsettled,
            Self::Unregistered => UncoveredReason::Unregistered,
            Self::KeepsChanging => UncoveredReason::KeepsChanging,
            Self::UnreportedDeletes => UncoveredReason::UnreportedDeletes,
            Self::Other(name) => UncoveredReason::Other(name),
        }
    }

    fn from_message(message: UncoveredReason) -> Result<Self, BadMessage> {
        Ok(match message {
            UncoveredReason::Refused(Refusal { error, limit: _ }) => {
                Self::Refused(Wire::from_message(error)?)
            }
            UncoveredReason::NoEvents => Self::NoEvents,
            UncoveredReason::Unreadable => Self::Unreadable,
            UncoveredReason::SeveralLinks => Self::SeveralLinks,
            UncoveredReason::MountPoint => Self::MountPoint,
            UncoveredReason::Unsettled => Self::Unsettled,
            UncoveredReason::Unregistered => Self::Unregistered,
            UncoveredReason::KeepsChanging => Self::KeepsChanging,
            UncoveredReason::UnreportedDeletes => Self::UnreportedDeletes,
            UncoveredReason::Other(name) => Self::Other(name),
        })
    }
}

// --- Syncs and waits ---

same_fields! {
    Synced => sync::Synced { clock, crawl }
}

same_variants! {
    WaitOutcome => sync::WaitOutcome { Changed, TimedOut }
}

impl Wire for () {
    type Message = sync::WillLookAgain;

    fn to_message(self) -> sync::WillLookAgain {
        sync::WillLookAgain {}
    }

    fn from_message(
        sync::WillLookAgain {}: sync::WillLookAgain,
    ) -> Result<(), BadMessage> {
        Ok(())
    }
}

// --- Watches ---

same_fields! {
    SeenPath => watch::SeenPath { path, id }
    IgnoreRule => config::IgnoreRule { directory, part, source }
}

newtypes!(IgnoreRules(Vec<IgnoreRule>));

same_variants! {
    IgnoredPart => config::IgnoredPart { Directory, Contents, SubdirectoryContents }
}

impl Wire for IgnoreSource {
    type Message = config::IgnoreSource;

    fn to_message(self) -> config::IgnoreSource {
        match self {
            // <llm-prose>
            // The protocol has no variant for program-supplied rules because the daemon
            // doesn't have any.
            // </llm-prose>
            Self::Program => config::IgnoreSource::Other("program".to_owned()),
            Self::UserIgnoreDirs => config::IgnoreSource::UserIgnoreDirs,
            Self::ProjectIgnoreDirs => config::IgnoreSource::ProjectIgnoreDirs,
            Self::ProjectIgnoreVcs => config::IgnoreSource::ProjectIgnoreVcs,
            Self::DefaultIgnoreVcs => config::IgnoreSource::DefaultIgnoreVcs,
            Self::Other(name) => config::IgnoreSource::Other(name),
        }
    }

    fn from_message(message: config::IgnoreSource) -> Result<Self, BadMessage> {
        Ok(match message {
            config::IgnoreSource::UserIgnoreDirs => Self::UserIgnoreDirs,
            config::IgnoreSource::ProjectIgnoreDirs => Self::ProjectIgnoreDirs,
            config::IgnoreSource::ProjectIgnoreVcs => Self::ProjectIgnoreVcs,
            config::IgnoreSource::DefaultIgnoreVcs => Self::DefaultIgnoreVcs,
            config::IgnoreSource::Other(name) => Self::Other(name),
        })
    }
}

// --- Errors ---

impl Wire for EndReason {
    type Message = watch::WatchEnd;

    fn to_message(self) -> watch::WatchEnd {
        match self {
            Self::RootUnavailable { error } => {
                watch::WatchEnd::RootUnavailable(error.to_message())
            }
            Self::RefusedByDaemon { reason } => watch::WatchEnd::Refused(reason),
            Self::ByDaemon { reason } => watch::WatchEnd::Other(reason),
            Self::Unwatched | Self::Crashed | Self::NeedsFullCrawls { .. } => {
                watch::WatchEnd::Other(self.to_string())
            }
        }
    }

    fn from_message(message: watch::WatchEnd) -> Result<Self, BadMessage> {
        Ok(match message {
            watch::WatchEnd::RootUnavailable(error) => {
                Self::RootUnavailable { error: Wire::from_message(error)? }
            }
            watch::WatchEnd::Refused(reason) => Self::RefusedByDaemon { reason },
            watch::WatchEnd::Other(reason) => Self::ByDaemon { reason },
        })
    }
}

// <llm-prose>
/// Returns `None` for errors the daemon never produces: client-side connection errors,
/// and errors from ways of watching that the daemon doesn't use.
// </llm-prose>
pub fn error_to_message(error: Error) -> Option<RequestError> {
    Some(match error {
        Error::CantWatch { path, reason, error } => RequestError::CantWatch(CantWatch {
            path: path.to_message(),
            reason,
            error: error.to_message(),
        }),
        Error::WatchEnded { .. } | Error::GanderStopped => RequestError::NotWatched,
        Error::RootUnavailable { error, .. } => {
            RequestError::RootUnavailable(error.to_message())
        }
        Error::InvalidFilter { reason } => RequestError::InvalidFilter(reason),
        Error::Ignored { path, .. } => RequestError::Ignored(path.to_message()),
        Error::TimedOut { .. } => RequestError::TimedOut,
        Error::WatchedWithOtherRules { .. }
        | Error::CantConnect(_)
        | Error::DaemonGone { .. }
        | Error::DaemonFailed { .. }
        | Error::DaemonSeesSomethingElse { .. } => return None,
    })
}

pub fn error_from_message(
    message: RequestError,
    root: &Path,
    timeout: Option<Duration>,
) -> Result<Error, BadMessage> {
    let root = root.to_owned();
    Ok(match message {
        RequestError::CantWatch(CantWatch { path, reason, error }) => Error::CantWatch {
            path: Wire::from_message(path)?,
            reason,
            error: Wire::from_message(error)?,
        },
        RequestError::RootUnavailable(error) => {
            Error::RootUnavailable { root, error: Wire::from_message(error)? }
        }
        RequestError::InvalidFilter(reason) => Error::InvalidFilter { reason },
        RequestError::Ignored(path) => {
            Error::Ignored { root, path: Wire::from_message(path)? }
        }
        RequestError::TimedOut => {
            Error::TimedOut { root, timeout: timeout.unwrap_or(Duration::MAX) }
        }
        RequestError::NotWatched
        | RequestError::UnsupportedVersion(_)
        | RequestError::OtherBuild(_)
        | RequestError::OtherInstance
        | RequestError::Exiting => {
            return Err(BadMessage("it is about another request".to_owned()));
        }
    })
}
