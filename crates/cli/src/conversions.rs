// SPDX-License-Identifier: MPL-2.0

use crate::{
    system::{describe_watch_limit, is_missing, shown_path},
    utf8::AcceptedStrings,
};
use gander::{LookedAtBy, RelPath, Stat, Uncovered, wire::Wire};
use std::{io, path::Path};
use watchgoose_types::{
    error::{SystemError, SystemErrorKind},
    limits::LimitKind,
    paths::PathBytes,
    root_status::EventSource,
    stat::{
        self as status, Access, DeviceId, FileId, GroupId, UnixAccess, UserId,
        WindowsAccess,
    },
    uncovered::{self, Refusal, UncoveredReason},
    units::ByteSize,
};

#[cfg(target_os = "linux")]
pub const EVENT_SOURCE: EventSource = EventSource::Inotify;
#[cfg(target_os = "macos")]
pub const EVENT_SOURCE: EventSource = EventSource::FsEvents;
#[cfg(target_os = "illumos")]
pub const EVENT_SOURCE: EventSource = EventSource::EventPorts;
#[cfg(windows)]
pub const EVENT_SOURCE: EventSource = EventSource::ReadDirectoryChanges;

pub fn path(path: &Path) -> PathBytes {
    PathBytes(shown_path(path).into_owned())
}

pub fn accepted_path(path: &Path, accepted: AcceptedStrings) -> Option<PathBytes> {
    Some(self::path(path)).filter(|PathBytes(path)| accepted.include(path))
}

pub fn path_in(root: &Path, relative: &RelPath) -> PathBytes {
    if relative.is_root() { path(root) } else { path(&root.join(relative.to_path_buf())) }
}

pub fn io_error(error: &io::Error) -> SystemError {
    SystemError {
        kind: if is_missing(error) {
            SystemErrorKind::Gone
        } else if error.kind() == io::ErrorKind::PermissionDenied {
            SystemErrorKind::Denied
        } else {
            SystemErrorKind::Other
        },
        code: error.raw_os_error(),
        message: error.to_string(),
    }
}

pub fn uncovered_reason(reason: &Uncovered) -> UncoveredReason {
    let mut message = reason.clone().to_message();
    if let Uncovered::Refused(error) = reason
        && let UncoveredReason::Refused(Refusal { limit, .. }) = &mut message
    {
        let kind = if cfg!(target_os = "illumos") {
            LimitKind::PortEvents
        } else {
            LimitKind::InotifyWatches
        };
        *limit = describe_watch_limit(*error).map(|_| kind);
    }
    message
}

pub fn looked_at_by(reason: &Uncovered) -> uncovered::LookedAtBy {
    match reason.looked_at_by() {
        LookedAtBy::OnlyChecks => uncovered::LookedAtBy::OnlyChecks,
        LookedAtBy::QueriesAndChecks => uncovered::LookedAtBy::QueriesAndChecks,
    }
}

pub fn stat(stat: Stat) -> status::Stat {
    let access = if cfg!(windows) {
        Access::Windows(WindowsAccess { read_only: stat.permissions.bits() & 0o222 == 0 })
    } else {
        Access::Unix(UnixAccess {
            permissions: status::Permissions(stat.permissions.bits()),
            user: UserId(stat.uid.0),
            group: GroupId(stat.gid.0),
        })
    };
    status::Stat {
        kind: stat.kind.to_message(),
        size: ByteSize(stat.size),
        access,
        links: stat.nlink,
        modified: stat.mtime.to_message(),
        changed: stat.ctime.to_message(),
        created: stat.birth.map(|birth| birth.time().to_message()),
        device: DeviceId(stat.id.dev.0),
        file: FileId(u128::from(stat.id.ino_high.0) << 64 | u128::from(stat.id.ino.0)),
    }
}
