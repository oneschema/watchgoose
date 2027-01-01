// SPDX-License-Identifier: MPL-2.0

use crate::doctor::{
    facts::{Facts, Known},
    report::{Check, Finding, Report, Topic},
};
use watchgoose_types::{root_status::WatchedRoot, uncovered::UncoveredReason};

impl Facts {
    pub fn check(&self) -> Report {
        let mut checks = self.check_daemon();
        checks.extend(self.check_limits());
        checks.extend(self.check_programs());
        checks.extend(self.check_roots());
        Report { checks }
    }
}

pub(super) fn check_known<T, F>(topic: Topic, fact: &Known<T>, judge: F) -> Check
where
    F: FnOnce(&T) -> Finding,
{
    Check::new(
        topic,
        fact.as_ref().map_or_else(|why| Finding::Unknown(why.clone()), judge),
    )
}

pub(super) fn count_uncovered<F>(root: &WatchedRoot, is_wanted: F) -> u64
where
    F: Fn(&UncoveredReason) -> bool,
{
    let wanted = root.uncovered.iter().filter(|group| is_wanted(&group.reason));
    wanted.map(|group| group.count).sum()
}
