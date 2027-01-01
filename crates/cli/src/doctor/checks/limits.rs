// SPDX-License-Identifier: MPL-2.0

use super::imp::{check_known, count_uncovered};
use crate::{
    doctor::{
        facts::{Facts, InotifyLimitFacts},
        problem::{LimitUse, Problem},
        report::{Check, Finding, Fine, Topic},
    },
    sysctl::InotifyLimit,
};
use watchgoose_types::{
    limits::LimitKind,
    root_status::{RootState, WatchedRoot},
    uncovered::{Refusal, UncoveredReason},
};

impl Facts {
    pub(super) fn check_limits(&self) -> Vec<Check> {
        let Some(inotify) = &self.inotify else { return Vec::new() };
        let refused = self.roots.iter().filter_map(|root| match &root.state {
            Some(RootState::Watched(watched)) => Some(refused_by_limit(watched)),
            Some(RootState::NotWatched | RootState::Restoring | RootState::Ended(_))
            | None => None,
        });
        let refused = refused.sum();
        let limits = [
            (Topic::WatchLimit, InotifyLimit::Watches, refused),
            (Topic::InstanceLimit, InotifyLimit::Instances, 0),
        ];
        limits
            .map(|(topic, limit, refused)| {
                check_known(topic, inotify.limit(limit), |facts| {
                    let facts = *facts;
                    let is_host_limit = inotify.is_host_limit;
                    check_limit(LimitUse { limit, facts, refused, is_host_limit })
                })
            })
            .into()
    }
}

fn check_limit(limit: LimitUse) -> Finding {
    let LimitUse { facts: InotifyLimitFacts { allowed, .. }, refused, .. } = limit;
    if refused == 0 && !limit.is_nearly_used_up() {
        return Fine::LimitUse(limit).into();
    }
    let problem = if allowed >= limit.better().value {
        Problem::LimitWasRaised { allowed, refused }
    } else if refused > 0 {
        Problem::LimitReached(limit)
    } else {
        Problem::LimitNearlyReached(limit)
    };
    problem.into()
}

fn refused_by_limit(root: &WatchedRoot) -> u64 {
    count_uncovered(root, |reason| match reason {
        UncoveredReason::Refused(Refusal { limit, .. }) => {
            *limit == Some(LimitKind::InotifyWatches)
        }
        UncoveredReason::NoEvents
        | UncoveredReason::Unreadable
        | UncoveredReason::SeveralLinks
        | UncoveredReason::MountPoint
        | UncoveredReason::KeepsChanging
        | UncoveredReason::Unsettled
        | UncoveredReason::Unregistered
        | UncoveredReason::UnreportedDeletes
        | UncoveredReason::Other(_) => false,
    })
}
