// SPDX-License-Identifier: MPL-2.0

use gander::{Clock as LibraryClock, CrawlReason, LossReason, view::View, wire::Wire};
use watchgoose_types::root_status::{EventProblem, WholeTreeReads};

#[derive(Debug, Default)]
pub(super) struct Losses {
    latest: Option<LibraryClock>,
    is_open: bool,
}

impl Losses {
    pub(super) fn note(&mut self, view: &View) -> Vec<String> {
        let mut lines = Vec::new();
        let Some(loss) = view.last_loss() else { return lines };
        if self.latest != Some(loss.noticed) {
            self.latest = Some(loss.noticed);
            self.is_open = true;
            let reason = describe_loss(&loss.reason);
            lines.push(format!("the whole tree has to be read again: {reason}"));
        }
        if self.is_open && view.events_lost_since().is_none() {
            self.is_open = false;
            lines.push("the whole tree has been read again".to_owned());
        }
        lines
    }
}

// <llm-prose>
/// Many files changing at the same time can fail one barrier, so we report only after
/// this many failures in a row.
// </llm-prose>
const BARRIER_FAILURES_TO_REPORT: u32 = 3;

#[derive(Debug, Default)]
pub(super) struct BarrierFailures {
    in_a_row: u32,
    latest: Option<LossReason>,
    latest_sync: Option<LibraryClock>,
}

impl BarrierFailures {
    pub(super) fn note(
        &mut self,
        sync: LibraryClock,
        crawl: Option<CrawlReason>,
    ) -> Option<LossReason> {
        // <llm-prose>
        // Concurrent queries can share one sync, so each sync must be counted only once.
        // </llm-prose>
        if self.latest_sync.is_some_and(|latest| sync <= latest) {
            return None;
        }
        self.latest_sync = Some(sync);
        match crawl {
            Some(CrawlReason::EventsLost(failure)) => {
                self.in_a_row = self.in_a_row.saturating_add(1);
                self.latest = Some(failure.clone());
                (self.in_a_row == BARRIER_FAILURES_TO_REPORT).then_some(failure)
            }
            Some(CrawlReason::RootChanged) | None => {
                self.in_a_row = 0;
                None
            }
            // <llm-prose>
            // These syncs crawl anyway, so they don't show whether the barrier works.
            // </llm-prose>
            Some(
                CrawlReason::FirstSync
                | CrawlReason::Requested
                | CrawlReason::Other(_)
                | _,
            ) => None,
        }
    }

    pub(super) fn problem(&self) -> Option<EventProblem> {
        if self.in_a_row < BARRIER_FAILURES_TO_REPORT {
            return None;
        }
        Some(EventProblem::ReadsWholeTree(WholeTreeReads {
            reason: self.latest.clone()?.to_message(),
            syncs_in_a_row: self.in_a_row,
        }))
    }
}

pub(super) fn describe_loss(reason: &LossReason) -> String {
    match reason {
        LossReason::EventsDropped if cfg!(target_os = "linux") => {
            "the system drops events, because too many are waiting; increase the \
             fs.inotify.max_queued_events sysctl"
                .to_owned()
        }
        LossReason::EventsDropped => {
            "the system drops events, because too many are waiting".to_owned()
        }
        LossReason::TooManyEvents | LossReason::TooManyPaths => {
            "too many files change at the same time".to_owned()
        }
        LossReason::OutOfMemory => "the system had no memory for some events".to_owned(),
        LossReason::LossUnknown(error) => {
            format!("watchgoose can't find out whether the system loses events: {error}")
        }
        LossReason::TimedOut => "events arrive too late".to_owned(),
        LossReason::SystemCall(error) => format!("events can't be read: {error}"),
        LossReason::Other(name) => name.clone(),
        _ => "events may be missing".to_owned(),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::registry::testing::{TestRoot, block, write_unnoticed};

    fn library_clock(tick: u64) -> LibraryClock {
        format!("c:00000000000000ab:{tick}").parse().expect("clock is valid")
    }

    #[test]
    fn a_barrier_that_keeps_failing_is_reported_once() {
        let failed = Some(CrawlReason::EventsLost(LossReason::TimedOut));
        let mut failures = BarrierFailures::default();
        let mut tick = 0;
        let mut note = |crawl: Option<CrawlReason>| {
            tick += 1;
            let sync = library_clock(tick);
            let reported = failures.note(sync, crawl.clone());
            let again = failures.note(sync, crawl);
            assert_eq!(again, None, "a shared sync counts once");
            reported
        };
        for _ in 0..2 {
            assert_eq!(note(failed.clone()), None);
            assert_eq!(note(failed.clone()), None);
            assert_eq!(note(Some(CrawlReason::Requested)), None);
            assert_eq!(note(failed.clone()), Some(LossReason::TimedOut));
            assert_eq!(note(failed.clone()), None);
            assert_eq!(note(None), None);
        }
    }

    #[test]
    fn each_loss_and_its_end_are_logged_once() {
        let test = TestRoot::new();
        let mut losses = Losses::default();
        let mut note = || {
            let view = test.root.view_for_test();
            let lines = losses.note(&view);
            assert_eq!(losses.note(&view), [""; 0]);
            lines
        };
        assert_eq!(note(), Vec::<String>::new());
        write_unnoticed(&test.root);
        let reason = describe_loss(&LossReason::EventsDropped);
        assert_eq!(note(), [format!("the whole tree has to be read again: {reason}")]);
        block(test.root.sync_fully(None)).expect("the root can be read");
        assert_eq!(note(), ["the whole tree has been read again"]);

        // <llm-prose>
        // `sync_fully` ran through the daemon, so the root's task has already logged the
        // loss and its end.
        // </llm-prose>
        let view = test.root.view_for_test();
        let unlogged = block(test.root.inspect(move |actor| actor.losses.note(&view)));
        assert_eq!(unlogged, [""; 0]);
    }
}
