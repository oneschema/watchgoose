// SPDX-License-Identifier: MPL-2.0

use super::{command_line::Arg, human, page::Page, theme::Level};
use std::fmt;
use watchy_types::{
    limits::{Limit, LimitKind},
    uncovered::{Refusal, UncoveredReason},
};

const FIX_PERMISSIONS: &str = "Change the permissions, or list directories in `ignore_dirs` of the \
                               root's `.watchmanconfig`. Only list those whose files no client \
                               needs, because changes in them are never reported.";

pub fn level(reason: &UncoveredReason) -> Level {
    if trouble(reason).is_some() { Level::Warning } else { Level::Note }
}

pub fn trouble(reason: &UncoveredReason) -> Option<&'static str> {
    match reason {
        UncoveredReason::Refused(_) => Some("parts of it can't be watched"),
        UncoveredReason::Unreadable => Some("parts of it can't be read"),
        UncoveredReason::NoEvents
        | UncoveredReason::SeveralLinks
        | UncoveredReason::MountPoint
        | UncoveredReason::KeepsChanging
        | UncoveredReason::Unsettled
        | UncoveredReason::Unregistered
        | UncoveredReason::UnreportedDeletes
        | UncoveredReason::Other(_) => None,
    }
}

pub fn predicate(reason: &UncoveredReason, paths: u64) -> String {
    let (are, have) = if paths == 1 { ("is", "has") } else { ("are", "have") };
    match reason {
        UncoveredReason::Refused(Refusal { limit: Some(_), .. }) => {
            "can't be watched, because the system's limit is reached".to_owned()
        }
        UncoveredReason::Refused(Refusal { error, limit: None }) => {
            format!("can't be watched: {}", error.message)
        }
        UncoveredReason::Unreadable => "can't be read".to_owned(),
        UncoveredReason::NoEvents => {
            format!("{are} on a file system that doesn't report every change")
        }
        UncoveredReason::SeveralLinks => format!("{have} or had several hard links"),
        UncoveredReason::MountPoint => format!("{have} something mounted on top"),
        UncoveredReason::KeepsChanging => {
            "kept changing while watchy was reading".to_owned()
        }
        UncoveredReason::Unsettled => {
            let them = if paths == 1 { "it" } else { "them" };
            format!("may have been changing when watchy began to watch {them}")
        }
        UncoveredReason::Unregistered => {
            format!("{are} beyond the limit on open directories")
        }
        UncoveredReason::UnreportedDeletes => {
            format!("{are} on a drive that doesn't report every deletion")
        }
        UncoveredReason::Other(name) => {
            format!(
                "{are} uncovered for a reason that this version of watchy doesn't know: {name}"
            )
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action<'a> {
    RaiseLimit(&'a LimitKind),
    FixPermissions,
    KeepMoreDirectoriesOpen,
}

impl<'a> Action<'a> {
    pub fn new(reason: &'a UncoveredReason) -> Option<Self> {
        match reason {
            UncoveredReason::Refused(Refusal { limit, .. }) => {
                limit.as_ref().map(Self::RaiseLimit)
            }
            UncoveredReason::Unreadable => Some(Self::FixPermissions),
            UncoveredReason::Unregistered => Some(Self::KeepMoreDirectoriesOpen),
            UncoveredReason::NoEvents
            | UncoveredReason::SeveralLinks
            | UncoveredReason::MountPoint
            | UncoveredReason::KeepsChanging
            | UncoveredReason::Unsettled
            | UncoveredReason::UnreportedDeletes
            | UncoveredReason::Other(_) => None,
        }
    }

    pub fn write(
        self,
        page: &mut Page<'_>,
        indent: usize,
        limits: &[Limit],
    ) -> fmt::Result {
        match self {
            Self::RaiseLimit(kind) => {
                let limit = limits.iter().find(|limit| limit.kind == *kind);
                write_raise_limit(page, indent, kind, limit)
            }
            Self::FixPermissions => page.action(indent, FIX_PERMISSIONS),
            Self::KeepMoreDirectoriesOpen => page.action(
                indent,
                "If that is too late for you, raise `max-open-directories` in watchy's \
                 `config.toml`.",
            ),
        }
    }
}

fn write_raise_limit(
    page: &mut Page<'_>,
    indent: usize,
    kind: &LimitKind,
    limit: Option<&Limit>,
) -> fmt::Result {
    let allowed = limit.and_then(|limit| limit.allowed);
    let now = match allowed {
        Some(allowed) => format!("The limit is {}. ", human::number(allowed)),
        None => String::new(),
    };
    match kind {
        LimitKind::InotifyWatches => {
            // <llm-prose>
            // Only `doctor` counts every program's inotify watches and checks for a
            // container, so only `doctor` knows what limit to suggest and where to raise
            // it.
            // </llm-prose>
            let action = format!("{now}To see what you can do about it, run:");
            let doctor = page.watchy(&[Arg::Is("doctor")]);
            page.action_with_commands(indent, &action, &[doctor])
        }
        LimitKind::PortEvents => {
            let advice = "To raise it, change the resource control `process.max-port-events` of \
                          your project in `/etc/project`, for example with `projmod`. Then log in \
                          again, and restart the daemon.";
            page.action(indent, &format!("{now}{advice}"))
        }
        LimitKind::OpenDirectories => {
            let advice = "To raise it, set `max-open-directories` in `config.toml`.";
            page.action(indent, &format!("{now}{advice}"))
        }
        LimitKind::Other(name) => {
            page.action(indent, &format!("{now}To fix this, raise the limit `{name}`."))
        }
    }
}
