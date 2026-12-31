// SPDX-License-Identifier: MPL-2.0

use std::time::{Duration, Instant};

const MIN_RECHECK: Duration = Duration::from_secs(1);
const MAX_RECHECK: Duration = Duration::from_secs(3600);

#[derive(Debug)]
pub(super) struct Usage {
    max_idle: Option<Duration>,
    running_commands: usize,
    // <llm-prose>
    /// Removing a trigger doesn't need to update this, because only `trigger-del` removes
    /// one from a watched root, and ending that command updates it.
    // </llm-prose>
    last_use: Instant,
}

impl Usage {
    pub(super) fn new(max_idle: Option<Duration>, now: Instant) -> Self {
        Self { max_idle, running_commands: 0, last_use: now }
    }

    pub(super) fn begin_command(&mut self) {
        self.running_commands += 1;
    }

    pub(super) fn end_command(&mut self, now: Instant) {
        self.running_commands -= 1;
        self.note_use(now);
    }

    pub(super) fn note_use(&mut self, at: Instant) {
        self.last_use = self.last_use.max(at);
    }

    pub(super) fn is_idle(&self, now: Instant, listeners: usize) -> bool {
        let is_used = self.running_commands > 0 || listeners > 0;
        !is_used && self.idle_at().is_some_and(|at| at <= now)
    }

    pub(super) fn next_check(&self, now: Instant, listeners: usize) -> Option<Instant> {
        let idle_at = self.idle_at()?;
        if idle_at > now || self.is_idle(now, listeners) {
            return Some(idle_at);
        }
        let recheck = (self.max_idle? / 10).clamp(MIN_RECHECK, MAX_RECHECK);
        now.checked_add(recheck)
    }

    fn idle_at(&self) -> Option<Instant> {
        self.last_use.checked_add(self.max_idle?)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const AGE: Duration = Duration::from_secs(100);
    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_root_is_idle_some_time_after_its_last_command_has_ended() {
        let start = Instant::now();
        let mut usage = Usage::new(Some(AGE), start);
        assert!(!usage.is_idle(start + AGE - SECOND, 0));
        assert_eq!(usage.next_check(start, 0), Some(start + AGE));
        assert!(usage.is_idle(start + AGE, 0));
        assert_eq!(usage.next_check(start + AGE, 0), Some(start + AGE));

        usage.begin_command();
        usage.begin_command();
        usage.end_command(start + SECOND);
        let late = start + 5 * AGE;
        assert!(!usage.is_idle(late, 0));
        assert_eq!(usage.next_check(late, 0), Some(late + AGE / 10));
        usage.end_command(late);
        assert!(!usage.is_idle(late + AGE - SECOND, 0));
        assert!(usage.is_idle(late + AGE, 0));
    }

    #[test]
    fn a_root_with_a_listener_isnt_idle() {
        let start = Instant::now();
        let usage = Usage::new(Some(AGE), start);
        let late = start + 5 * AGE;
        assert!(!usage.is_idle(late, 1));
        assert_eq!(usage.next_check(late, 1), Some(late + AGE / 10));
        assert!(usage.is_idle(late, 0));
    }

    #[test]
    fn checks_are_neither_too_frequent_nor_too_rare() {
        let start = Instant::now();
        for (age, recheck) in [
            (SECOND, SECOND),
            (Duration::from_secs(1_000_000), Duration::from_secs(3600)),
        ] {
            let late = start + 2 * age;
            let usage = Usage::new(Some(age), start);
            assert_eq!(usage.next_check(late, 1), Some(late + recheck));
        }
    }

    #[test]
    fn some_roots_are_never_idle() {
        let start = Instant::now();
        for max_idle in [None, Some(Duration::MAX)] {
            let usage = Usage::new(max_idle, start);
            assert!(!usage.is_idle(start + AGE, 0));
            assert_eq!(usage.next_check(start, 0), None);
        }
    }
}
