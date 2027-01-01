// SPDX-License-Identifier: MPL-2.0

pub mod daemon;
pub mod path;
pub mod root;

use crate::display::{
    command_line::Shell,
    metadata::OwnerNames,
    page::{Columns, Options},
    theme::{Styles, Symbols},
    time::Clock,
};
use jiff::tz::{TimeZone, offset};
use std::time::Duration;
use watchy_types::{
    config::{IgnoreRule, IgnoreSource, IgnoredPart, Setting, SettingSource},
    error::{SystemError, SystemErrorKind},
    limits::{Limit, LimitKind},
    paths::PathBytes,
    root_status::{CheckStatus, FailingTree, LastCheck, ReadTree, TreeState},
    stat::Timestamp,
    uncovered::{LookedAtBy, Refusal, UncoveredExample, UncoveredGroup, UncoveredReason},
    units::Millis,
};

pub const HOME: &str = "/home/user";

pub const MINUTE: Duration = Duration::from_secs(60);
pub const HOUR: Duration = Duration::from_secs(60 * 60);
pub const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

pub fn bytes(path: &str) -> PathBytes {
    PathBytes(path.as_bytes().to_vec())
}

pub fn in_home(path: &str) -> PathBytes {
    bytes(&format!("{HOME}/{path}"))
}

pub fn denied() -> SystemError {
    SystemError {
        kind: SystemErrorKind::Denied,
        code: Some(13),
        message: "Permission denied (os error 13)".to_owned(),
    }
}

pub fn gone() -> FailingTree {
    let error = SystemError {
        kind: SystemErrorKind::Gone,
        code: Some(2),
        message: "No such file or directory (os error 2)".to_owned(),
    };
    FailingTree { error, failing_for_ms: None }
}

pub fn by_default<T>(value: T) -> Setting<T> {
    Setting { value, source: SettingSource::Default }
}

pub fn vcs_rule() -> IgnoreRule {
    IgnoreRule {
        directory: bytes(".git"),
        part: IgnoredPart::SubdirectoryContents,
        source: IgnoreSource::DefaultIgnoreVcs,
    }
}

pub fn target_rule() -> IgnoreRule {
    IgnoreRule {
        directory: bytes("target"),
        part: IgnoredPart::Directory,
        source: IgnoreSource::ProjectIgnoreDirs,
    }
}

pub fn checks() -> CheckStatus {
    let last = LastCheck { started_ago_ms: Millis(4000), took_us: ms(12).into() };
    CheckStatus {
        last: Some(last),
        next_due_ms: Some(Millis(6000)),
        pause_ms: Millis(10_000),
    }
}

pub fn watch_limit() -> Limit {
    let kind = LimitKind::InotifyWatches;
    Limit { kind, used_by_watchy: 27_238, allowed: Some(524_288) }
}

pub fn group(reason: UncoveredReason, count: u64, examples: &[&str]) -> UncoveredGroup {
    let looked_at_by = match &reason {
        UncoveredReason::Refused(_)
        | UncoveredReason::Unreadable
        | UncoveredReason::NoEvents
        | UncoveredReason::SeveralLinks
        | UncoveredReason::MountPoint
        | UncoveredReason::KeepsChanging => LookedAtBy::QueriesAndChecks,
        UncoveredReason::Unsettled
        | UncoveredReason::Unregistered
        | UncoveredReason::UnreportedDeletes
        | UncoveredReason::Other(_) => LookedAtBy::OnlyChecks,
    };
    let examples = examples.iter().map(|path| UncoveredExample { path: in_home(path) });
    let examples = examples.collect();
    UncoveredGroup { reason, looked_at_by, count, examples }
}

pub fn limit_reached() -> UncoveredReason {
    let error = SystemError {
        kind: SystemErrorKind::Other,
        code: Some(28),
        message: "No space left on device (os error 28)".to_owned(),
    };
    let limit = Some(LimitKind::InotifyWatches);
    UncoveredReason::Refused(Refusal { error, limit })
}

pub fn all_reasons() -> Vec<UncoveredReason> {
    vec![
        limit_reached(),
        UncoveredReason::Refused(Refusal { error: denied(), limit: None }),
        UncoveredReason::Unreadable,
        UncoveredReason::NoEvents,
        UncoveredReason::SeveralLinks,
        UncoveredReason::MountPoint,
        UncoveredReason::KeepsChanging,
        UncoveredReason::Unsettled,
        UncoveredReason::Unregistered,
        UncoveredReason::UnreportedDeletes,
    ]
}

pub fn up_to_date() -> TreeState {
    TreeState::Read(ReadTree { sync_running_for_ms: None, lacks_changes: false })
}

pub fn lacking_changes() -> TreeState {
    TreeState::Read(ReadTree { sync_running_for_ms: None, lacks_changes: true })
}

// <llm-prose>
/// 2026-12-29 17:00:00 in `clock`'s time zone.
// </llm-prose>
pub const NOW: i64 = 1_798_592_400;

pub fn clock() -> Clock {
    let now = Timestamp { secs: NOW, nanos: 0 };
    Clock { now, zone: TimeZone::fixed(offset(-8)) }
}

fn owner_names() -> OwnerNames {
    OwnerNames::new(
        "root:x:0:0:root:/root:/bin/sh\nuser:x:1000:100::/home/user:",
        "users:x:100:",
    )
}

pub fn options(width: Columns, home: Option<&PathBytes>) -> Options<'_> {
    Options {
        styles: Styles::default(),
        symbols: Symbols::ASCII,
        width,
        shell: Shell { socket: None, config_file: None, home },
        clock: clock(),
        owner_names: owner_names(),
    }
}
