// SPDX-License-Identifier: MPL-2.0

use super::{human, reason, theme::Level, triggers, uncovered::has_slow_queries};
use std::time::Duration;
use watchgoose_types::{
    error::SystemError,
    root_status::{
        EventLosses, EventProblem, EventStatus, FailingTree, FirstRead, RootState,
        RootStatus, TreeState, WatchedRoot, WholeTreeReads,
    },
};

// <llm-prose>
/// All status commands use this enum to decide whether a root's view is reliable, so they
/// can't contradict each other.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeVerdict<'a> {
    FirstRead(FirstRead),
    Failing(&'a FailingTree),
    LacksChanges,
    WithoutEvents(&'a WholeTreeReads),
    WithoutJournal(&'a SystemError),
    UnknownProblem(&'a str),
    Reliable,
}

impl<'a> TreeVerdict<'a> {
    pub fn new(tree: &'a TreeState, problem: Option<&'a EventProblem>) -> Self {
        match (tree, problem) {
            (TreeState::FirstRead(first), _) => Self::FirstRead(*first),
            (TreeState::Failing(failing), _) => Self::Failing(failing),
            (TreeState::Read(read), _) if read.lacks_changes => Self::LacksChanges,
            (TreeState::Read(_), Some(EventProblem::ReadsWholeTree(reads))) => {
                Self::WithoutEvents(reads)
            }
            (TreeState::Read(_), Some(EventProblem::JournalUnusable(error))) => {
                Self::WithoutJournal(error)
            }
            (TreeState::Read(_), Some(EventProblem::Other(name))) => {
                Self::UnknownProblem(name)
            }
            (TreeState::Read(_), None) => Self::Reliable,
        }
    }

    pub fn of_root(root: &'a WatchedRoot) -> Self {
        Self::new(&root.tree, root.events.problem.as_ref())
    }
}

const RECENT_LOSS: Duration = Duration::from_secs(60 * 60);

pub fn recent_losses(events: &EventStatus) -> Option<&EventLosses> {
    let losses = events.losses.as_ref();
    losses.filter(|losses| Duration::from(losses.last_ago_ms) < RECENT_LOSS)
}

const LONG_SYNC: Duration = Duration::from_secs(1);

pub struct Verdict {
    pub level: Level,
    // <llm-prose>
    /// Follows the path in a sentence, such as "is up to date".
    // </llm-prose>
    pub sentence: String,
    // <llm-prose>
    /// Stands alone in a list, such as "up to date".
    // </llm-prose>
    pub summary: String,
}

impl Verdict {
    pub fn new(root: &RootStatus) -> Self {
        match &root.state {
            RootState::NotWatched => {
                Self::with_summary(Level::Note, "isn't watched", "not watched")
            }
            RootState::Restoring => Self::is(Level::Working, "still being restored"),
            RootState::Ended(_) => Self::with_summary(
                Level::Problem,
                "isn't watched any more",
                "not watched any more",
            ),
            RootState::Watched(watched) => Self::of_watched(watched),
        }
    }

    fn of_watched(root: &WatchedRoot) -> Self {
        let verdict = TreeVerdict::of_root(root);
        match (verdict, long_sync(&root.tree)) {
            (TreeVerdict::FirstRead(first), _) => {
                let running = first.running_for_ms.map(Duration::from);
                Self::working("being read for the first time", running)
            }
            (TreeVerdict::Failing(failing), _) => match failing.failing_for_ms {
                Some(failing_for) => {
                    let failing_for = human::duration(failing_for.into());
                    Self::with_summary(
                        Level::Problem,
                        &format!("hasn't been readable for {failing_for}"),
                        &format!("not readable for {failing_for}"),
                    )
                }
                None => {
                    Self::with_summary(Level::Problem, "can't be read", "can't be read")
                }
            },
            (_, Some(running)) => {
                Self::working("catching up with changes", Some(running))
            }
            (TreeVerdict::LacksChanges, None) => Self::with_summary(
                Level::Warning,
                "is missing changes, because the system lost events",
                "is missing changes",
            ),
            (TreeVerdict::WithoutEvents(_), None) => Self::with_summary(
                Level::Warning,
                "is slow, because events don't work",
                "events don't work",
            ),
            (TreeVerdict::WithoutJournal(_), None) => Self::with_summary(
                Level::Warning,
                "can miss changes, because the drive's change journal can't be used",
                "can miss changes",
            ),
            (TreeVerdict::UnknownProblem(name), None) => Self::with_summary(
                Level::Warning,
                &format!(
                    "has a problem with events that this version of watchgoose doesn't know: {name}"
                ),
                "events have a problem",
            ),
            (TreeVerdict::Reliable, None) => match trouble(root) {
                Some(trouble) => Self::with_summary(
                    Level::Warning,
                    &format!("is up to date, but {trouble}"),
                    trouble,
                ),
                None => Self::is(Level::Fine, "up to date"),
            },
        }
    }

    fn is(level: Level, summary: &str) -> Self {
        Self::with_summary(level, &format!("is {summary}"), summary)
    }

    fn working(doing: &str, running_for: Option<Duration>) -> Self {
        let so_far = match running_for {
            Some(running_for) => format!(" ({} so far)", human::duration(running_for)),
            None => String::new(),
        };
        Self::with_summary(Level::Working, &format!("is {doing}{so_far}"), doing)
    }

    fn with_summary(level: Level, sentence: &str, summary: &str) -> Self {
        Self { level, sentence: sentence.to_owned(), summary: summary.to_owned() }
    }
}

fn long_sync(tree: &TreeState) -> Option<Duration> {
    match tree {
        TreeState::Read(read) => {
            let running = read.sync_running_for_ms.map(Duration::from);
            running.filter(|running| *running >= LONG_SYNC)
        }
        TreeState::FirstRead(_) | TreeState::Failing(_) => None,
    }
}

fn trouble(root: &WatchedRoot) -> Option<&'static str> {
    let mut groups = root.uncovered.iter();
    if let Some(trouble) = groups.find_map(|group| reason::trouble(&group.reason)) {
        Some(trouble)
    } else if recent_losses(&root.events).is_some() {
        Some("the system lost events recently")
    } else if root.triggers.iter().any(|trigger| triggers::failure(trigger).is_some()) {
        Some("the last run of a trigger failed")
    } else if has_slow_queries(root) {
        Some("responses are slow")
    } else {
        None
    }
}
