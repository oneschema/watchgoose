// SPDX-License-Identifier: MPL-2.0

use crate::{
    display::human,
    doctor::{
        facts::InotifyLimitFacts,
        fix::{Change, Fix},
    },
    sysctl::{InotifyLimit, Sysctl},
};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitUse {
    pub limit: InotifyLimit,
    pub facts: InotifyLimitFacts,
    // <llm-prose>
    /// Number of directories the limit kept watchgoose from watching.
    // </llm-prose>
    pub refused: u64,
    pub is_host_limit: bool,
}

impl LimitUse {
    pub fn is_nearly_used_up(self) -> bool {
        let InotifyLimitFacts { used, allowed, configured: _ } = self.facts;
        used >= allowed.saturating_sub(allowed / 5)
    }

    pub fn better(self) -> Sysctl {
        Sysctl::raise(self.limit, self.facts.used.saturating_add(self.refused))
    }

    pub fn share(self) -> String {
        let InotifyLimitFacts { used, allowed, configured: _ } = self.facts;
        format!("{} of {}", human::number(used), human::number(allowed))
    }

    pub(super) fn describe(self) -> String {
        let what = match self.limit {
            InotifyLimit::Watches => "inotify watches",
            InotifyLimit::Instances => "inotify instances",
        };
        format!("{} {what} are in use, by all of your programs together.", self.share())
    }

    pub(super) fn meaning(self) -> &'static str {
        match self.limit {
            InotifyLimit::Watches => {
                "Once they're used up, watchgoose can't watch more directories, and \
                 other programs can't either."
            }
            InotifyLimit::Instances => {
                "Each watched directory needs one. Once they're used up, watchgoose \
                 can't watch another one."
            }
        }
    }

    pub(super) fn fix(self) -> Fix {
        let better = self.better();
        let [write, apply] = better.commands();
        let configured = self.facts.configured;
        if self.is_host_limit {
            Fix::suggestion(
                "This is a limit of the host, so an administrator has to raise it there, and not \
                 in this container:",
                [write, apply],
            )
        } else if configured.is_some_and(|configured| configured >= better.value) {
            let file = better.limit.file(Path::new("/"));
            Fix::suggestion(
                format!(
                    "{} has a higher limit already, but the system doesn't use it. To apply it, \
                     an administrator can run:",
                    file.display()
                ),
                [apply],
            )
        } else {
            Fix::Automatic(Change::RaiseLimit(better))
        }
    }
}
